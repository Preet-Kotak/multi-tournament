"""Durable screenshot requests. Only completed submissions belong in bases."""
import asyncio
import logging
from typing import NamedTuple
from uuid import UUID, uuid4

from bot.config import HELPER_API_CONFIGURED
from bot.db import get_pool
from bot.services.helper_api import HelperError

log = logging.getLogger(__name__)


class SubmissionError(Exception):
    """A user-facing validation error."""


class SlotState(NamedTuple):
    """Detect a changed base or capture between a replacement prompt and its answer."""
    version: str | None
    request_id: UUID | None = None
    submitted_by: int | None = None


async def slot_state(conn, match_id, team_id, district) -> SlotState:
    # An installation that never enabled Helper has no jobs table. If Helper
    # was switched off, manual replacements must still retire suspended jobs.
    version, has_jobs = await conn.fetchrow("""
        SELECT (SELECT xmin::text FROM bases
                WHERE match_id=$1 AND team_id=$2 AND district=$3),
               to_regclass('base_image_jobs') IS NOT NULL
    """, match_id, team_id, district)
    if has_jobs:
        job = await conn.fetchrow("""
            SELECT request_id, submitted_by FROM base_image_jobs
            WHERE match_id=$1 AND team_id=$2 AND district=$3
        """, match_id, team_id, district)
        if job:
            return SlotState(version, job['request_id'], job['submitted_by'])
    return SlotState(version)


async def pending_captures(conn, matches):
    """Load active captures once for a batch of status reports or reminders."""
    pending = {}
    if HELPER_API_CONFIGURED and matches:
        rows = await conn.fetch("""
            SELECT match_id, team_id, district, status FROM base_image_jobs
            WHERE match_id = ANY($1::bigint[])
        """, [match['id'] for match in matches])
        for row in rows:
            key = (row['match_id'], row['team_id'])
            pending.setdefault(key, {})[row['district']] = row['status']
    return pending


async def commit_submission(sub, expected: SlotState | UUID, image_url=None):
    """Reserve a slot or save a finished image under the same lock as match-start.

    expected is the slot snapshot for a new submission, or the pending request UUID
    for a background completion. No Discord or Helper calls inside the transaction.
    """
    slot = sub['match_id'], sub['team_id'], sub['district']
    async with get_pool().acquire() as conn, conn.transaction():
        match = await conn.fetchrow("""
            SELECT m.banned_districts FROM matches m JOIN tournaments t ON t.id=m.tournament_id
            WHERE m.id=$1 AND m.status IN ('pending','scheduled')
              AND $2 IN (m.team1_id,m.team2_id) AND NOT t.is_deleted
            FOR UPDATE OF m
        """, *slot[:2])
        if not match:
            raise SubmissionError("This match is no longer accepting bases.")
        current = await slot_state(conn, *slot)
        if isinstance(expected, SlotState):
            if current != expected:
                raise SubmissionError("This submission changed. Check /base-status and try again.")
        elif current.request_id != expected:
            raise SubmissionError("This request was cancelled or replaced.")

        previous = None
        if current.request_id:
            previous = await conn.fetchrow(
                "DELETE FROM base_image_jobs WHERE request_id=$1 RETURNING *", current.request_id)
            if not previous:
                raise SubmissionError("This request was cancelled or replaced.")

        if image_url is None:
            request_id = uuid4()
            await conn.execute("""
                INSERT INTO base_image_jobs
                    (match_id,team_id,district,link,submitted_by,submitted_at,request_id)
                VALUES ($1,$2,$3,$4,$5,$6,$7)
            """, *slot, sub['link'], sub['submitted_by'], sub['submitted_at'], request_id)
            return request_id, previous

        if current.version is not None:
            await conn.execute("""
                UPDATE bases SET link=$4, screenshot_url=$5, submitted_by=$6
                WHERE match_id=$1 AND team_id=$2 AND district=$3
            """, *slot, sub['link'], image_url, sub['submitted_by'])
        else:
            await conn.execute("""
                INSERT INTO bases (match_id,team_id,district,link,screenshot_url,submitted_by)
                VALUES ($1,$2,$3,$4,$5,$6)
            """, *slot, sub['link'], image_url, sub['submitted_by'])
        count = await conn.fetchval(
            "SELECT COUNT(*) FROM bases WHERE match_id=$1 AND team_id=$2", *slot[:2])
        return dict(count=count, replaced=current.version is not None,
                    banned=slot[2] in (match['banned_districts'] or []), url=image_url), previous


