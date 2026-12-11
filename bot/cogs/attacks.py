"""
Attack Management Cog

Handles attack logging, editing, and attacker reassignment.
Tournament admin commands with multi-tournament filtering.

Attack flow (per district, per team, per match):
  Attack 1: stars_before=0, percent_before=0
  Attack 2: stars_before = Attack 1's after values (must match)
  district_scores updated to Attack 2's final values
  player_district_stats completed only if both attacks by same player
  Scoreboard message refreshed after every change
"""

import discord
from discord.ext import commands
from discord import app_commands
import logging
from typing import Optional

from bot.db import get_pool, is_tournament_admin, is_super_admin
from bot.utils import (
    get_tournament_or_raise,
    get_active_tournament_or_raise,
    tournament_name_autocomplete,
)
from bot.utils.constants import DISTRICT_NAMES, resolve_district
from bot.utils.discord_helpers import fetch_player_link
from bot.utils.text_formatting import to_sans_serif_bold
from bot.utils.cache import cached_autocomplete

log = logging.getLogger(__name__)


# ─────────────────────────────────────────────────────────────────────────────
# Autocomplete
# ─────────────────────────────────────────────────────────────────────────────

@cached_autocomplete('districts', ttl_seconds=300)
async def district_autocomplete(
    interaction: discord.Interaction,
    current: str,
) -> list[app_commands.Choice[str]]:
    """District names, filtered by the tournament's enabled districts. Cached for 5 minutes."""
    pool = get_pool()
    try:
        async with pool.acquire() as conn:
            tournament = await conn.fetchrow(
                """SELECT ts.enabled_districts
                   FROM tournaments t
                   JOIN tournament_settings ts ON ts.tournament_id = t.id
                   WHERE t.server_id = $1 AND t.is_deleted = FALSE
                       AND t.status IN ('registration','qualifier','active','paused')
                   ORDER BY CASE t.status
                        WHEN 'registration' THEN 1
                        WHEN 'qualifier'   THEN 2
                        WHEN 'active'      THEN 3
                        WHEN 'paused'      THEN 4
                    END ASC
                   LIMIT 1""",
                interaction.guild.id,
            )
        enabled = tournament['enabled_districts'] if tournament and tournament['enabled_districts'] else list(range(9))
        return [
            app_commands.Choice(name=f"{d} - {DISTRICT_NAMES[d]}", value=str(d))
            for d in sorted(enabled)
            if current.lower() in f"{d} {DISTRICT_NAMES[d]}".lower()
        ][:25]
    except Exception:
        return [
            app_commands.Choice(name=f"{d} - {DISTRICT_NAMES[d]}", value=str(d))
            for d in range(9)
            if current.lower() in DISTRICT_NAMES[d].lower()
        ][:25]


def match_autocomplete_factory(allowed_statuses: tuple):
    """Build a match autocomplete limited to given statuses in the server's tournament."""
    
    @cached_autocomplete(f'matches_{"_".join(allowed_statuses)}', ttl_seconds=30)
    async def autocomplete(interaction: discord.Interaction, current: str) -> list[app_commands.Choice[str]]:
        pool = get_pool()
        try:
            async with pool.acquire() as conn:
                tournament = await conn.fetchrow(
                    """SELECT id FROM tournaments
                       WHERE server_id = $1 AND is_deleted = FALSE
                       ORDER BY CASE status
                            WHEN 'registration' THEN 1
                            WHEN 'qualifier'   THEN 2
                            WHEN 'active'      THEN 3
                            WHEN 'paused'      THEN 4
                            WHEN 'completed'   THEN 5
                            ELSE 6
                        END ASC, created_at DESC
                       LIMIT 1""",
                    interaction.guild.id,
                )
                if not tournament:
                    return []
                statuses = list(allowed_statuses)
                matches = await conn.fetch(
                    """SELECT m.id, m.status, t1.name AS team1, t2.name AS team2
                       FROM matches m
                       JOIN teams t1 ON m.team1_id = t1.id
                       JOIN teams t2 ON m.team2_id = t2.id
                       WHERE m.tournament_id = $1 AND m.status = ANY($2::text[])
                       ORDER BY m.id DESC LIMIT 25""",
                    tournament['id'], statuses,
                )
            choices = []
            for m in matches:
                label = f"#{m['id']}: {m['team1']} vs {m['team2']} ({m['status']})"
                if current.lower() in label.lower():
                    choices.append(app_commands.Choice(name=label[:100], value=str(m['id'])))
            return choices
        except Exception:
            return []
    return autocomplete


