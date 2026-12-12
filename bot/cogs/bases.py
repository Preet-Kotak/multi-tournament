"""
Base Management Cog

Handles base submission, viewing, sending, status, and reminders.
Multi-tournament: all lookups are scoped by tournament via the match.

Permissions:
  /submit-base        Team leader/sudo of a team in the match, or tournament admin
  /view-bases         Team member (own team) or tournament admin (any team)
  /send-bases         Tournament admin
  /base-status        Team member (own team) or tournament admin (all matches)
  /remind-bases       Tournament admin
  /reset-base-reminder Tournament admin

Storage: Cloudinary (URL stored in DB). Image also posted to the
tournament's admin-image channel with match/team/submitter info (no embed).
"""

import discord
from discord.ext import commands, tasks
from discord import app_commands
import logging
import io
from typing import Optional
from datetime import datetime, timedelta

import pytz
import aiohttp

from bot.config import HELPER_API_BASE_URL, HELPER_API_CONFIGURED, HELPER_API_KEY, HELPER_API_POLL_INTERVAL
from bot.services.base_image_service import (
    BaseImageService, SubmissionError, commit_submission, pending_captures, slot_state,
)
from bot.services.helper_api import HelperAPI, HelperError
from bot.utils.base_image_ui import SubmissionView, submission_embed
from bot.db import get_pool, is_tournament_admin, is_super_admin
from bot.utils import get_active_tournament_or_raise
from bot.utils.constants import DISTRICT_NAMES, get_district_from_link
from bot.utils.text_formatting import to_sans_serif_bold
from bot.services.cloudinary_service import init_cloudinary, upload_image_to_cloudinary
from bot.utils.cache import cached_autocomplete

log = logging.getLogger(__name__)

IST = pytz.timezone('Asia/Kolkata')

WEEKEND_DEADLINE_HOURS = 12   # Weekend match: deadline 12h before Friday 12:30 IST
NORMAL_DEADLINE_HOURS = 2     # Normal match: deadline 2h before match time
REMIND_BEFORE_NORMAL_HOURS = 12  # Auto-reminder: 12h before normal matches


# ─────────────────────────────────────────────────────────────────────────────
# Autocomplete
# ─────────────────────────────────────────────────────────────────────────────

@cached_autocomplete('matches_pending_scheduled', ttl_seconds=30)
async def pending_match_autocomplete(
    interaction: discord.Interaction,
    current: str,
) -> list[app_commands.Choice[str]]:
    """Pending or scheduled matches in the server's tournament. Cached for 30 seconds."""
    pool = get_pool()
    try:
        async with pool.acquire() as conn:
            tournament = await conn.fetchrow(
                """SELECT id FROM tournaments
                   WHERE server_id = $1 AND is_deleted = FALSE
                       AND status IN ('registration','qualifier','active','paused')
                   ORDER BY CASE status
                        WHEN 'registration' THEN 1
                        WHEN 'qualifier'   THEN 2
                        WHEN 'active'      THEN 3
                        WHEN 'paused'      THEN 4
                    END ASC
                   LIMIT 1""",
                interaction.guild.id,
            )
            if not tournament:
                return []
            matches = await conn.fetch(
                """SELECT m.id, m.status, t1.name AS team1, t2.name AS team2
                   FROM matches m
                   JOIN teams t1 ON m.team1_id = t1.id
                   JOIN teams t2 ON m.team2_id = t2.id
                   WHERE m.tournament_id = $1 AND m.status IN ('pending','scheduled')
                   ORDER BY m.id DESC LIMIT 25""",
                tournament['id'],
            )
        choices = []
        for m in matches:
            label = f"#{m['id']}: {m['team1']} vs {m['team2']} ({m['status']})"
            if current.lower() in label.lower():
                choices.append(app_commands.Choice(name=label[:100], value=str(m['id'])))
        return choices
    except Exception:
        return []


# ─────────────────────────────────────────────────────────────────────────────
# Helpers
# ─────────────────────────────────────────────────────────────────────────────

def _error_embed(msg: str) -> discord.Embed:
    return discord.Embed(title="❌ Error", description=msg, color=discord.Color.red())


def _permission_denied_embed() -> discord.Embed:
    return discord.Embed(
        title="❌ Permission Denied",
        description="You don't have permission to run this command.",
        color=discord.Color.red(),
    )


async def _is_admin(user_id: int, tournament_id: int) -> bool:
    return await is_tournament_admin(user_id, tournament_id) or await is_super_admin(user_id)


def parse_match_id(raw) -> int:
    import re
    m = re.search(r'#?(\d+)', str(raw))
    if not m:
        raise ValueError(f"Could not read a match ID from '{raw}'. Use the autocomplete or '#<id>'.")
    return int(m.group(1))


async def get_match_or_raise(conn, match_id: int, tournament_id: int) -> dict:
    match = await conn.fetchrow(
        """SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
           FROM matches m
           JOIN teams t1 ON m.team1_id = t1.id
           JOIN teams t2 ON m.team2_id = t2.id
           WHERE m.id = $1 AND m.tournament_id = $2""",
        match_id, tournament_id,
    )
    if not match:
        raise ValueError(f"Match #{match_id} not found in this tournament.")
    return match


def is_weekend_window(match_time_ist: datetime) -> bool:
    """Weekend = Friday 12:30 IST to Monday 12:30 IST."""
    days_until_friday = (match_time_ist.weekday() - 4) % 7
    if days_until_friday == 0 and match_time_ist.time() < match_time_ist.replace(
            hour=12, minute=30, second=0, microsecond=0).time():
        days_until_friday = 7
    previous_friday_1230 = (match_time_ist - timedelta(days=days_until_friday)).replace(
        hour=12, minute=30, second=0, microsecond=0)
    monday_1230 = previous_friday_1230 + timedelta(days=3)
    return previous_friday_1230 <= match_time_ist <= monday_1230, previous_friday_1230


def get_submission_deadline(match_time_ist: datetime) -> tuple[datetime, str]:
    """Return (deadline_ist, deadline_type)."""
    weekend, previous_friday_1230 = is_weekend_window(match_time_ist)
    if weekend:
        # Weekend match: deadline 12h before Friday 12:30 IST (Friday 00:30 IST)
        return previous_friday_1230 - timedelta(hours=WEEKEND_DEADLINE_HOURS), "Weekend"
    return match_time_ist - timedelta(hours=NORMAL_DEADLINE_HOURS), "Normal"