class BaseImageService:
    def __init__(self, api, interval, store_image, notify):
        self.api = api
        self.interval = interval
        self.store_image = store_image
        self.notify = notify
        self.workers = {}
        self.limit = asyncio.Semaphore(6)

    async def close(self):
        tasks = list(self.workers.values())
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        await self.api.close()

    async def resume(self):
        for row in await get_pool().fetch("SELECT request_id FROM base_image_jobs"):
            self.start(row['request_id'])

    def start(self, request_id):
        if request_id not in self.workers:
            task = asyncio.create_task(self._run(request_id))
            self.workers[request_id] = task
            task.add_done_callback(lambda _: self.workers.pop(request_id, None))

    async def cancel_remote(self, job_id):
        if not job_id or await get_pool().fetchval(
            "SELECT EXISTS(SELECT 1 FROM base_image_jobs WHERE job_id=$1)", job_id
        ):
            return
        try:
            await self.api.cancel_job(job_id)
        except HelperError:
            log.warning("Could not cancel Helper job %s remotely", job_id)

    async def cancel(self, request_id, user_id):
        job = await get_pool().fetchrow("""
            DELETE FROM base_image_jobs WHERE request_id=$1 AND submitted_by=$2
            RETURNING job_id
        """, request_id, user_id)
        if job:
            await self.cancel_remote(job['job_id'])
        return bool(job)

    async def _create(self, sub):
        pool = get_pool()
        try:
            job = await self.api.create_job("get_base_image", {
                "base_link": sub['link'], "scout_view": True,
                "filetype": "png", "keep_secret": True,
            }, sub['submitted_by'])
        except HelperError as exc:
            # Preserve-link jobs also cause 409. GET does not echo scout/privacy
            # flags, so only share an image job with known local provenance.
            if not exc.existing_id or not await pool.fetchval("""
                SELECT EXISTS(SELECT 1 FROM base_image_jobs WHERE job_id=$1 AND link=$2)
            """, exc.existing_id, sub['link']):
                raise
            job = await self.api.get_job(exc.existing_id)
        if job.get('type') != 'get_base_image':
            raise HelperError("This layout is in use by a different Helper job.")
        updated = await pool.fetchval("""
            UPDATE base_image_jobs SET job_id=$2 WHERE request_id=$1 AND job_id IS NULL
            RETURNING job_id
        """, sub['request_id'], job['id'])
        if not updated:
            await self.cancel_remote(job['id'])
            return None
        return job

    async def _load(self, request_id):
        return await get_pool().fetchrow("""
            SELECT j.*, m.tournament_id, m.status AS match_status, t.is_deleted,
                   team.name AS team_name
            FROM base_image_jobs j
            LEFT JOIN matches m ON m.id=j.match_id
            LEFT JOIN tournaments t ON t.id=m.tournament_id
            LEFT JOIN teams team ON team.id=j.team_id
            WHERE j.request_id=$1
        """, request_id)

    async def _step(self, sub, last, eta):
        """Poll once. Return the progress to remember, or None when finished."""
        request_id = sub['request_id']
        if sub['match_status'] not in ('pending', 'scheduled') or sub['is_deleted'] or not sub['team_name']:
            raise SubmissionError("This match is no longer accepting bases.")

        if sub['job_id']:
            job = await self.api.get_job(sub['job_id'])
        else:
            job = await self._create(sub)
            if not job:
                return None
            eta = job.get('estimate_end_at')

        state = job['status']
        if state == 'succeeded':
            data = await self.api.get_image(job['id'])
            # Check again before archiving a potentially slow download. The final
            # transaction still guards against match starts during the upload.
            current = await self._load(request_id)
            if not current:
                return None
            if current['match_status'] not in ('pending', 'scheduled') or current['is_deleted']:
                raise SubmissionError("This match is no longer accepting bases.")
            url = await self.store_image(sub, data)
            result, _ = await commit_submission(sub, request_id, url)
            await self.notify(sub, 'saved', result=result)
            return None
        if state == 'cancelled':
            raise SubmissionError("Helper cancelled this capture.")
        if state == 'failed':
            reason = (job.get('error') or '').lower()
            if 'expired' in reason or 'invalid link' in reason:
                raise HelperError("The layout is invalid or expired. Generate a fresh link.")
            raise HelperError("Helper could not capture this layout.")
        if state not in ('queued', 'running'):
            raise HelperError("Unknown Helper job status.")

        events = job.get('events') or []
        detail = events[-1].get('message', '') if events and state == 'running' else ''
        if last != (state, detail):
            updated = await get_pool().fetchval("""
                UPDATE base_image_jobs SET status=$2 WHERE request_id=$1 RETURNING request_id
            """, request_id, state)
            if not updated:
                return None
            await self.notify(sub, state, detail=detail, eta=eta)
        return (state, detail), eta

    async def _discard(self, sub, exc):
        removed = await get_pool().fetchrow(
            "DELETE FROM base_image_jobs WHERE request_id=$1 RETURNING job_id", sub['request_id'])
        if removed:
            closed = isinstance(exc, SubmissionError)
            if closed or getattr(exc, 'transient', False):
                await self.cancel_remote(removed['job_id'])
            await self.notify(sub, 'closed' if closed else 'failed', detail=str(exc))

    async def _run(self, request_id):
        failures = 0
        last = eta = None
        while True:
            try:
                async with self.limit:
                    sub = await self._load(request_id)
                    if not sub:
                        return
                    try:
                        progress = await self._step(sub, last, eta)
                    except (HelperError, SubmissionError) as exc:
                        failures += 1
                        # Only retry reads. A POST timeout may already have created a job.
                        if not (getattr(exc, 'transient', False) and sub['job_id'] and failures < 4):
                            await self._discard(sub, exc)
                            return
                        if last != 'waiting':
                            await self.notify(sub, 'waiting', detail="Reconnecting to Helper…")
                            last = 'waiting'
                    else:
                        if not progress:
                            return
                        failures = 0
                        last, eta = progress
            except Exception:
                # Keep the durable request across temporary database outages.
                log.exception("Could not process screenshot request %s", request_id)
            await asyncio.sleep(self.interval)