def match_autocomplete_factory_global(allowed_statuses: tuple):
    """Build a match autocomplete (cross-server) limited to given statuses."""
    
    @cached_autocomplete(f'matches_global_{"_".join(allowed_statuses)}', ttl_seconds=30)
    async def autocomplete(interaction: discord.Interaction, current: str) -> list[app_commands.Choice[str]]:
        pool = get_pool()
        try:
            async with pool.acquire() as conn:
                statuses = list(allowed_statuses)
                # Search across ALL tournaments, show tournament initials in label
                matches = await conn.fetch(
                    """SELECT m.id, m.status, t1.name AS team1, t2.name AS team2, tour.initials
                       FROM matches m
                       JOIN teams t1 ON m.team1_id = t1.id
                       JOIN teams t2 ON m.team2_id = t2.id
                       JOIN tournaments tour ON m.tournament_id = tour.id
                       WHERE tour.is_deleted = FALSE AND m.status = ANY($1::text[])
                       ORDER BY m.id DESC LIMIT 25""",
                    statuses,
                )
            choices = []
            for m in matches:
                label = f"#{m['id']}: {m['team1']} vs {m['team2']} [{m['initials']}] ({m['status']})"
                if current.lower() in label.lower():
                    choices.append(app_commands.Choice(name=label[:100], value=str(m['id'])))
            return choices
        except Exception:
            return []
    return autocomplete


active_match_autocomplete = match_autocomplete_factory(('active',))
active_or_completed_match_autocomplete = match_autocomplete_factory(('active', 'completed'))