async def upload_screenshot(attachment: discord.Attachment, cloudinary_enabled: bool) -> Optional[str]:
    """Upload screenshot to Cloudinary, return secure URL (or None on failure)."""
    if not cloudinary_enabled:
        return None
    try:
        public_id = f"base_{attachment.id}"
        url = await upload_image_to_cloudinary(attachment.url, public_id, "tournament_bases")
        return url
    except Exception as e:
        log.warning(f"Cloudinary upload failed: {e}")
        return None


async def post_to_admin_images(bot, sub, image) -> Optional[str]:
    """Archive manual and automatically generated screenshots in the same channel."""
    try:
        settings = await get_pool().fetchrow(
            "SELECT admin_image_channel_id FROM tournament_settings WHERE tournament_id = $1",
            sub['tournament_id'],
        )
        if not settings or not settings['admin_image_channel_id']:
            return None
        channel = bot.get_channel(settings['admin_image_channel_id'])
        if not channel:
            return None
        generated = isinstance(image, bytes)
        source = "Helper Bot (Scout View)" if generated else "Manual upload"
        content = (
            f"Match #{sub['match_id']} | Team: {sub['team_name']} | District: {DISTRICT_NAMES[sub['district']]} "
            f"| Submitted by <@{sub['submitted_by']}> | Screenshot: {source}"
        )
        file = discord.File(io.BytesIO(image), filename="scout.png") if generated else await image.to_file()
        msg = await channel.send(content=content, file=file, allowed_mentions=discord.AllowedMentions.none())
        if msg.attachments:
            return msg.attachments[0].url
    except Exception as e:
        log.warning("Could not post to admin-images channel: %s", e)
    return None


async def get_team_channel_and_role(guild, team_record):
    """Resolve the team's Discord channel and role objects."""
    channel = guild.get_channel(team_record['channel_id']) if team_record['channel_id'] else None
    role = guild.get_role(team_record['role_id']) if team_record['role_id'] else None
    return channel, role


async def get_user_team_in_match(conn, user_id: int, match, roles: tuple) -> Optional[dict]:
    """Find the user's team in this match (limited to given member roles)."""
    return await conn.fetchrow(
        """SELECT t.id, t.name, t.channel_id, t.role_id
           FROM teams t
           JOIN team_members tm ON t.id = tm.team_id
           WHERE tm.user_id = $1 AND tm.role = ANY($2::text[])
               AND t.id IN ($3, $4)""",
        user_id, list(roles), match['team1_id'], match['team2_id'],
    )


