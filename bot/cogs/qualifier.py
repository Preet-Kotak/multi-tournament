"""
Qualifier Cog

Qualifier score submission and leaderboards.

Input format: because modals allow max 5 inputs but there are 6 qualifier
districts, submission uses a SINGLE text field where each line is:
    District Name: stars percent
e.g.
    Capital Peak: 3 95
    Wizard Valley: 2 88

Visibility: qualifier scores are hidden from players while the tournament
status is 'qualifier'; they become public once the tournament is
active/paused/completed (see can_view_qualifier_scores).
"""

import discord
from discord.ext import commands
from discord import app_commands
import logging
from typing import Optional

from bot.db import get_pool, can_view_qualifier_scores, is_tournament_admin, is_super_admin
from bot.utils import (
    get_tournament_or_raise,
    get_active_tournament_or_raise,
    tournament_name_autocomplete,
    tournament_name_autocomplete_global,
)
from bot.utils.constants import DISTRICT_NAMES, resolve_district, QUALIFIER_DISTRICTS
from bot.utils.text_formatting import to_sans_serif_bold
from bot.utils.cache import cached_autocomplete

log = logging.getLogger(__name__)

RANK_EMOJIS = ["🥇", "🥈", "🥉"]


def _rank(position: int) -> str:
    return RANK_EMOJIS[position - 1] if position <= 3 else f"#{position}"


def _error_embed(msg: str) -> discord.Embed:
    return discord.Embed(title="❌ Error", description=msg, color=discord.Color.red())


async def _is_admin(user_id: int, tournament_id: int) -> bool:
    return await is_tournament_admin(user_id, tournament_id) or await is_super_admin(user_id)