@cached_autocomplete('teams_in_match', ttl_seconds=60)
async def team_in_match_autocomplete(
    interaction: discord.Interaction,
    current: str,
) -> list[app_commands.Choice[str]]:
    """Teams in the server's tournament (for the team parameter). Cached for 60 seconds."""
    pool = get_pool()
    try:
        async with pool.acquire() as conn:
            tournament = await conn.fetchrow(
                """SELECT id FROM tournaments
                   WHERE server_id = $1 AND is_deleted = FALSE
                   ORDER BY CASE status
                        WHEN 'registration' THEN 1
                        WHEN 'qualifier'   THEN 2
                        WHEN 'active'      THEN 3
                        WHEN 'paused'      THEN 4
                        WHEN 'completed'   THEN 5
                        ELSE 6
                    END ASC, created_at DESC
                   LIMIT 1""",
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


# ─────────────────────────────────────────────────────────────────────────────
# Helpers
# ─────────────────────────────────────────────────────────────────────────────

async def _is_admin(user_id: int, tournament_id: int) -> bool:
    return await is_tournament_admin(user_id, tournament_id) or await is_super_admin(user_id)


def _error_embed(msg: str) -> discord.Embed:
    return discord.Embed(title="❌ Error", description=msg, color=discord.Color.red())


def _permission_denied_embed() -> discord.Embed:
    return discord.Embed(
        title="❌ Permission Denied",
        description="Only tournament admins can run this command.",
        color=discord.Color.red(),
    )


def parse_match_id(raw) -> int:
    """Extract a match ID from '3', '#3', or '#3: TeamA vs TeamB (active)'."""
    import re
    m = re.search(r'#?(\d+)', str(raw))
    if not m:
        raise ValueError(f"Could not read a match ID from '{raw}'. Use the autocomplete or '#<id>'.")
    return int(m.group(1))


async def get_match_or_raise(conn, match_id: int, tournament_id: int) -> dict:
    """Fetch match, validating it belongs to the tournament. Returns match + team names."""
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


async def update_player_district_stats(match_id: int, team_id: int, district: int):
    """
    Update player_district_stats for a district.

    If both attacks are by the SAME player: upsert completed=TRUE with
    Attack 2's final stars/percent.
    If different players (or incomplete): delete existing records.
    """
    pool = get_pool()
    async with pool.acquire() as conn:
        attacks = await conn.fetch(
            """SELECT attacker_id, stars_after, percent_after, attack_num
               FROM attacks
               WHERE match_id = $1 AND team_id = $2 AND district = $3
               ORDER BY attack_num""",
            match_id, team_id, district,
        )

        if len(attacks) == 2 and attacks[0]["attacker_id"] == attacks[1]["attacker_id"]:
            player_id = attacks[0]["attacker_id"]
            final_stars = attacks[1]["stars_after"]
            final_percent = attacks[1]["percent_after"]
            await conn.execute(
                """INSERT INTO player_district_stats
                       (player_id, match_id, district, completed, final_stars, final_percent)
                   VALUES ($1, $2, $3, TRUE, $4, $5)
                   ON CONFLICT (player_id, match_id, district)
                   DO UPDATE SET completed = TRUE, final_stars = $4, final_percent = $5""",
                player_id, match_id, district, final_stars, final_percent,
            )
        else:
            for attack in attacks:
                await conn.execute(
                    """DELETE FROM player_district_stats
                       WHERE player_id = $1 AND match_id = $2 AND district = $3""",
                    attack["attacker_id"], match_id, district,
                )


async def refresh_scoreboard(bot, match: dict):
    """Refresh the scoreboard message in the results channel after a score change."""
    try:
        if not match.get('scoreboard_message_id') or not match.get('scoreboard_channel_id'):
            return
        from bot.services.scoreboard import refresh_scoreboard_message
        await refresh_scoreboard_message(
            bot,
            match['scoreboard_channel_id'],
            match['scoreboard_message_id'],
            match['id'],
            match['team1_name'],
            match['team2_name'],
        )
    except Exception as e:
        log.warning(f"Could not refresh scoreboard for match #{match['id']}: {e}")


async def log_to_admin_channel(bot, guild, tournament_id: int, embed: discord.Embed):
    """Send an embed to the tournament's admin log channel."""
    try:
        pool = get_pool()
        settings = await pool.fetchrow(
            "SELECT admin_log_channel_id FROM tournament_settings WHERE tournament_id = $1",
            tournament_id,
        )
        if settings and settings['admin_log_channel_id']:
            channel = bot.get_channel(settings['admin_log_channel_id'])
            if channel:
                await channel.send(embed=embed)
    except Exception as e:
        log.warning(f"Could not post to admin log: {e}")


async def validate_district_in_tournament(conn, district_num: int, tournament_id: int) -> bool:
    """Check the district is in the tournament's enabled_districts."""
    settings = await conn.fetchrow(
        "SELECT enabled_districts FROM tournament_settings WHERE tournament_id = $1",
        tournament_id,
    )
    if not settings or not settings['enabled_districts']:
        return True  # default: all 0-8 enabled
    return district_num in settings['enabled_districts']


async def validate_district_in_match(conn, district_num: int, match_id: int, tournament_id: int) -> tuple[bool, str]:
    """
    Check district is enabled in tournament AND not banned for this match.
    Returns (is_valid, error_message).
    """
    settings = await conn.fetchrow(
        "SELECT enabled_districts FROM tournament_settings WHERE tournament_id = $1",
        tournament_id,
    )
    if settings and settings['enabled_districts']:
        if district_num not in settings['enabled_districts']:
            return False, f"District {district_num} is not enabled in this tournament."

    match = await conn.fetchrow(
        "SELECT banned_districts FROM matches WHERE id = $1", match_id
    )
    if match and match['banned_districts'] and district_num in match['banned_districts']:
        from bot.utils.constants import DISTRICT_NAMES
        return False, f"**{DISTRICT_NAMES[district_num]}** is banned for this match."

    return True, ""


# ─────────────────────────────────────────────────────────────────────────────
# Modal
# ─────────────────────────────────────────────────────────────────────────────

class EditAttackModal(discord.ui.Modal, title="Edit Attack Details"):
    """Form to edit both attacks' stars and percent for a district."""

    def __init__(self, bot, match: dict, district: int, team_id: int, team_name: str, prefill: dict):
        super().__init__()
        self.bot = bot
        self.match = match
        self.district = district
        self.team_id = team_id
        self.team_name = team_name

        self.attack1_stars = discord.ui.TextInput(
            label="Attack 1 Stars (0-3)",
            placeholder="Enter stars (0-3)",
            default=str(prefill.get("attack1_stars", 0)),
            min_length=1, max_length=1, required=True,
        )
        self.attack1_percent = discord.ui.TextInput(
            label="Attack 1 Percent (0-100)",
            placeholder="Enter percent (0-100)",
            default=str(prefill.get("attack1_percent", 0)),
            min_length=1, max_length=3, required=True,
        )
        self.attack2_stars = discord.ui.TextInput(
            label="Attack 2 Stars (0-3)",
            placeholder="Enter stars (0-3)",
            default=str(prefill.get("attack2_stars", 0)),
            min_length=1, max_length=1, required=True,
        )
        self.attack2_percent = discord.ui.TextInput(
            label="Attack 2 Percent (0-100)",
            placeholder="Enter percent (0-100)",
            default=str(prefill.get("attack2_percent", 0)),
            min_length=1, max_length=3, required=True,
        )
        self.add_item(self.attack1_stars)
        self.add_item(self.attack1_percent)
        self.add_item(self.attack2_stars)
        self.add_item(self.attack2_percent)

    async def on_submit(self, interaction: discord.Interaction):
        await interaction.response.defer(ephemeral=True)
        try:
            a1_stars = int(self.attack1_stars.value)
            a1_percent = int(self.attack1_percent.value)
            a2_stars = int(self.attack2_stars.value)
            a2_percent = int(self.attack2_percent.value)
        except ValueError:
            await interaction.followup.send(embed=_error_embed("All values must be numbers."), ephemeral=True)
            return

        if not (0 <= a1_stars <= 3 and 0 <= a2_stars <= 3):
            await interaction.followup.send(embed=_error_embed("Stars must be between 0 and 3."), ephemeral=True)
            return
        if not (0 <= a1_percent <= 100 and 0 <= a2_percent <= 100):
            await interaction.followup.send(embed=_error_embed("Percent must be between 0 and 100."), ephemeral=True)
            return
        if a2_stars < a1_stars:
            await interaction.followup.send(embed=_error_embed("Attack 2 stars must be >= Attack 1 stars."), ephemeral=True)
            return

        pool = get_pool()
        async with pool.acquire() as conn:
            attacks = await conn.fetch(
                """SELECT id, attack_num FROM attacks
                   WHERE match_id = $1 AND team_id = $2 AND district = $3
                   ORDER BY attack_num""",
                self.match['id'], self.team_id, self.district,
            )
            if len(attacks) >= 1:
                # Attack 1: before stays 0, after = new values
                await conn.execute(
                    "UPDATE attacks SET stars_after = $1, percent_after = $2 WHERE id = $3",
                    a1_stars, a1_percent, attacks[0]["id"],
                )
            if len(attacks) >= 2:
                # Attack 2: before MUST match Attack 1's new after values
                await conn.execute(
                    """UPDATE attacks
                       SET stars_before = $1, percent_before = $2,
                           stars_after = $3, percent_after = $4
                       WHERE id = $5""",
                    a1_stars, a1_percent, a2_stars, a2_percent, attacks[1]["id"],
                )
            await conn.execute(
                """UPDATE district_scores
                   SET current_stars = $1, current_percent = $2,
                       attack1_done = TRUE, attack2_done = TRUE
                   WHERE match_id = $3 AND team_id = $4 AND district = $5""",
                a2_stars, a2_percent, self.match['id'], self.team_id, self.district,
            )

        await update_player_district_stats(self.match['id'], self.team_id, self.district)
        await refresh_scoreboard(self.bot, self.match)

        district_name = DISTRICT_NAMES[self.district]
        await interaction.followup.send(
            embed=discord.Embed(
                title="✅ Attack Edited",
                description=(
                    f"Updated attacks for **{self.team_name}** at **{district_name}**:\n"
                    f"Attack 1: {a1_stars}⭐ {a1_percent}%\n"
                    f"Attack 2: {a2_stars}⭐ {a2_percent}%"
                ),
                color=discord.Color.green(),
            ),
            ephemeral=True,
        )

        # Admin log
        log_embed = discord.Embed(
            title="✏️ Attacks Edited",
            color=discord.Color.orange(),
        )
        log_embed.add_field(name="Match", value=f"#{self.match['id']}: {self.match['team1_name']} vs {self.match['team2_name']}", inline=False)
        log_embed.add_field(name="Team", value=self.team_name, inline=True)
        log_embed.add_field(name="District", value=district_name, inline=True)
        log_embed.add_field(
            name="New Values",
            value=f"Attack 1: {a1_stars}⭐ {a1_percent}%\nAttack 2: {a2_stars}⭐ {a2_percent}%",
            inline=False,
        )
        editor_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
        log_embed.add_field(name="Edited By", value=editor_link, inline=False)
        await log_to_admin_channel(self.bot, interaction.guild, self.match['tournament_id'], log_embed)


# ─────────────────────────────────────────────────────────────────────────────
# Cog
# ─────────────────────────────────────────────────────────────────────────────

class AttacksCog(commands.Cog):
    """Attack management commands for tournament admins."""

    def __init__(self, bot: commands.Bot):
        self.bot = bot

    # ═════════════════════════════════════════════════════════════════════════
    # /log-attack
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="log-attack", description="Log both attacks for a district (Tournament Admin only)")
    @app_commands.describe(
        match_id="The active match",
        district="The district",
        team="The attacking team",
        attacker1="Player who did attack 1",
        attack1_stars="Stars after attack 1 (0-3)",
        attack1_percent="Percent after attack 1 (0-100)",
        attack2_stars="Stars after attack 2 (0-3)",
        attack2_percent="Percent after attack 2 (0-100)",
        attacker2="Player who did attack 2 (defaults to attacker1)",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    @app_commands.autocomplete(
        match_id=active_match_autocomplete,
        district=district_autocomplete,
        team=team_in_match_autocomplete,
        tournament=tournament_name_autocomplete,
    )
    async def log_attack(
        self,
        interaction: discord.Interaction,
        match_id: str,
        district: str,
        team: str,
        attacker1: discord.Member,
        attack1_stars: int,
        attack1_percent: int,
        attack2_stars: int,
        attack2_percent: int,
        attacker2: Optional[discord.Member] = None,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            # Resolve tournament (parameter or active in server)
            tournament_data = await (get_tournament_or_raise(tournament, interaction.guild.id) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            if not await _is_admin(interaction.user.id, tournament_id):
                return await interaction.followup.send(embed=_permission_denied_embed(), ephemeral=True)

            # Validate inputs
            if not (0 <= attack1_stars <= 3 and 0 <= attack2_stars <= 3):
                return await interaction.followup.send(embed=_error_embed("Stars must be between 0 and 3."), ephemeral=True)
            if not (0 <= attack1_percent <= 100 and 0 <= attack2_percent <= 100):
                return await interaction.followup.send(embed=_error_embed("Percent must be between 0 and 100."), ephemeral=True)
            if attack2_stars < attack1_stars:
                return await interaction.followup.send(embed=_error_embed("Attack 2 stars must be >= Attack 1 stars."), ephemeral=True)

            district_num = resolve_district(district)
            if district_num is None:
                return await interaction.followup.send(embed=_error_embed(f"District '{district}' not found."), ephemeral=True)

            if attacker2 is None:
                attacker2 = attacker1

            pool = get_pool()
            async with pool.acquire() as conn:
                # Match must belong to this tournament and be active
                match = await get_match_or_raise(conn, parse_match_id(match_id), tournament_id)
                if match['status'] != 'active':
                    return await interaction.followup.send(
                        embed=_error_embed(f"Match is `{match['status']}` — must be active to log attacks."), ephemeral=True
                    )

                # District must be enabled in this tournament and not banned
                valid, err = await validate_district_in_match(conn, district_num, match['id'], tournament_id)
                if not valid:
                    return await interaction.followup.send(embed=_error_embed(err), ephemeral=True)

                # Team must be in this match and this tournament
                team_record = await conn.fetchrow(
                    "SELECT id, name FROM teams WHERE name = $1 AND tournament_id = $2",
                    team, tournament_id,
                )
                if not team_record:
                    return await interaction.followup.send(embed=_error_embed(f"Team '{team}' not found in this tournament."), ephemeral=True)
                if team_record['id'] not in (match['team1_id'], match['team2_id']):
                    return await interaction.followup.send(embed=_error_embed(f"Team '{team}' is not part of this match."), ephemeral=True)

                # No duplicate logging
                existing = await conn.fetchval(
                    "SELECT COUNT(*) FROM attacks WHERE match_id = $1 AND team_id = $2 AND district = $3",
                    match['id'], team_record['id'], district_num,
                )
                if existing > 0:
                    return await interaction.followup.send(
                        embed=_error_embed(
                            f"Attacks for **{DISTRICT_NAMES[district_num]}** are already logged for **{team}**. "
                            f"Use `/edit-attack` to modify them."
                        ), ephemeral=True
                    )

                # Attack 1: starts from 0/0
                await conn.execute(
                    """INSERT INTO attacks
                           (match_id, team_id, district, attack_num, attacker_id,
                            stars_before, percent_before, stars_after, percent_after)
                       VALUES ($1, $2, $3, 1, $4, 0, 0, $5, $6)""",
                    match['id'], team_record['id'], district_num, attacker1.id, attack1_stars, attack1_percent,
                )
                # Attack 2: before MUST equal Attack 1's after values
                await conn.execute(
                    """INSERT INTO attacks
                           (match_id, team_id, district, attack_num, attacker_id,
                            stars_before, percent_before, stars_after, percent_after)
                       VALUES ($1, $2, $3, 2, $4, $5, $6, $7, $8)""",
                    match['id'], team_record['id'], district_num, attacker2.id,
                    attack1_stars, attack1_percent, attack2_stars, attack2_percent,
                )

                # Final district score = Attack 2's values
                await conn.execute(
                    """INSERT INTO district_scores
                           (match_id, team_id, district, current_stars, current_percent, attack1_done, attack2_done)
                       VALUES ($1, $2, $3, $4, $5, TRUE, TRUE)
                       ON CONFLICT (match_id, team_id, district)
                       DO UPDATE SET current_stars = $4, current_percent = $5,
                                     attack1_done = TRUE, attack2_done = TRUE""",
                    match['id'], team_record['id'], district_num, attack2_stars, attack2_percent,
                )

            await update_player_district_stats(match['id'], team_record['id'], district_num)
            await refresh_scoreboard(self.bot, match)

            a1_link = await fetch_player_link(self.bot, attacker1.id, interaction.guild)
            a2_link = await fetch_player_link(self.bot, attacker2.id, interaction.guild)
            await interaction.followup.send(
                embed=discord.Embed(
                    title="✅ Attacks Logged",
                    description=(
                        f"Logged attacks for **{team}** at **{DISTRICT_NAMES[district_num]}**:\n"
                        f"Attack 1: {a1_link} — {attack1_stars}⭐ {attack1_percent}%\n"
                        f"Attack 2: {a2_link} — {attack2_stars}⭐ {attack2_percent}%"
                    ),
                    color=discord.Color.green(),
                ),
                ephemeral=True,
            )

            # Admin log
            log_embed = discord.Embed(
                title=f"⚔️ Attacks Logged: {to_sans_serif_bold(DISTRICT_NAMES[district_num])}",
                color=discord.Color.blue(),
            )
            log_embed.add_field(name="Match", value=f"#{match['id']}: {match['team1_name']} vs {match['team2_name']}", inline=False)
            log_embed.add_field(name="Team", value=team, inline=True)
            log_embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
            log_embed.add_field(
                name="Attacks",
                value=f"Attack 1: {a1_link} — {attack1_stars}⭐ {attack1_percent}%\n"
                      f"Attack 2: {a2_link} — {attack2_stars}⭐ {attack2_percent}%",
                inline=False,
            )
            logged_by = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
            log_embed.add_field(name="Logged By", value=logged_by, inline=False)
            await log_to_admin_channel(self.bot, interaction.guild, tournament_id, log_embed)

        except ValueError as e:
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)
        except Exception as e:
            log.error(f"❌ log-attack error: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)

    # ═════════════════════════════════════════════════════════════════════════
    # /edit-attack
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="edit-attack", description="Edit attack stars and percent (Tournament Admin only)")
    @app_commands.describe(
        match_id="The match ID (active or completed)",
        district="The district",
        team="The attacking team",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    @app_commands.autocomplete(
        match_id=active_or_completed_match_autocomplete,
        district=district_autocomplete,
        team=team_in_match_autocomplete,
        tournament=tournament_name_autocomplete,
    )
    async def edit_attack(
        self,
        interaction: discord.Interaction,
        match_id: str,
        district: str,
        team: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True,
    ):
        try:
            tournament_data = await (get_tournament_or_raise(tournament, interaction.guild.id) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            if not await _is_admin(interaction.user.id, tournament_id):
                return await interaction.response.send_message(embed=_permission_denied_embed(), ephemeral=True)

            district_num = resolve_district(district)
            if district_num is None:
                return await interaction.response.send_message(
                    embed=_error_embed(f"District '{district}' not found."), ephemeral=True
                )

            pool = get_pool()
            async with pool.acquire() as conn:
                match = await get_match_or_raise(conn, parse_match_id(match_id), tournament_id)

                team_record = await conn.fetchrow(
                    "SELECT id, name FROM teams WHERE name = $1 AND tournament_id = $2",
                    team, tournament_id,
                )
                if not team_record:
                    return await interaction.response.send_message(
                        embed=_error_embed(f"Team '{team}' not found in this tournament."), ephemeral=True
                    )
                if team_record['id'] not in (match['team1_id'], match['team2_id']):
                    return await interaction.response.send_message(
                        embed=_error_embed(f"Team '{team}' is not part of this match."), ephemeral=True
                    )

                attacks = await conn.fetch(
                    """SELECT attack_num, stars_after, percent_after
                       FROM attacks
                       WHERE match_id = $1 AND team_id = $2 AND district = $3
                       ORDER BY attack_num""",
                    match['id'], team_record['id'], district_num,
                )
                if not attacks:
                    return await interaction.response.send_message(
                        embed=_error_embed(f"No attacks logged yet for **{DISTRICT_NAMES[district_num]}** in this match. "
                                           f"Use `/log-attack` first."), ephemeral=True
                    )

                prefill = {
                    "attack1_stars": attacks[0]["stars_after"] if len(attacks) > 0 else 0,
                    "attack1_percent": attacks[0]["percent_after"] if len(attacks) > 0 else 0,
                    "attack2_stars": attacks[1]["stars_after"] if len(attacks) > 1 else 0,
                    "attack2_percent": attacks[1]["percent_after"] if len(attacks) > 1 else 0,
                }

            modal = EditAttackModal(self.bot, match, district_num, team_record['id'], team_record['name'], prefill)
            await interaction.response.send_modal(modal)

        except ValueError as e:
            await interaction.response.send_message(embed=_error_embed(str(e)), ephemeral=True)
        except Exception as e:
            log.error(f"❌ edit-attack error: {e}", exc_info=True)
            await interaction.response.send_message(embed=_error_embed(str(e)), ephemeral=True)

    # ═════════════════════════════════════════════════════════════════════════
    # /edit-attacker
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="edit-attacker", description="Change the attacker for an attack (Tournament Admin only)")
    @app_commands.describe(
        match_id="The match ID (active or completed)",
        district="The district",
        team="The attacking team",
        attack_number="Attack number (1 or 2)",
        new_attacker="The new attacker",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    @app_commands.autocomplete(
        match_id=active_or_completed_match_autocomplete,
        district=district_autocomplete,
        team=team_in_match_autocomplete,
        tournament=tournament_name_autocomplete,
    )
    async def edit_attacker(
        self,
        interaction: discord.Interaction,
        match_id: str,
        district: str,
        team: str,
        attack_number: int,
        new_attacker: discord.Member,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await (get_tournament_or_raise(tournament, interaction.guild.id) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            if not await _is_admin(interaction.user.id, tournament_id):
                return await interaction.followup.send(embed=_permission_denied_embed(), ephemeral=True)

            if attack_number not in (1, 2):
                return await interaction.followup.send(embed=_error_embed("Attack number must be 1 or 2."), ephemeral=True)

            district_num = resolve_district(district)
            if district_num is None:
                return await interaction.followup.send(embed=_error_embed(f"District '{district}' not found."), ephemeral=True)

            pool = get_pool()
            async with pool.acquire() as conn:
                match = await get_match_or_raise(conn, parse_match_id(match_id), tournament_id)

                team_record = await conn.fetchrow(
                    "SELECT id, name FROM teams WHERE name = $1 AND tournament_id = $2",
                    team, tournament_id,
                )
                if not team_record:
                    return await interaction.followup.send(embed=_error_embed(f"Team '{team}' not found in this tournament."), ephemeral=True)
                if team_record['id'] not in (match['team1_id'], match['team2_id']):
                    return await interaction.followup.send(embed=_error_embed(f"Team '{team}' is not part of this match."), ephemeral=True)

                attack = await conn.fetchrow(
                    """SELECT id, stars_after, percent_after FROM attacks
                       WHERE match_id = $1 AND team_id = $2 AND district = $3 AND attack_num = $4""",
                    match['id'], team_record['id'], district_num, attack_number,
                )
                if not attack:
                    return await interaction.followup.send(
                        embed=_error_embed(f"Attack #{attack_number} not found for **{DISTRICT_NAMES[district_num]}**. "
                                           f"Was it logged?"), ephemeral=True
                    )

                await conn.execute(
                    "UPDATE attacks SET attacker_id = $1 WHERE id = $2",
                    new_attacker.id, attack['id'],
                )

            # Recalculate player stats (same/different player rule)
            await update_player_district_stats(match['id'], team_record['id'], district_num)

            new_link = await fetch_player_link(self.bot, new_attacker.id, interaction.guild)
            await interaction.followup.send(
                embed=discord.Embed(
                    title="✅ Attacker Updated",
                    description=(
                        f"Attack #{attack_number} at **{DISTRICT_NAMES[district_num]}** for **{team}** "
                        f"is now assigned to {new_link} "
                        f"({attack['stars_after']}⭐ {attack['percent_after']}%)."
                    ),
                    color=discord.Color.green(),
                ),
                ephemeral=True,
            )

            # Admin log
            log_embed = discord.Embed(
                title="👤 Attacker Changed",
                color=discord.Color.gold(),
            )
            log_embed.add_field(name="Match", value=f"#{match['id']}: {match['team1_name']} vs {match['team2_name']}", inline=False)
            log_embed.add_field(name="Team", value=team, inline=True)
            log_embed.add_field(name="District", value=DISTRICT_NAMES[district_num], inline=True)
            log_embed.add_field(
                name="New Attacker",
                value=f"{new_link} — {attack['stars_after']}⭐ {attack['percent_after']}%",
                inline=False,
            )
            changed_by = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
            log_embed.add_field(name="Changed By", value=changed_by, inline=False)
            await log_to_admin_channel(self.bot, interaction.guild, tournament_id, log_embed)

        except ValueError as e:
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)
        except Exception as e:
            log.error(f"❌ edit-attacker error: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)


async def setup(bot: commands.Bot):
    await bot.add_cog(AttacksCog(bot))