class BasesCog(commands.Cog):
    """Base management commands."""

    def __init__(self, bot: commands.Bot):
        self.bot = bot
        self.cloudinary_enabled = init_cloudinary()
        self.responses = {}
        self.images = None
        if HELPER_API_CONFIGURED:
            self.images = BaseImageService(
                HelperAPI(HELPER_API_BASE_URL, HELPER_API_KEY),
                HELPER_API_POLL_INTERVAL, self._store_generated, self._notify,
            )
            self.resume_captures.start()
        self.auto_remind_bases.start()

    async def cog_unload(self):
        self.auto_remind_bases.cancel()
        self.resume_captures.cancel()
        if self.images:
            await self.images.close()

    @tasks.loop(count=1)
    async def resume_captures(self):
        await self.bot.wait_until_ready()
        await self.images.resume()

    async def _store_generated(self, sub, data):
        url = None
        if self.cloudinary_enabled:
            try:
                url = await upload_image_to_cloudinary(
                    io.BytesIO(data), f"base_{sub['request_id']}", "tournament_bases")
            except Exception:
                log.warning("Using Discord image storage for request %s", sub['request_id'])
        admin_url = await post_to_admin_images(self.bot, sub, data)
        if not url and not admin_url:
            raise HelperError("The screenshot could not be stored. Please contact an admin.")
        return url or admin_url

    def _cancel_view(self, rid, user_id):
        async def cancel(interaction):
            cancelled = await self.images.cancel(rid, interaction.user.id)
            self.responses.pop(rid, None)
            text = "Request cancelled. Saved bases are unchanged." if cancelled else "Request already closed. Check /base-status."
            await interaction.edit_original_response(content=text, embed=None, view=None)
        return SubmissionView(user_id, cancel=cancel)

    async def _notify(self, sub, state, **kwargs):
        rid = sub['request_id']
        terminal = state in ('saved', 'failed', 'closed')
        interaction = self.responses.pop(rid, None) if terminal else self.responses.get(rid)
        embed = submission_embed(sub, state, **kwargs)
        if state == 'saved':
            await self._log_complete(sub, kwargs['result'])
        if interaction and not interaction.is_expired():
            view = None
            if not terminal:
                view = self._cancel_view(rid, sub['submitted_by'])
            elif state == 'failed':
                async def retry(click):
                    await self._submit(click, str(sub['match_id']), sub['link'], None,
                                       sub['team_name'], sub['submitted_at'], original_team=sub['team_id'])
                view = SubmissionView(sub['submitted_by'], retry=retry)
            try:
                await interaction.edit_original_response(embed=embed, view=view)
                return
            except discord.HTTPException:
                log.warning("Could not edit screenshot response %s", rid)
        # Interaction tokens are short-lived and never persisted. No public fallback.
        if terminal:
            try:
                user = self.bot.get_user(sub['submitted_by']) or await self.bot.fetch_user(sub['submitted_by'])
                await user.send(embed=embed)
            except discord.HTTPException:
                log.info("Could not DM screenshot result for request %s", rid)

    async def _log_complete(self, sub, result):
        if result['count'] == 9 and not result['replaced']:
            embed = discord.Embed(
                title="✅ All Bases Submitted",
                description=f"Team **{sub['team_name']}** has submitted all 9 district bases for Match #{sub['match_id']}.",
                color=discord.Color.green(),
            )
            await self._log_to_admin_channel(sub['tournament_id'], embed)

    async def _log_to_admin_channel(self, tournament_id: int, embed: discord.Embed):
        try:
            pool = get_pool()
            settings = await pool.fetchrow(
                "SELECT admin_log_channel_id FROM tournament_settings WHERE tournament_id = $1",
                tournament_id,
            )
            if settings and settings['admin_log_channel_id']:
                channel = self.bot.get_channel(settings['admin_log_channel_id'])
                if channel:
                    await channel.send(embed=embed)
        except Exception as e:
            log.warning(f"Could not post to admin log: {e}")

    # ═════════════════════════════════════════════════════════════════════════
    # /submit-base
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="submit-base", description="Submit a Clan Capital link with an optional screenshot")
    @app_commands.describe(
        match_id="The match to submit the base for",
        link="Clan Capital layout link (district is auto-detected)",
        screenshot="Optional. Leave blank to capture Scout View automatically",
        team="(Admin only) Team to submit for",
        empirical="Hide manual submission response? Automatic captures are always private",
    )
    @app_commands.autocomplete(match_id=pending_match_autocomplete)
    async def submit_base(
        self,
        interaction: discord.Interaction,
        match_id: str,
        link: str,
        screenshot: Optional[discord.Attachment] = None,
        team: Optional[str] = None,
        empirical: Optional[bool] = True,
    ):
        await interaction.response.defer(ephemeral=not screenshot or empirical)
        await self._submit(interaction, match_id, link, screenshot, team, interaction.created_at)

    async def _submit(self, interaction, match_id, link, screenshot, team, submitted_at,
                      confirmed=None, original_team=None):
        try:
            if screenshot and not (screenshot.content_type or "").startswith("image/"):
                raise SubmissionError("Screenshot must be an image file.")
            link = link.strip().strip("<>")
            district = get_district_from_link(link)
            if district is None:
                raise SubmissionError("Please paste a valid Clan Capital layout link.")
            if not screenshot and not self.images:
                raise SubmissionError("Automatic capture is unavailable. Attach a screenshot with /submit-base.")

            user_id = interaction.user.id
            mid = parse_match_id(match_id)
            pool = get_pool()
            async with pool.acquire() as conn:
                match = await conn.fetchrow("""
                    SELECT m.* FROM matches m JOIN tournaments t ON t.id=m.tournament_id
                    WHERE m.id=$1 AND t.server_id=$2 AND NOT t.is_deleted
                """, mid, interaction.guild.id)
            if not match:
                raise SubmissionError("Match not found in this server.")
            if match['status'] not in ('pending', 'scheduled'):
                raise SubmissionError("Bases can only be submitted for pending or scheduled matches.")

            tournament_id = match['tournament_id']
            admin = await _is_admin(user_id, tournament_id)
            async with pool.acquire() as conn:
                if admin and team:
                    record = await conn.fetchrow("""
                        SELECT id, name FROM teams WHERE name=$1 AND tournament_id=$2
                        AND id IN ($3,$4)
                    """, team, tournament_id, match['team1_id'], match['team2_id'])
                    if not record:
                        raise SubmissionError("That team is not part of this match.")
                else:
                    record = await get_user_team_in_match(conn, user_id, match, ('leader','sudo'))
                    if not record:
                        raise SubmissionError("Only leaders or co-leaders can submit for their team. Admins can specify a team.")
                tid = record['id']
                if original_team is not None and tid != original_team:
                    raise SubmissionError("The team has changed. Start a new submission.")
                snapshot = await slot_state(conn, mid, tid, district)
                already_pending = snapshot.request_id is not None and not screenshot
                if not already_pending and not admin and match['scheduled_time']:
                    scheduled = match['scheduled_time'].replace(tzinfo=pytz.UTC).astimezone(IST)
                    deadline, kind = get_submission_deadline(scheduled)
                    if submitted_at >= deadline:
                        count = await conn.fetchval(
                            "SELECT COUNT(*) FROM bases WHERE team_id=$1 AND match_id=$2", tid, mid)
                        raise SubmissionError(
                            f"The {kind.lower()} match deadline passed on {deadline:%A, %B %d at %I:%M %p IST}. "
                            f"{count}/9 bases submitted. Contact an admin for the remaining {9-count}.")

            if already_pending:
                own = snapshot.submitted_by == user_id
                await interaction.edit_original_response(
                    content="A capture is already pending for this district. Check /base-status or submit a screenshot to replace it.",
                    embed=None, view=self._cancel_view(snapshot.request_id, user_id) if own else None)
                return

            sub = dict(match_id=mid, team_id=tid, team_name=record['name'], tournament_id=tournament_id,
                       district=district, link=link, submitted_by=user_id,
                       submitted_at=submitted_at)
            if confirmed is not None and confirmed != snapshot:
                raise SubmissionError("The submission changed while waiting. Check /base-status and try again.")
            if any(snapshot) and confirmed is None:
                async def confirm(click):
                    await self._submit(click, match_id, link, screenshot, team, submitted_at, snapshot, tid)
                await interaction.edit_original_response(
                    embed=submission_embed(sub, 'confirm', detail="This district already has a submission. Replace it?"),
                    view=SubmissionView(user_id, confirm=confirm))
                return

            if screenshot:
                url = await upload_screenshot(screenshot, self.cloudinary_enabled)
                admin_url = await post_to_admin_images(self.bot, sub, screenshot)
                result, previous = await commit_submission(sub, snapshot, url or admin_url or screenshot.url)
                if previous and self.images:
                    await self._notify(dict(previous, team_name=record['name']), 'closed',
                                       detail="Replaced by a manual submission.")
                    await self.images.cancel_remote(previous['job_id'])
                await self._log_complete(sub, result)
                embed = submission_embed(sub, 'saved', result=result)
                # Manual confirmations can be public. Don't publish the uploaded layout.
                embed.set_image(url=None)
                await interaction.edit_original_response(embed=embed, view=None)
            else:
                rid, _ = await commit_submission(sub, snapshot)
                self.responses[rid] = interaction
                try:
                    await interaction.edit_original_response(
                        embed=submission_embed(sub, 'queued', detail="Using Helper bot to capture a scout view image of your base"),
                        view=self._cancel_view(rid, user_id))
                finally:
                    self.images.start(rid)
        except (ValueError, SubmissionError) as exc:
            await interaction.edit_original_response(embed=_error_embed(str(exc)), view=None)
        except Exception:
            log.exception("Could not submit base")
            await interaction.edit_original_response(
                embed=_error_embed("Could not process this submission. Check /base-status before retrying."), view=None)

    # ═════════════════════════════════════════════════════════════════════════
    # /view-bases
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="view-bases", description="View submitted bases for a match (own team, or any team as admin)")
    @app_commands.describe(
        match_id="The match to view bases for",
        team="(Admin only) Team to view bases for",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    @app_commands.autocomplete(match_id=pending_match_autocomplete)
    async def view_bases(
        self,
        interaction: discord.Interaction,
        match_id: str,
        team: Optional[str] = None,
        empirical: Optional[bool] = True,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            pool = get_pool()
            async with pool.acquire() as conn:
                match = await conn.fetchrow(
                    """SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
                       FROM matches m
                       JOIN teams t1 ON m.team1_id = t1.id
                       JOIN teams t2 ON m.team2_id = t2.id
                       WHERE m.id = $1""",
                    parse_match_id(match_id),
                )
                if not match:
                    return await interaction.followup.send(embed=_error_embed(f"Match #{match_id} does not exist."), ephemeral=True)

                tournament_id = match['tournament_id']
                admin_user = await _is_admin(interaction.user.id, tournament_id)

                if admin_user and team:
                    team_record = await conn.fetchrow(
                        "SELECT id, name FROM teams WHERE name = $1 AND tournament_id = $2",
                        team, tournament_id,
                    )
                    if not team_record:
                        return await interaction.followup.send(embed=_error_embed(f"Team '{team}' not found in this tournament."), ephemeral=True)
                elif admin_user:
                    return await interaction.followup.send(
                        embed=_error_embed("As an admin, please specify a team name to view bases."), ephemeral=True
                    )
                else:
                    team_record = await get_user_team_in_match(conn, interaction.user.id, match, ('leader', 'sudo', 'member'))
                    if not team_record:
                        return await interaction.followup.send(
                            embed=_error_embed("You are not a member of either team in this match."), ephemeral=True
                        )

                bases = await conn.fetch(
                    "SELECT district, link, screenshot_url FROM bases WHERE team_id = $1 AND match_id = $2 ORDER BY district",
                    team_record['id'], match['id'],
                )

            if not bases:
                return await interaction.followup.send(
                    embed=_error_embed(f"No bases submitted for **{team_record['name']}** in Match #{match['id']}."),
                    ephemeral=True,
                )

            # One link + one image per embed, sequential
            for b in bases:
                is_banned = match['banned_districts'] and b['district'] in match['banned_districts']
                ban_badge = " 🚫 **BANNED**" if is_banned else ""
                
                embed = discord.Embed(
                    title=f"🗺️ {DISTRICT_NAMES[b['district']]}{ban_badge}",
                    color=discord.Color.red() if is_banned else discord.Color.blurple(),
                )
                embed.add_field(name="Team", value=team_record['name'], inline=True)
                embed.add_field(name="Match", value=f"#{match['id']}", inline=True)
                if is_banned:
                    embed.add_field(name="Status", value="⚠️ This district is banned and will not be attacked.", inline=False)
                embed.add_field(name="Link", value=b['link'] or "—", inline=False)
                if b['screenshot_url']:
                    embed.set_image(url=b['screenshot_url'])
                await interaction.followup.send(embed=embed, ephemeral=True)

        except ValueError as e:
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)
        except Exception as e:
            log.error(f"❌ view-bases error: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)

    # ═════════════════════════════════════════════════════════════════════════
    # /send-bases
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="send-bases", description="Post a team's base screenshots publicly (Tournament Admin only)")
    @app_commands.describe(
        match_id="The match",
        team="The team whose bases to send",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    @app_commands.autocomplete(match_id=pending_match_autocomplete)
    async def send_bases(self, interaction: discord.Interaction, match_id: str, team: str, empirical: Optional[bool] = False):
        await interaction.response.defer(ephemeral=empirical)
        try:
            pool = get_pool()
            async with pool.acquire() as conn:
                match = await conn.fetchrow(
                    """SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
                       FROM matches m
                       JOIN teams t1 ON m.team1_id = t1.id
                       JOIN teams t2 ON m.team2_id = t2.id
                       WHERE m.id = $1""",
                    parse_match_id(match_id),
                )
                if not match:
                    return await interaction.followup.send(embed=_error_embed(f"Match #{match_id} does not exist."))

                tournament_id = match['tournament_id']
                if not await _is_admin(interaction.user.id, tournament_id):
                    return await interaction.followup.send(embed=_permission_denied_embed())

                team_record = await conn.fetchrow(
                    "SELECT id, name FROM teams WHERE name = $1 AND tournament_id = $2",
                    team, tournament_id,
                )
                if not team_record:
                    return await interaction.followup.send(embed=_error_embed(f"Team '{team}' not found in this tournament."))
                if team_record['id'] not in (match['team1_id'], match['team2_id']):
                    return await interaction.followup.send(embed=_error_embed(f"Team **{team}** is not part of this match."))

                bases = await conn.fetch(
                    "SELECT district, screenshot_url FROM bases WHERE team_id = $1 AND match_id = $2 ORDER BY district",
                    team_record['id'], match['id'],
                )

            if not bases:
                return await interaction.followup.send(
                    embed=_error_embed(f"No bases submitted for **{team_record['name']}** in Match #{match['id']}."))

            # Send to the match channel if it exists, otherwise current channel
            target_channel = self.bot.get_channel(match['match_channel_id']) if match['match_channel_id'] else None

            # Download all screenshots, send as ONE message with attachments
            # Skip banned districts
            files, buffers, failed, banned_skipped = [], [], [], []
            async with aiohttp.ClientSession() as session:
                for b in bases:
                    # Check if district is banned
                    is_banned = match['banned_districts'] and b['district'] in match['banned_districts']
                    if is_banned:
                        banned_skipped.append(b['district'])
                        continue
                    
                    try:
                        async with session.get(b['screenshot_url']) as resp:
                            if resp.status == 200:
                                image_bytes = await resp.read()
                                district_label = DISTRICT_NAMES[b['district']].replace(' ', '_').replace("'", '')
                                filename = f"{district_label}.png"
                                buffer = io.BytesIO(image_bytes)
                                buffers.append(buffer)
                                files.append(discord.File(buffer, filename=filename))
                            else:
                                failed.append(b['district'])
                    except Exception as e:
                        log.warning(f"Failed to download district {b['district']}: {e}")
                        failed.append(b['district'])

            if not files:
                return await interaction.followup.send(
                    embed=_error_embed("Failed to download any screenshots. Stored images may have expired. "
                                       "Ask team leaders to re-submit."))

            message_text = (
                f"**{match['team1_name']} vs {match['team2_name']}**\n"
                f"**{to_sans_serif_bold(team_record['name'])} Bases** — Match #{match['id']}"
            )

            send_channel = target_channel or interaction.channel
            await send_channel.send(content=message_text, files=files)

            result = f"✅ Sent {len(files)}/{len(bases)} bases for **{team_record['name']}** in Match #{match['id']}"
            if banned_skipped:
                result += f"\n🚫 Skipped {len(banned_skipped)} banned district(s): {', '.join(DISTRICT_NAMES[d] for d in banned_skipped)}"
            if failed:
                result += f"\n⚠️ Failed districts: {', '.join(DISTRICT_NAMES[d] for d in failed)}"
            await interaction.followup.send(result)

        except ValueError as e:
            await interaction.followup.send(embed=_error_embed(str(e)))
        except Exception as e:
            log.error(f"❌ send-bases error: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))

    # ── PIL rendering ────────────────────────────────────────────────────────

    def _load_font(self, size: int, bold: bool = False):
        """Load a Roboto font, falling back to PIL default."""
        from PIL import ImageFont
        import os
        fonts_dir = os.path.join(
            os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "assets", "fonts"
        )
        name = "Roboto-Bold.ttf" if bold else "Roboto-Regular.ttf"
        path = os.path.join(fonts_dir, name)
        try:
            return ImageFont.truetype(path, size)
        except Exception as e:
            log.warning(f"Could not load {name}: {e}")
            return ImageFont.load_default()

    async def _render_all_bases_status(self, tournament_name: str, matches: list, submitted_map: dict, pending) -> io.BytesIO:
        """
        Render base submission status for all pending/scheduled matches as a PNG.

        matches: rows of {id, team1, team2, team1_id, team2_id}
        submitted_map: {(team_id, match_id): set(submitted districts)}
        """
        from PIL import Image, ImageDraw

        # Build team rows
        team_rows = []
        for m in matches:
            for tid, tname in ((m['team1_id'], m['team1']), (m['team2_id'], m['team2'])):
                submitted = submitted_map.get((tid, m['id']), set())
                team_rows.append({
                    "match_label": f"Match #{m['id']}",
                    "match_id": m['id'],
                    "team_id": tid,
                    "team_name": tname,
                    "submitted": submitted,
                })

        # Layout
        title_h, header_h, row_h = 60, 46, 40
        team_col_w, district_col_w, padding = 380, 64, 20
        width = padding * 2 + team_col_w + district_col_w * 9
        height = padding * 2 + title_h + header_h + row_h * len(team_rows)

        title_font = self._load_font(26, bold=True)
        header_font = self._load_font(15, bold=True)
        row_font = self._load_font(15, bold=False)
        symbol_font = self._load_font(22, bold=False)

        image = Image.new("RGB", (width, height), "#ffffff")
        draw = ImageDraw.Draw(image)

        # Title
        title = f"Base Submission Status — {tournament_name}"
        if pending:
            title += "   (amber = processing)"
        draw.text((padding, padding), title, font=title_font, fill="#1e40af")

        # Header
        y = padding + title_h
        draw.rectangle((padding, y, width - padding, y + header_h), fill="#dbeafe")
        draw.text((padding + 10, y + 14), "Team", font=header_font, fill="#1e293b")
        for i in range(9):
            x = padding + team_col_w + i * district_col_w
            abbr = DISTRICT_NAMES[i].split()[0][:3]  # Capital, Barbarian...
            bbox = draw.textbbox((0, 0), abbr, font=header_font)
            text_w = bbox[2] - bbox[0]
            draw.text((x + (district_col_w - text_w) // 2, y + 14), abbr, font=header_font, fill="#1e293b")

        # Rows
        y += header_h
        current_match = None
        for idx, row in enumerate(team_rows):
            if current_match is not None and current_match != row["match_label"]:
                draw.line((padding, y, width - padding, y), fill="#93c5fd", width=2)
                y += 6
            current_match = row["match_label"]

            fill = "#f8fafc" if idx % 2 == 0 else "#ffffff"
            draw.rectangle((padding, y, width - padding, y + row_h), fill=fill)
            draw.text((padding + 10, y + 12), row["team_name"][:38], font=row_font, fill="#1e293b")

            for i in range(9):
                x = padding + team_col_w + i * district_col_w
                submitted = i in row["submitted"]
                symbol = "●" if submitted else "○"
                color = "#16a34a" if submitted else "#dc2626"
                if i in pending.get((row['match_id'], row['team_id']), {}):
                    symbol, color = "…", "#d97706"
                bbox = draw.textbbox((0, 0), symbol, font=symbol_font)
                text_w = bbox[2] - bbox[0]
                draw.text((x + (district_col_w - text_w) // 2, y + 6), symbol, font=symbol_font, fill=color)
            y += row_h

        buffer = io.BytesIO()
        image.save(buffer, format="PNG")
        buffer.seek(0)
        return buffer

    # ═════════════════════════════════════════════════════════════════════════
    # /base-status
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="base-status", description="Check which bases are submitted (own team, or all matches as admin)")
    @app_commands.describe(
        match_id="The match (required for non-admins)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    @app_commands.autocomplete(match_id=pending_match_autocomplete)
    async def base_status(self, interaction: discord.Interaction, match_id: Optional[str] = None, empirical: Optional[bool] = True):
        await interaction.response.defer(ephemeral=empirical)
        try:
            pool = get_pool()

            async with pool.acquire() as conn:
                # Resolve a specific match's tournament before showing its pending jobs.
                mid = parse_match_id(match_id) if match_id is not None else None
                tournament = await conn.fetchrow(
                    """SELECT id, name FROM tournaments
                       WHERE server_id = $1 AND is_deleted = FALSE
                           AND (($2::bigint IS NULL AND status IN ('registration','qualifier','active','paused'))
                                OR id=(SELECT tournament_id FROM matches WHERE id=$2))
                       ORDER BY CASE status
                            WHEN 'registration' THEN 1
                            WHEN 'qualifier'   THEN 2
                            WHEN 'active'      THEN 3
                            WHEN 'paused'      THEN 4
                        END ASC
                       LIMIT 1""",
                    interaction.guild.id, mid,
                )
                if not tournament:
                    msg = "Match not found in this server." if mid is not None else "No active tournament in this server."
                    return await interaction.followup.send(embed=_error_embed(msg), ephemeral=True)

                admin_user = await _is_admin(interaction.user.id, tournament['id'])

                # Admin without match: render all pending/scheduled matches as image
                if admin_user and match_id is None:
                    matches = await conn.fetch(
                        """SELECT m.id, m.team1_id, m.team2_id,
                                  t1.name AS team1, t2.name AS team2
                           FROM matches m
                           JOIN teams t1 ON m.team1_id = t1.id
                           JOIN teams t2 ON m.team2_id = t2.id
                           WHERE m.tournament_id = $1 AND m.status IN ('pending','scheduled')
                           ORDER BY m.id""",
                        tournament['id'],
                    )
                    if not matches:
                        return await interaction.followup.send(embed=_error_embed("No pending or scheduled matches."), ephemeral=True)

                    submitted_map = {}
                    for m in matches:
                        for tid in (m['team1_id'], m['team2_id']):
                            submitted = await conn.fetch(
                                "SELECT district FROM bases WHERE team_id = $1 AND match_id = $2",
                                tid, m['id'],
                            )
                            submitted_map[(tid, m['id'])] = {r['district'] for r in submitted}

                    pending = await pending_captures(conn, matches)
                    try:
                        image = await self._render_all_bases_status(
                            tournament['name'], matches, submitted_map, pending)
                        file = discord.File(image, filename="all_bases_status.png")
                        return await interaction.followup.send(file=file, ephemeral=True)
                    except Exception as e:
                        log.error(f"Failed to render base status image: {e}")
                        return await interaction.followup.send(
                            embed=_error_embed("Could not render the status image. Falling back to text."), ephemeral=True
                        )

                if match_id is None:
                    return await interaction.followup.send(embed=_error_embed("Please specify a match ID."), ephemeral=True)

                match = await conn.fetchrow(
                    """SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
                       FROM matches m
                       JOIN teams t1 ON m.team1_id = t1.id
                       JOIN teams t2 ON m.team2_id = t2.id
                       WHERE m.id = $1 AND m.tournament_id = $2""",
                    mid, tournament['id'],
                )
                if not match:
                    return await interaction.followup.send(embed=_error_embed(f"Match #{match_id} does not exist."), ephemeral=True)

                if not admin_user:
                    team_record = await get_user_team_in_match(conn, interaction.user.id, match, ('leader', 'sudo', 'member'))
                    if not team_record:
                        return await interaction.followup.send(
                            embed=_error_embed("You are not a member of either team in this match."), ephemeral=True
                        )
                else:
                    team_record = None  # admin sees both teams

                # Build status lines (user's team, or both teams for admin)
                captures = await pending_captures(conn, [match])

                async def team_line(tid, tname):
                    submitted = await conn.fetch(
                        "SELECT district FROM bases WHERE team_id = $1 AND match_id = $2",
                        tid, match['id'],
                    )
                    s = {r['district'] for r in submitted}
                    pending = captures.get((match['id'], tid), {})
                    
                    # Mark banned districts differently
                    marks_list = []
                    for d in range(9):
                        is_banned = match['banned_districts'] and d in match['banned_districts']
                        is_submitted = d in s
                        
                        if d in pending:
                            state = "Queued" if pending[d] == "queued" else "Generating screenshot"
                            suffix = " (replacement)" if is_submitted else ""
                            if is_banned:
                                suffix += " (banned)"
                            marks_list.append(f"🔄 {DISTRICT_NAMES[d]} — {state}{suffix}")
                        elif is_banned:
                            marks_list.append(f"🚫 {DISTRICT_NAMES[d]} (banned)")
                        elif is_submitted:
                            marks_list.append(f"✅ {DISTRICT_NAMES[d]}")
                        else:
                            marks_list.append(f"❌ {DISTRICT_NAMES[d]}")
                    
                    marks = "\n".join(marks_list)
                    return tname, marks, len(s)

                lines = []
                if team_record:
                    name, marks, count = await team_line(team_record['id'], team_record['name'])
                    lines.append((name, marks, count))
                else:
                    for tid, tname in ((match['team1_id'], match['team1_name']), (match['team2_id'], match['team2_name'])):
                        name, marks, count = await team_line(tid, tname)
                        lines.append((name, marks, count))

            embed = discord.Embed(
                title=f"🗺️ Base Status — Match #{match['id']}",
                color=discord.Color.blurple(),
            )
            for name, marks, count in lines:
                embed.add_field(name=f"{name} ({count}/9)", value=marks, inline=True)
            await interaction.followup.send(embed=embed, ephemeral=True)

        except ValueError as e:
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)
        except Exception as e:
            log.error(f"❌ base-status error: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)

    # ═════════════════════════════════════════════════════════════════════════
    # /remind-bases
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="remind-bases", description="Remind teams with missing bases (Tournament Admin only)")
    @app_commands.describe(
        team="(Optional) Remind only this team",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    async def remind_bases(self, interaction: discord.Interaction, team: Optional[str] = None, empirical: Optional[bool] = False):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            tournament_id = tournament_data['id']

            if not await _is_admin(interaction.user.id, tournament_id):
                return await interaction.followup.send(embed=_permission_denied_embed())

            pool = get_pool()
            async with pool.acquire() as conn:
                team_filter_id = None
                if team:
                    tf = await conn.fetchrow(
                        "SELECT id FROM teams WHERE name = $1 AND tournament_id = $2",
                        team, tournament_id,
                    )
                    if not tf:
                        return await interaction.followup.send(embed=_error_embed(f"Team '{team}' not found in this tournament."))
                    team_filter_id = tf['id']

                matches = await conn.fetch(
                    """SELECT m.id, m.team1_id, m.team2_id, m.banned_districts,
                              t1.name AS team1_name, t2.name AS team2_name
                       FROM matches m
                       JOIN teams t1 ON m.team1_id = t1.id
                       JOIN teams t2 ON m.team2_id = t2.id
                       WHERE m.tournament_id = $1 AND m.status IN ('pending','scheduled')
                       ORDER BY m.id""",
                    tournament_id,
                )

            if not matches:
                return await interaction.followup.send(embed=_error_embed("No pending or scheduled matches in this tournament."))

            captures = await pending_captures(pool, matches)
            reminders_sent, all_complete = [], []
            for m in matches:
                match_label = f"Match #{m['id']} ({m['team1_name']} vs {m['team2_name']})"

                for team_id in (m['team1_id'], m['team2_id']):
                    if team_filter_id and team_id != team_filter_id:
                        continue

                    async with pool.acquire() as conn:
                        team_record = await conn.fetchrow(
                            "SELECT id, name, channel_id, role_id FROM teams WHERE id = $1",
                            team_id,
                        )
                        if not team_record:
                            continue
                        submitted = await conn.fetch(
                            "SELECT district FROM bases WHERE team_id = $1 AND match_id = $2",
                            team_id, m['id'],
                        )

                    processing = captures.get((m['id'], team_id), {})
                    submitted_districts = {r['district'] for r in submitted}.union(processing)
                    # Filter out banned districts from missing list
                    banned = set(m['banned_districts'] or [])
                    missing = [d for d in range(9) if d not in submitted_districts and d not in banned]

                    if not missing and processing:
                        reminders_sent.append(f"{match_label}: **{team_record['name']}** — processing screenshots")
                        continue
                    if not missing:
                        all_complete.append(f"{match_label}: **{team_record['name']}** ✅")
                        continue

                    channel, role = await get_team_channel_and_role(interaction.guild, team_record)
                    if not channel:
                        reminders_sent.append(f"{match_label}: **{team_record['name']}** — ⚠️ No team channel")
                        continue

                    missing_lines = "\n".join(f"❌ {DISTRICT_NAMES[d]}" for d in missing)
                    remind_embed = discord.Embed(
                        title=f"⚠️ Missing Base Submissions (Match #{m['id']})",
                        description="Please submit the following bases before the match:",
                        color=discord.Color.orange(),
                    )
                    remind_embed.add_field(name="Missing Districts", value=missing_lines, inline=False)
                    
                    # Add note about banned districts if any exist
                    if banned:
                        banned_lines = "\n".join(f"🚫 {DISTRICT_NAMES[d]}" for d in sorted(banned))
                        remind_embed.add_field(name="Banned Districts (not needed)", value=banned_lines, inline=False)

                    ping = role.mention if role else team_record['name']
                    try:
                        await channel.send(content=ping, embed=remind_embed)
                        reminders_sent.append(
                            f"{match_label}: **{team_record['name']}** — reminded about {len(missing)} missing bases in {channel.mention}"
                        )
                    except Exception as e:
                        log.error(f"Failed to send reminder to {team_record['name']}: {e}")
                        reminders_sent.append(f"{match_label}: **{team_record['name']}** — ❌ Failed to send")

            summary_parts = []
            if team:
                summary_parts.append(f"**Reminders for: {team}**\n")
            if reminders_sent:
                summary_parts.append("**Reminders Sent:**")
                summary_parts.extend(reminders_sent)
            if all_complete:
                summary_parts.append("\n**All Bases Submitted:**")
                summary_parts.extend(all_complete)

            if not reminders_sent and not all_complete:
                return await interaction.followup.send(
                    embed=_error_embed("No teams found in pending/scheduled matches."))

            await interaction.followup.send(
                embed=discord.Embed(
                    title="🔔 Base Reminders Complete",
                    description="\n".join(summary_parts),
                    color=discord.Color.green(),
                )
            )

        except Exception as e:
            log.error(f"❌ remind-bases error: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))

    # ═════════════════════════════════════════════════════════════════════════
    # /reset-base-reminder
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="reset-base-reminder", description="Reset the auto-reminder status for a match (Tournament Admin only)")
    @app_commands.describe(
        match_id="The match to reset",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    @app_commands.autocomplete(match_id=pending_match_autocomplete)
    async def reset_base_reminder(self, interaction: discord.Interaction, match_id: str, empirical: Optional[bool] = True):
        await interaction.response.defer(ephemeral=empirical)
        try:
            pool = get_pool()
            async with pool.acquire() as conn:
                match = await conn.fetchrow(
                    "SELECT id, tournament_id FROM matches WHERE id = $1",
                    parse_match_id(match_id),
                )
                if not match:
                    return await interaction.followup.send(embed=_error_embed(f"Match #{match_id} does not exist."), ephemeral=True)

                if not await _is_admin(interaction.user.id, match['tournament_id']):
                    return await interaction.followup.send(embed=_permission_denied_embed(), ephemeral=True)

                await conn.execute(
                    "DELETE FROM settings WHERE key = $1",
                    f"base_reminder_sent_{match['id']}",
                )

            await interaction.followup.send(
                embed=discord.Embed(
                    title="✅ Reminder Reset",
                    description=(
                        f"Automatic base reminder status reset for Match #{match_id}. "
                        f"The bot will send reminders again when the scheduled time is reached."
                    ),
                    color=discord.Color.green(),
                ),
                ephemeral=True,
            )

        except ValueError as e:
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)
        except Exception as e:
            log.error(f"❌ reset-base-reminder error: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)

    # ═════════════════════════════════════════════════════════════════════════
    # Auto-reminder task (hourly, all tournaments)
    # ═════════════════════════════════════════════════════════════════════════

    @tasks.loop(hours=1)
    async def auto_remind_bases(self):
        """
        Auto-remind teams with missing bases.
        Weekend matches (Fri 12:30 → Mon 12:30 IST): remind Thursday 12:30 IST.
        Normal matches: remind 12 hours before match time.
        One reminder per match (tracked in settings table).
        """
        try:
            now_ist = datetime.utcnow().replace(tzinfo=pytz.UTC).astimezone(IST)
            log.info(f"[Auto Reminder] Checking at {now_ist.strftime('%Y-%m-%d %H:%M:%S')} IST")

            pool = get_pool()
            async with pool.acquire() as conn:
                matches = await conn.fetch(
                    """SELECT m.id, m.tournament_id, m.scheduled_time, m.banned_districts,
                              t1.id AS team1_id, t1.name AS team1_name,
                              t1.channel_id AS team1_channel, t1.role_id AS team1_role,
                              t2.id AS team2_id, t2.name AS team2_name,
                              t2.channel_id AS team2_channel, t2.role_id AS team2_role
                       FROM matches m
                       JOIN teams t1 ON m.team1_id = t1.id
                       JOIN teams t2 ON m.team2_id = t2.id
                       WHERE m.status IN ('pending','scheduled')
                         AND m.scheduled_time IS NOT NULL"""
                )

                captures = await pending_captures(conn, matches)
                for match in matches:
                    match_id = match['id']

                    already = await conn.fetchval(
                        "SELECT value FROM settings WHERE key = $1",
                        f"base_reminder_sent_{match_id}",
                    )
                    if already == "true":
                        continue

                    match_time_ist = match['scheduled_time'].replace(tzinfo=pytz.UTC).astimezone(IST)

                    weekend, previous_friday_1230 = is_weekend_window(match_time_ist)
                    if weekend:
                        reminder_time_ist = previous_friday_1230 - timedelta(days=1)  # Thursday 12:30 IST
                        reminder_type = "Weekend Match"
                    else:
                        reminder_time_ist = match_time_ist - timedelta(hours=REMIND_BEFORE_NORMAL_HOURS)
                        reminder_type = "Normal Match"

                    # Send within window: 30 min before to 1 hour after
                    time_until = (reminder_time_ist - now_ist).total_seconds()
                    if not (-1800 <= time_until <= 3600):
                        continue

                    reminder_summary = []
                    for tid, tname, tchannel, trole in (
                        (match['team1_id'], match['team1_name'], match['team1_channel'], match['team1_role']),
                        (match['team2_id'], match['team2_name'], match['team2_channel'], match['team2_role']),
                    ):
                        submitted = await conn.fetch(
                            "SELECT district FROM bases WHERE team_id = $1 AND match_id = $2",
                            tid, match_id,
                        )
                        processing = captures.get((match_id, tid), {})
                        submitted_districts = {r['district'] for r in submitted}.union(processing)
                        banned = set(match['banned_districts'] or [])
                        missing = [d for d in range(9) if d not in submitted_districts and d not in banned]

                        if not missing and processing:
                            reminder_summary.append(f"**{tname}**: Processing screenshots")
                            continue
                        if not missing:
                            reminder_summary.append(f"**{tname}**: ✅ All bases submitted")
                            continue
                        if not tchannel:
                            reminder_summary.append(f"**{tname}**: ⚠️ No team channel")
                            continue

                        # Find the guild that owns this channel
                        guild = None
                        for g in self.bot.guilds:
                            if g.get_channel(tchannel):
                                guild = g
                                break
                        if not guild:
                            reminder_summary.append(f"**{tname}**: ⚠️ Guild not found")
                            continue
                        team_channel = guild.get_channel(tchannel)
                        if not team_channel:
                            reminder_summary.append(f"**{tname}**: ⚠️ Channel not found")
                            continue

                        missing_lines = "\n".join(f"❌ {DISTRICT_NAMES[d]}" for d in missing)
                        remind_embed = discord.Embed(
                            title=f"🔔 Automatic Base Reminder (Match #{match_id})",
                            description=(
                                f"Your match is scheduled for "
                                f"**{match_time_ist.strftime('%A, %B %d at %I:%M %p IST')}**.\n\n"
                                f"Please submit your remaining bases as soon as possible!"
                            ),
                            color=discord.Color.orange(),
                        )
                        remind_embed.add_field(name="Missing Districts", value=missing_lines, inline=False)
                        
                        # Add note about banned districts if any exist
                        if banned:
                            banned_lines = "\n".join(f"🚫 {DISTRICT_NAMES[d]}" for d in sorted(banned))
                            remind_embed.add_field(name="Banned Districts (not needed)", value=banned_lines, inline=False)

                        role = guild.get_role(trole) if trole else None
                        ping = role.mention if role else tname
                        try:
                            await team_channel.send(content=ping, embed=remind_embed)
                            missing_names = ", ".join(DISTRICT_NAMES[d] for d in missing)
                            reminder_summary.append(f"**{tname}**: ✅ Reminded ({len(missing)} missing)\n  • {missing_names}")
                        except Exception as e:
                            log.error(f"[Auto Reminder] Failed for {tname}: {e}")
                            reminder_summary.append(f"**{tname}**: ❌ Failed to send")

                    # Mark reminded
                    await conn.execute(
                        """INSERT INTO settings (key, value) VALUES ($1, 'true')
                           ON CONFLICT (key) DO UPDATE SET value = 'true'""",
                        f"base_reminder_sent_{match_id}",
                    )

                    # Per-tournament admin log
                    settings = await conn.fetchrow(
                        "SELECT admin_log_channel_id FROM tournament_settings WHERE tournament_id = $1",
                        match['tournament_id'],
                    )
                    if settings and settings['admin_log_channel_id']:
                        admin_log_channel = self.bot.get_channel(settings['admin_log_channel_id'])
                        if admin_log_channel:
                            log_embed = discord.Embed(
                                title="🔔 Automatic Base Reminders Sent",
                                color=discord.Color.blue(),
                            )
                            log_embed.add_field(
                                name="Match",
                                value=f"#{match_id}: {match['team1_name']} vs {match['team2_name']}",
                                inline=False,
                            )
                            log_embed.add_field(
                                name="Match Time",
                                value=match_time_ist.strftime('%A, %B %d at %I:%M %p IST'),
                                inline=True,
                            )
                            log_embed.add_field(name="Type", value=reminder_type, inline=True)
                            log_embed.add_field(name="Status", value="\n".join(reminder_summary), inline=False)
                            try:
                                await admin_log_channel.send(embed=log_embed)
                            except Exception as e:
                                log.warning(f"[Auto Reminder] Admin log failed: {e}")

        except Exception as e:
            log.error(f"[Auto Reminder] Error: {e}", exc_info=True)

    @auto_remind_bases.before_loop
    async def before_auto_remind_bases(self):
        await self.bot.wait_until_ready()
        log.info("[Auto Reminder] Base reminder task started")


async def setup(bot: commands.Bot):
    await bot.add_cog(BasesCog(bot))