@cached_autocomplete('qualifier_teams', ttl_seconds=60)
async def team_autocomplete(
    interaction: discord.Interaction,
    current: str,
) -> list[app_commands.Choice[str]]:
    """Team autocomplete for qualifier commands. Cached for 60 seconds."""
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
                    END ASC LIMIT 1""",
                interaction.guild.id,
            )
            if not tournament:
                return []
            teams = await conn.fetch(
                """SELECT name FROM teams
                   WHERE tournament_id = $1 AND is_approved = TRUE
                       AND LOWER(name) LIKE LOWER($2)
                   ORDER BY name LIMIT 25""",
                tournament['id'], f"%{current}%",
            )
        return [app_commands.Choice(name=t['name'], value=t['name']) for t in teams]
    except Exception:
        return []


def parse_qualifier_input(text: str) -> tuple[dict, list[str]]:
    """
    Parse the single text field. Each line: 'District Name: stars.percent' or 'District Name: stars percent'.

    Accepts:
      - 'Capital Peak: 3.92'   (dot separator)
      - 'Capital Peak: 3 92'   (space separator)
      - 'Capital Peak: 3 092'  (leading zero in percent, same as 92)
      - colon separators: full/half width

    Returns (parsed: {district_num: (stars, percent)}, errors: [str]).
    """
    parsed, errors = {}, []
    for raw_line in text.strip().splitlines():
        line = raw_line.strip()
        if not line:
            continue

        # Split on first colon (full or half width)
        name_part = score_part = None
        for sep in (':', '：'):
            if sep in line:
                name_part, score_part = line.split(sep, 1)
                break
        
        if name_part is None:
            errors.append(f"Missing colon: '{line}'")
            continue

        district_num = resolve_district(name_part.strip())
        if district_num is None:
            errors.append(f"Unknown district: '{name_part.strip()}'")
            continue

        score_part = score_part.strip()

        # Try dot separator first: "3.92" or "3.092"
        if '.' in score_part:
            parts = score_part.split('.', 1)
        else:
            # Space/dash/slash separator: "3 92" or "3-92" or "3/92"
            score_part = score_part.replace('-', ' ').replace('/', ' ')
            parts = score_part.split()

        if len(parts) < 2:
            errors.append(f"Need stars and percent for '{name_part.strip()}' — use format '3.92' or '3 92'")
            continue

        try:
            stars = int(parts[0])
            percent = int(parts[1])  # int() handles leading zeros: "092" -> 92
        except ValueError:
            errors.append(f"Numbers required for '{name_part.strip()}': got '{score_part}'")
            continue

        if not (0 <= stars <= 3):
            errors.append(f"Stars must be 0-3 for '{name_part.strip()}'")
            continue
        if not (0 <= percent <= 100):
            errors.append(f"Percent must be 0-100 for '{name_part.strip()}'")
            continue

        parsed[district_num] = (stars, percent)
    return parsed, errors


class QualifierSubmitModal(discord.ui.Modal, title="Qualifier Scores"):
    """Single text field with all district scores (colon format)."""

    def __init__(self, bot, tournament_id: int, tournament_name: str,
                 team_id: int, team_name: str, qualifier_districts: list, existing: dict, qualifier_type: str = "offensive"):
        super().__init__()
        self.bot = bot
        self.tournament_id = tournament_id
        self.tournament_name = tournament_name
        self.team_id = team_id
        self.team_name = team_name
        self.qualifier_districts = qualifier_districts
        self.qualifier_type = qualifier_type

        # Prefill with existing scores
        default_lines = []
        for d in qualifier_districts:
            if d in existing:
                s, p = existing[d]
                default_lines.append(f"{DISTRICT_NAMES[d]}: {s} {p}")
        default = "\n".join(default_lines) if default_lines else (
            "\n".join(f"{DISTRICT_NAMES[d]}: " for d in qualifier_districts)
        )

        self.scores_input = discord.ui.TextInput(
            label="District: stars.percent (one per line)",
            style=discord.TextStyle.paragraph,
            placeholder="Capital Peak: 3.95\nWizard Valley: 2.88\n...",
            default=default,
            required=True,
            max_length=400,
        )
        self.add_item(self.scores_input)

    async def on_submit(self, interaction: discord.Interaction):
        await interaction.response.defer(ephemeral=True)

        parsed, errors = parse_qualifier_input(self.scores_input.value)

        # Only qualifier districts are accepted
        invalid = [d for d in parsed if d not in self.qualifier_districts]
        for d in invalid:
            errors.append(f"{DISTRICT_NAMES[d]} is not a qualifier district in this tournament")

        if errors:
            err_text = "\n".join(f"• {e}" for e in errors[:10])
            return await interaction.followup.send(
                embed=_error_embed(f"**Some lines could not be parsed:**\n{err_text}\n\nNothing was saved. "
                                   f"Format: `District Name: 3.92` or `District Name: 3 92`"),
                ephemeral=True,
            )

        if not parsed:
            return await interaction.followup.send(
                embed=_error_embed("No valid scores found. Format: `District Name: 3.92` or `District Name: 3 92`"),
                ephemeral=True,
            )

        pool = get_pool()
        async with pool.acquire() as conn:
            for district_num, (stars, percent) in parsed.items():
                # Upsert using district integer (not name)
                await conn.execute(
                    """INSERT INTO qualifier_scores
                           (team_id, district, stars, percent, submitted_by, tournament_id, qualifier_type)
                       VALUES ($1, $2, $3, $4, $5, $6, $7)
                       ON CONFLICT (team_id, district, qualifier_type)
                       DO UPDATE SET stars = $3, percent = $4,
                                     submitted_by = $5, submitted_at = NOW()""",
                    self.team_id, district_num, stars, percent,
                    interaction.user.id, self.tournament_id, self.qualifier_type,
                )

        # Confirmation embed listing saved scores
        lines = [f"**{DISTRICT_NAMES[d]}:** {s}⭐ {p}%" for d, (s, p) in sorted(parsed.items())]
        await interaction.followup.send(
            embed=discord.Embed(
                title=f"✅ Qualifier Scores Saved — {to_sans_serif_bold(self.team_name)}",
                description="\n".join(lines),
                color=discord.Color.green(),
            ),
            ephemeral=True,
        )

        # Admin log
        try:
            settings = await pool.fetchrow(
                "SELECT admin_log_channel_id FROM tournament_settings WHERE tournament_id = $1",
                self.tournament_id,
            )
            if settings and settings['admin_log_channel_id']:
                channel = self.bot.get_channel(settings['admin_log_channel_id'])
                if channel:
                    log_embed = discord.Embed(
                        title="🎯 Qualifier Scores Submitted",
                        color=discord.Color.blue(),
                    )
                    log_embed.add_field(name="Tournament", value=self.tournament_name, inline=True)
                    log_embed.add_field(name="Team", value=self.team_name, inline=True)
                    log_embed.add_field(name="Districts", value=str(len(parsed)), inline=True)
                    log_embed.add_field(name="Scores", value="\n".join(lines), inline=False)
                    log_embed.add_field(name="Submitted By", value=f"<@{interaction.user.id}>", inline=False)
                    await channel.send(embed=log_embed)
        except Exception as e:
            log.warning(f"Could not post qualifier admin log: {e}")


class QualifierCog(commands.Cog):
    """Qualifier submission and leaderboards."""

    def __init__(self, bot: commands.Bot):
        self.bot = bot

    # ═════════════════════════════════════════════════════════════════════════
    # /qualifier-submit
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="qualifier-submit", description="Submit qualifier scores for a team (Tournament Admin only)")
    @app_commands.autocomplete(team=team_autocomplete, tournament=tournament_name_autocomplete_global)
    @app_commands.describe(
        team="The team to submit scores for",
        tournament="Tournament name or initials (defaults to active)",
        type="Qualifier type: 'offensive' or 'defensive' (defaults to offensive)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    @app_commands.choices(type=[
        app_commands.Choice(name="Offensive", value="offensive"),
        app_commands.Choice(name="Defensive", value="defensive"),
    ])
    async def qualifier_submit(
        self,
        interaction: discord.Interaction,
        team: str,
        tournament: Optional[str] = None,
        type: Optional[str] = "offensive",
        empirical: Optional[bool] = True,
    ):
        try:
            # Normalize type parameter
            qualifier_type = str(type).lower() if type else "offensive"
            if qualifier_type not in ("offensive", "defensive"):
                return await interaction.response.send_message(
                    embed=_error_embed("Type must be 'offensive' or 'defensive'."), ephemeral=True
                )
            
            tournament_data = await (get_tournament_or_raise(tournament) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            if not await _is_admin(interaction.user.id, tournament_id):
                return await interaction.response.send_message(
                    embed=discord.Embed(
                        title="❌ Permission Denied",
                        description="Only tournament admins can submit qualifier scores.",
                        color=discord.Color.red(),
                    ),
                    ephemeral=True,
                )

            pool = get_pool()
            async with pool.acquire() as conn:
                team_row = await conn.fetchrow(
                    "SELECT id, name FROM teams WHERE name = $1 AND tournament_id = $2",
                    team, tournament_id,
                )
                if not team_row:
                    return await interaction.response.send_message(
                        embed=_error_embed(f"Team '{team}' not found in {tournament_data['name']}."), ephemeral=True
                    )

                settings = await conn.fetchrow(
                    "SELECT qualifier_districts, has_qualifiers, has_defensive_qualifier FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id,
                )

                # Existing scores (to prefill the modal)
                existing = {}
                for r in await conn.fetch(
                    "SELECT district, stars, percent FROM qualifier_scores WHERE team_id = $1 AND tournament_id = $2 AND qualifier_type = $3",
                    team_row['id'], tournament_id, qualifier_type,
                ):
                    d = resolve_district(r['district'])
                    if d is not None:
                        existing[d] = (r['stars'], r['percent'])

            if settings and settings['has_qualifiers'] is False:
                return await interaction.response.send_message(
                    embed=_error_embed(f"{tournament_data['name']} has qualifiers disabled."), ephemeral=True
                )
            
            # Check if defensive qualifier is enabled for defensive type
            if qualifier_type == "defensive" and (not settings or not settings['has_defensive_qualifier']):
                return await interaction.response.send_message(
                    embed=_error_embed(f"{tournament_data['name']} does not have defensive qualifier enabled."), ephemeral=True
                )

            q_districts = (settings['qualifier_districts'] if settings and settings['qualifier_districts']
                           else [resolve_district(n) for n in QUALIFIER_DISTRICTS])
            q_districts = [d for d in q_districts if d is not None]

            modal = QualifierSubmitModal(
                self.bot, tournament_id, tournament_data['name'],
                team_row['id'], team_row['name'], q_districts, existing, qualifier_type,
            )
            await interaction.response.send_modal(modal)

        except Exception as e:
            log.error(f"❌ qualifier-submit: {e}", exc_info=True)
            if not interaction.response.is_done():
                await interaction.response.send_message(embed=_error_embed(str(e)), ephemeral=True)

    # ═════════════════════════════════════════════════════════════════════════
    # /qualifier-lb
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="qualifier-lb", description="Qualifier leaderboard (ranked by total score)")
    @app_commands.autocomplete(tournament=tournament_name_autocomplete_global)
    @app_commands.describe(
        tournament="Tournament name or initials (defaults to active)",
        type="Leaderboard type: 'offensive' (high score wins) or 'defensive' (low score wins) — defaults to offensive",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    async def qualifier_lb(
        self,
        interaction: discord.Interaction,
        tournament: Optional[str] = None,
        type: Optional[str] = "offensive",
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            # Normalize type parameter
            lb_type = str(type).lower() if type else "offensive"
            if lb_type not in ("offensive", "defensive"):
                return await interaction.followup.send(embed=_error_embed("Type must be 'offensive' or 'defensive'."), ephemeral=True)

            tournament_data = await (get_tournament_or_raise(tournament) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            # Visibility check
            if not await can_view_qualifier_scores(interaction.user.id, tournament_id):
                return await interaction.followup.send(
                    embed=discord.Embed(
                        title="🔒 Qualifier Scores Hidden",
                        description=(
                            f"Qualifier scores for {tournament_data['name']} are hidden from players "
                            f"while the qualifier round is running. They become public when the "
                            f"tournament moves to **active**."
                        ),
                        color=discord.Color.dark_grey(),
                    )
                )

            pool = get_pool()
            async with pool.acquire() as conn:
                # For offensive: sort DESC (high wins)
                # For defensive: sort ASC (low wins)
                sort_order = "ASC" if lb_type == "defensive" else "DESC"
                rows = await conn.fetch(
                    f"""SELECT t.name AS team_name,
                              SUM(qs.stars) AS total_stars,
                              SUM(qs.percent) AS total_percent,
                              COUNT(*) AS districts_submitted
                       FROM qualifier_scores qs
                       JOIN teams t ON qs.team_id = t.id
                       WHERE qs.tournament_id = $1 AND qs.qualifier_type = $2
                       GROUP BY t.id, t.name
                       ORDER BY total_stars {sort_order}, total_percent {sort_order}""",
                    tournament_id, lb_type,
                )

            if not rows:
                return await interaction.followup.send(
                    embed=_error_embed(f"No qualifier scores submitted in {tournament_data['name']} yet."))

            lines = [
                f"{_rank(i)} {to_sans_serif_bold(r['team_name'])} — "
                f"{r['total_stars']}⭐ {r['total_percent']}% ({r['districts_submitted']} districts)"
                for i, r in enumerate(rows, 1)
            ]

            type_title = "Defensive" if lb_type == "defensive" else "Offensive"
            await interaction.followup.send(
                embed=discord.Embed(
                    title=f"🎯 Qualifier Leaderboard ({type_title}) — {tournament_data['name']}",
                    description="\n".join(lines),
                    color=discord.Color.gold(),
                )
            )

        except Exception as e:
            log.error(f"❌ qualifier-lb: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))

    # ═════════════════════════════════════════════════════════════════════════
    # /qualifier-team-info
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="qualifier-team-info", description="Team's per-district qualifier scores")
    @app_commands.autocomplete(team=team_autocomplete, tournament=tournament_name_autocomplete_global)
    @app_commands.describe(
        team="The team",
        tournament="Tournament name or initials (defaults to active)",
        type="Qualifier type: 'offensive' or 'defensive' (defaults to offensive)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    @app_commands.choices(type=[
        app_commands.Choice(name="Offensive", value="offensive"),
        app_commands.Choice(name="Defensive", value="defensive"),
    ])
    async def qualifier_team_info(
        self,
        interaction: discord.Interaction,
        team: str,
        tournament: Optional[str] = None,
        type: Optional[str] = "offensive",
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            # Normalize type parameter
            team_type = str(type).lower() if type else "offensive"
            if team_type not in ("offensive", "defensive"):
                return await interaction.followup.send(
                    embed=_error_embed("Type must be 'offensive' or 'defensive'."), ephemeral=True
                )
            
            tournament_data = await (get_tournament_or_raise(tournament) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            if not await can_view_qualifier_scores(interaction.user.id, tournament_id):
                return await interaction.followup.send(
                    embed=discord.Embed(
                        title="🔒 Qualifier Scores Hidden",
                        description="Qualifier scores are hidden from players during the qualifier round.",
                        color=discord.Color.dark_grey(),
                    )
                )

            pool = get_pool()
            async with pool.acquire() as conn:
                team_row = await conn.fetchrow(
                    "SELECT id, name FROM teams WHERE name = $1 AND tournament_id = $2",
                    team, tournament_id,
                )
                if not team_row:
                    return await interaction.followup.send(
                        embed=_error_embed(f"Team '{team}' not found in {tournament_data['name']}."))

                settings = await conn.fetchrow(
                    "SELECT qualifier_districts FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id,
                )
                rows = await conn.fetch(
                    "SELECT district, stars, percent FROM qualifier_scores WHERE team_id = $1 AND tournament_id = $2 AND qualifier_type = $3",
                    team_row['id'], tournament_id, team_type,
                )

            q_districts = (settings['qualifier_districts'] if settings and settings['qualifier_districts']
                           else [resolve_district(n) for n in QUALIFIER_DISTRICTS])
            q_districts = [d for d in q_districts if d is not None]

            scores = {}
            for r in rows:
                d = resolve_district(r['district'])
                if d is not None:
                    scores[d] = (r['stars'], r['percent'])

            lines = []
            total_stars = total_percent = 0
            for d in q_districts:
                if d in scores:
                    s, p = scores[d]
                    lines.append(f"**{DISTRICT_NAMES[d]}:** {s}⭐ {p}%")
                    total_stars += s
                    total_percent += p
                else:
                    lines.append(f"**{DISTRICT_NAMES[d]}:** — (not submitted)")
            lines.append(f"\n**Total: {total_stars}⭐ {total_percent}%** ({len(scores)}/{len(q_districts)} districts)")

            await interaction.followup.send(
                embed=discord.Embed(
                    title=f"🎯 Qualifier Scores ({team_type.capitalize()}) — {to_sans_serif_bold(team_row['name'])}",
                    description="\n".join(lines),
                    color=discord.Color.blurple(),
                )
            )

        except Exception as e:
            log.error(f"❌ qualifier-team-info: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))

    # ═════════════════════════════════════════════════════════════════════════
    # /qualifier-district-lb
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="qualifier-district-lb", description="Qualifier rankings for one district")
    @app_commands.autocomplete(tournament=tournament_name_autocomplete_global)
    @app_commands.describe(
        district="The qualifier district",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    async def qualifier_district_lb(
        self,
        interaction: discord.Interaction,
        district: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await (get_tournament_or_raise(tournament) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            if not await can_view_qualifier_scores(interaction.user.id, tournament_id):
                return await interaction.followup.send(
                    embed=discord.Embed(
                        title="🔒 Qualifier Scores Hidden",
                        description="Qualifier scores are hidden from players during the qualifier round.",
                        color=discord.Color.dark_grey(),
                    )
                )

            district_num = resolve_district(district)
            if district_num is None:
                return await interaction.followup.send(embed=_error_embed(f"District '{district}' not found."))

            pool = get_pool()
            async with pool.acquire() as conn:
                settings = await conn.fetchrow(
                    "SELECT qualifier_districts FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id,
                )
                q_districts = (settings['qualifier_districts'] if settings and settings['qualifier_districts']
                               else [resolve_district(n) for n in QUALIFIER_DISTRICTS])
                if district_num not in [d for d in q_districts if d is not None]:
                    return await interaction.followup.send(
                        embed=_error_embed(f"{DISTRICT_NAMES[district_num]} is not a qualifier district in this tournament."))

                rows = await conn.fetch(
                    """SELECT t.name AS team_name, qs.stars, qs.percent
                       FROM qualifier_scores qs
                       JOIN teams t ON qs.team_id = t.id
                       WHERE qs.tournament_id = $1 AND qs.district = $2
                       ORDER BY qs.stars DESC, qs.percent DESC""",
                    tournament_id, district_num,
                )

            if not rows:
                return await interaction.followup.send(
                    embed=_error_embed(f"No scores submitted for **{DISTRICT_NAMES[district_num]}** yet."))

            lines = [
                f"{_rank(i)} {to_sans_serif_bold(r['team_name'])} — {r['stars']}⭐ {r['percent']}%"
                for i, r in enumerate(rows, 1)
            ]

            await interaction.followup.send(
                embed=discord.Embed(
                    title=f"🎯 {DISTRICT_NAMES[district_num]} — Qualifier Rankings",
                    description="\n".join(lines),
                    color=discord.Color.gold(),
                )
            )

        except Exception as e:
            log.error(f"❌ qualifier-district-lb: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))


async def setup(bot: commands.Bot):
    await bot.add_cog(QualifierCog(bot))
