"""
Statistics Cog

Public read-only statistics for districts, players, teams, and matches.
Multi-tournament: every query is scoped by tournament_id (optional
tournament parameter, defaults to the active tournament in the server).
"""

import discord
from discord.ext import commands
from discord import app_commands
import logging
from typing import Optional

from bot.db import get_pool
from bot.utils import (
    get_tournament_or_raise,
    get_active_tournament_or_raise,
    tournament_name_autocomplete,
    tournament_name_autocomplete_global,
)
from bot.utils.constants import DISTRICT_NAMES, resolve_district
from bot.utils.discord_helpers import fetch_player_link
from bot.utils.text_formatting import to_sans_serif_bold
from bot.cogs.attacks import (
    district_autocomplete,
    team_in_match_autocomplete as team_autocomplete,
    match_autocomplete_factory_global,
)

log = logging.getLogger(__name__)

completed_match_autocomplete = match_autocomplete_factory_global(('completed',))

RANK_EMOJIS = ["🥇", "🥈", "🥉"]


def _rank(position: int) -> str:
    return RANK_EMOJIS[position - 1] if position <= 3 else f"#{position}"


def _error_embed(msg: str) -> discord.Embed:
    return discord.Embed(title="❌ Error", description=msg, color=discord.Color.red())


class StatsPageView(discord.ui.View):
    """Pagination view for large result sets."""

    def __init__(self, embeds: list[discord.Embed], timeout: int = 180):
        super().__init__(timeout=timeout)
        self.embeds = embeds
        self.current_page = 0
        self.update_buttons()

    def update_buttons(self):
        self.previous_button.disabled = self.current_page == 0
        self.next_button.disabled = self.current_page == len(self.embeds) - 1
        self.page_counter.label = f"{self.current_page + 1} / {len(self.embeds)}"

    @discord.ui.button(label="Previous", style=discord.ButtonStyle.gray)
    async def previous_button(self, interaction: discord.Interaction, button: discord.ui.Button):
        self.current_page -= 1
        self.update_buttons()
        await interaction.response.edit_message(embed=self.embeds[self.current_page], view=self)

    @discord.ui.button(label="1 / 1", style=discord.ButtonStyle.secondary, disabled=True)
    async def page_counter(self, interaction: discord.Interaction, button: discord.ui.Button):
        pass

    @discord.ui.button(label="Next", style=discord.ButtonStyle.gray)
    async def next_button(self, interaction: discord.Interaction, button: discord.ui.Button):
        self.current_page += 1
        self.update_buttons()
        await interaction.response.edit_message(embed=self.embeds[self.current_page], view=self)


async def _send_paginated(interaction: discord.Interaction, title: str, lines: list[str], per_page: int = 10):
    """Send paginated embeds, or a single embed if it all fits."""
    pages = [lines[i:i + per_page] for i in range(0, len(lines), per_page)]
    embeds = [
        discord.Embed(
            title=title,
            description="\n\n".join(page),
            color=discord.Color.blurple(),
        )
        for page in pages
    ]
    if len(embeds) == 1:
        await interaction.followup.send(embed=embeds[0])
    else:
        view = StatsPageView(embeds=embeds)
        await interaction.followup.send(embed=embeds[0], view=view)


async def _resolve_tournament(interaction, tournament: Optional[str]) -> dict:
    """Resolve tournament parameter or the server's active tournament.
    
    If a tournament name/initials is given, search globally (any server).
    If no tournament given, fall back to this server's active/most-recent tournament.
    """
    if tournament:
        return await get_tournament_or_raise(tournament)  # no server_id — cross-server
    return await get_active_tournament_or_raise(interaction.guild.id)


class StatsCog(commands.Cog):
    """Public statistics commands."""

    def __init__(self, bot: commands.Bot):
        self.bot = bot

    # ── /district-stat-team ───────────────────────────────────────────────────

    @app_commands.command(name="district-stat-team", description="Team rankings for a district")
    @app_commands.autocomplete(district=district_autocomplete, team=team_autocomplete, tournament=tournament_name_autocomplete_global)
    @app_commands.describe(
        district="The district to query",
        team="(Optional) Show only this team's rank",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    async def district_stat_team(
        self,
        interaction: discord.Interaction,
        district: str,
        team: Optional[str] = None,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await _resolve_tournament(interaction, tournament)
            tournament_id = tournament_data['id']

            district_num = resolve_district(district)
            if district_num is None:
                return await interaction.followup.send(embed=_error_embed(f"District '{district}' not found."))

            pool = get_pool()
            async with pool.acquire() as conn:
                rows = await conn.fetch(
                    """SELECT t.name AS team_name,
                              AVG(ds.current_stars) AS avg_stars,
                              AVG(ds.current_percent) AS avg_percent,
                              COUNT(*) AS match_count
                       FROM district_scores ds
                       JOIN matches m ON ds.match_id = m.id
                       JOIN teams t ON ds.team_id = t.id
                       WHERE m.tournament_id = $1
                           AND m.status = 'completed'
                           AND ds.district = $2
                           AND ds.attack2_done = TRUE
                           AND NOT (ds.current_stars = 0 AND ds.current_percent = 0)
                       GROUP BY t.id, t.name
                       ORDER BY avg_stars DESC, avg_percent DESC""",
                    tournament_id, district_num,
                )

            if not rows:
                return await interaction.followup.send(
                    embed=_error_embed(f"No completed matches for **{DISTRICT_NAMES[district_num]}** in {tournament_data['name']}."))

            lines = [
                f"{_rank(i)} {r['team_name']} — {round(r['avg_stars'], 1)}⭐ {round(r['avg_percent'], 1)}% ({r['match_count']} matches)"
                for i, r in enumerate(rows, 1)
            ]

            if team:
                filtered = [l for l in lines if team.lower() in l.lower()]
                if not filtered:
                    return await interaction.followup.send(
                        embed=_error_embed(f"No data for **{team}** in **{DISTRICT_NAMES[district_num]}**."))
                lines = filtered

            await interaction.followup.send(
                embed=discord.Embed(
                    title=f"{DISTRICT_NAMES[district_num]} Leaderboard | Teams — {tournament_data['initials']}",
                    description="\n".join(lines),
                    color=discord.Color.blurple(),
                )
            )

        except Exception as e:
            log.error(f"❌ district-stat-team: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))

    # ── /district-stat-log ────────────────────────────────────────────────────

    @app_commands.command(name="district-stat-log", description="Score history for a district (newest first)")
    @app_commands.autocomplete(district=district_autocomplete, tournament=tournament_name_autocomplete_global)
    @app_commands.describe(
        district="The district to query",
        tournament="Tournament (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    async def district_stat_log(
        self,
        interaction: discord.Interaction,
        district: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await _resolve_tournament(interaction, tournament)
            district_num = resolve_district(district)
            if district_num is None:
                return await interaction.followup.send(embed=_error_embed(f"District '{district}' not found."))

            pool = get_pool()
            async with pool.acquire() as conn:
                rows = await conn.fetch(
                    """SELECT ds.current_stars, ds.current_percent,
                              t.name AS team_name, m.id AS match_id
                       FROM district_scores ds
                       JOIN matches m ON ds.match_id = m.id
                       JOIN teams t ON ds.team_id = t.id
                       WHERE m.tournament_id = $1
                           AND m.status = 'completed'
                           AND ds.district = $2
                           AND ds.attack2_done = TRUE
                           AND NOT (ds.current_stars = 0 AND ds.current_percent = 0)
                       ORDER BY m.id DESC""",
                    tournament_id if (tournament_id := tournament_data['id']) else None, district_num,
                )

            if not rows:
                return await interaction.followup.send(
                    embed=_error_embed(f"No completed matches for **{DISTRICT_NAMES[district_num]}**."))

            lines = [
                f"Match #{r['match_id']} — {r['team_name']} — {r['current_stars']}⭐ {r['current_percent']}%"
                for r in rows
            ]
            await _send_paginated(interaction, f"District Score Log: {DISTRICT_NAMES[district_num]} — {tournament_data['initials']}", lines)

        except Exception as e:
            log.error(f"❌ district-stat-log: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))

    # ── /district-stat-player ─────────────────────────────────────────────────

    @app_commands.command(name="district-stat-player", description="Player rankings for a district")
    @app_commands.autocomplete(district=district_autocomplete, tournament=tournament_name_autocomplete_global)
    @app_commands.describe(
        district="The district to query",
        player="(Optional) Show only this player's rank",
        tournament="Tournament (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    async def district_stat_player(
        self,
        interaction: discord.Interaction,
        district: str,
        player: Optional[discord.Member] = None,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await _resolve_tournament(interaction, tournament)
            tournament_id = tournament_data['id']
            district_num = resolve_district(district)
            if district_num is None:
                return await interaction.followup.send(embed=_error_embed(f"District '{district}' not found."))

            pool = get_pool()
            async with pool.acquire() as conn:
                rows = await conn.fetch(
                    """SELECT pds.player_id,
                              AVG(pds.final_stars) AS avg_stars,
                              AVG(pds.final_percent) AS avg_percent,
                              COUNT(*) AS match_count
                       FROM player_district_stats pds
                       JOIN matches m ON pds.match_id = m.id
                       WHERE m.tournament_id = $1
                           AND m.status = 'completed'
                           AND pds.district = $2
                           AND pds.completed = TRUE
                           AND NOT (pds.final_stars = 0 AND pds.final_percent = 0)
                       GROUP BY pds.player_id
                       ORDER BY avg_stars DESC, avg_percent DESC""",
                    tournament_id, district_num,
                )

            if not rows:
                return await interaction.followup.send(
                    embed=_error_embed(f"No completed attacks for **{DISTRICT_NAMES[district_num]}**."))

            lines = []
            for i, r in enumerate(rows, 1):
                plink = await fetch_player_link(self.bot, r['player_id'], interaction.guild)
                lines.append(
                    f"{_rank(i)} {plink} — {round(r['avg_stars'], 1)}⭐ {round(r['avg_percent'], 1)}% ({r['match_count']} matches)"
                )

            if player:
                filtered = [l for l in lines if str(player.id) in l]
                if not filtered:
                    return await interaction.followup.send(
                        embed=_error_embed(f"{player.mention} has no data in **{DISTRICT_NAMES[district_num]}**."))
                return await interaction.followup.send(
                    embed=discord.Embed(
                        title=f"{DISTRICT_NAMES[district_num]} Rank | {player.display_name}",
                        description=filtered[0],
                        color=discord.Color.blurple(),
                    )
                )

            await _send_paginated(interaction, f"{DISTRICT_NAMES[district_num]} Leaderboard | Players — {tournament_data['initials']}", lines)

        except Exception as e:
            log.error(f"❌ district-stat-player: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))

    # ── /tournament-stat ──────────────────────────────────────────────────────

    @app_commands.command(name="tournament-stat", description="Average scores for all districts")
    @app_commands.describe(
        tournament="Tournament (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    async def tournament_stat(
        self,
        interaction: discord.Interaction,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await _resolve_tournament(interaction, tournament)
            tournament_id = tournament_data['id']

            pool = get_pool()
            async with pool.acquire() as conn:
                rows = await conn.fetch(
                    """SELECT ds.district,
                              AVG(ds.current_stars) AS avg_stars,
                              AVG(ds.current_percent) AS avg_percent
                       FROM district_scores ds
                       JOIN matches m ON ds.match_id = m.id
                       WHERE m.tournament_id = $1
                           AND m.status = 'completed'
                           AND ds.attack2_done = TRUE
                           AND NOT (ds.current_stars = 0 AND ds.current_percent = 0)
                       GROUP BY ds.district
                       ORDER BY ds.district""",
                    tournament_id,
                )

            stats = {r['district']: (round(r['avg_stars'], 1), round(r['avg_percent'], 1)) for r in rows}
            lines = []
            for d in range(9):
                if d in stats:
                    s, p = stats[d]
                    lines.append(f"{DISTRICT_NAMES[d]} — {s}⭐ {p}%")
                else:
                    lines.append(f"{DISTRICT_NAMES[d]} — No data")

            await interaction.followup.send(
                embed=discord.Embed(
                    title=f"Tournament Statistics | {tournament_data['name']}",
                    description="\n".join(lines),
                    color=discord.Color.blurple(),
                )
            )

        except Exception as e:
            log.error(f"❌ tournament-stat: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))

    # ── /player-stat-log ──────────────────────────────────────────────────────

    @app_commands.command(name="player-stat-log", description="Complete attack history for a player")
    @app_commands.describe(
        player="The player",
        tournament="Tournament (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    async def player_stat_log(
        self,
        interaction: discord.Interaction,
        player: discord.Member,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await _resolve_tournament(interaction, tournament)
            tournament_id = tournament_data['id']

            pool = get_pool()
            async with pool.acquire() as conn:
                rows = await conn.fetch(
                    """SELECT a.district, a.stars_before, a.percent_before,
                              a.stars_after, a.percent_after,
                              t1.name AS team1_name, t2.name AS team2_name
                       FROM attacks a
                       JOIN matches m ON a.match_id = m.id
                       JOIN teams t1 ON m.team1_id = t1.id
                       JOIN teams t2 ON m.team2_id = t2.id
                       WHERE a.attacker_id = $1
                           AND m.tournament_id = $2
                           AND m.status = 'completed'
                       ORDER BY m.id DESC, a.district ASC, a.attack_num ASC""",
                    player.id, tournament_id,
                )

            if not rows:
                return await interaction.followup.send(
                    embed=_error_embed(f"No attack history for {player.mention} in {tournament_data['name']}."))

            lines = [
                f"{r['team1_name']} vs {r['team2_name']} | {DISTRICT_NAMES.get(r['district'], r['district'])}\n"
                f"{r['stars_before']}⭐ {r['percent_before']}% → {r['stars_after']}⭐ {r['percent_after']}%"
                for r in rows
            ]
            await _send_paginated(interaction, f"Attack Log: {player.display_name} — {tournament_data['initials']}", lines)

        except Exception as e:
            log.error(f"❌ player-stat-log: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))

    # ── /player-stat ──────────────────────────────────────────────────────────

    @app_commands.command(name="player-stat", description="Per-district average stats for a player")
    @app_commands.describe(
        player="The player",
        tournament="Tournament (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    async def player_stat(
        self,
        interaction: discord.Interaction,
        player: discord.Member,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await _resolve_tournament(interaction, tournament)
            tournament_id = tournament_data['id']

            pool = get_pool()
            async with pool.acquire() as conn:
                rows = await conn.fetch(
                    """SELECT pds.district,
                              AVG(pds.final_stars) AS avg_stars,
                              AVG(pds.final_percent) AS avg_percent
                       FROM player_district_stats pds
                       JOIN matches m ON pds.match_id = m.id
                       WHERE pds.player_id = $1
                           AND m.tournament_id = $2
                           AND m.status = 'completed'
                           AND pds.completed = TRUE
                           AND NOT (pds.final_stars = 0 AND pds.final_percent = 0)
                       GROUP BY pds.district
                       ORDER BY pds.district""",
                    player.id, tournament_id,
                )
                totals = await conn.fetchrow(
                    """SELECT COUNT(*) FILTER (WHERE pds.final_stars = 3) AS three_star_count,
                              COUNT(*) FILTER (WHERE pds.final_stars = 1) AS one_star_count
                       FROM player_district_stats pds
                       JOIN matches m ON pds.match_id = m.id
                       WHERE pds.player_id = $1
                           AND m.tournament_id = $2
                           AND m.status = 'completed'
                           AND pds.completed = TRUE""",
                    player.id, tournament_id,
                )

            if not rows:
                return await interaction.followup.send(
                    embed=_error_embed(f"No district statistics for {player.mention} in {tournament_data['name']}."))

            lines = [
                f"{DISTRICT_NAMES.get(r['district'], r['district'])} — {round(r['avg_stars'], 1)}⭐ {round(r['avg_percent'], 1)}%"
                for r in rows
            ]
            embed = discord.Embed(
                title=f"Player Stats: {player.display_name} — {tournament_data['initials']}",
                description="\n".join(lines),
                color=discord.Color.blurple(),
            )
            embed.set_footer(text=f"3⭐: {totals['three_star_count']}  •  1⭐: {totals['one_star_count']}")
            await interaction.followup.send(embed=embed)

        except Exception as e:
            log.error(f"❌ player-stat: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))

    # ── /team-stat-log ────────────────────────────────────────────────────────

    @app_commands.command(name="team-stat-log", description="Complete attack history for a team")
    @app_commands.autocomplete(team=team_autocomplete, tournament=tournament_name_autocomplete_global)
    @app_commands.describe(
        team="The team",
        tournament="Tournament (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    async def team_stat_log(
        self,
        interaction: discord.Interaction,
        team: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await _resolve_tournament(interaction, tournament)
            tournament_id = tournament_data['id']

            pool = get_pool()
            async with pool.acquire() as conn:
                team_row = await conn.fetchrow(
                    "SELECT id FROM teams WHERE name = $1 AND tournament_id = $2",
                    team, tournament_id,
                )
                if not team_row:
                    return await interaction.followup.send(
                        embed=_error_embed(f"Team '{team}' not found in {tournament_data['name']}."))

                rows = await conn.fetch(
                    """SELECT a.district, a.attacker_id,
                              a.stars_before, a.percent_before,
                              a.stars_after, a.percent_after,
                              t1.name AS team1_name, t2.name AS team2_name
                       FROM attacks a
                       JOIN matches m ON a.match_id = m.id
                       JOIN teams t1 ON m.team1_id = t1.id
                       JOIN teams t2 ON m.team2_id = t2.id
                       WHERE a.team_id = $1
                           AND m.tournament_id = $2
                           AND m.status = 'completed'
                       ORDER BY m.id DESC, a.district ASC, a.attack_num ASC""",
                    team_row['id'], tournament_id,
                )

            if not rows:
                return await interaction.followup.send(
                    embed=_error_embed(f"No attack history for team '{team}'."))

            lines = []
            for r in rows:
                plink = await fetch_player_link(self.bot, r['attacker_id'], interaction.guild)
                lines.append(
                    f"{r['team1_name']} vs {r['team2_name']} | {DISTRICT_NAMES.get(r['district'], r['district'])}\n"
                    f"{plink} {r['stars_before']}⭐ {r['percent_before']}% → {r['stars_after']}⭐ {r['percent_after']}%"
                )
            await _send_paginated(interaction, f"Team Attack Log: {to_sans_serif_bold(team)} — {tournament_data['initials']}", lines)

        except Exception as e:
            log.error(f"❌ team-stat-log: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))

    # ── /team-stat ────────────────────────────────────────────────────────────

    @app_commands.command(name="team-stat", description="Per-district average stats for a team")
    @app_commands.autocomplete(team=team_autocomplete, tournament=tournament_name_autocomplete_global)
    @app_commands.describe(
        team="The team",
        tournament="Tournament (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    async def team_stat(
        self,
        interaction: discord.Interaction,
        team: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await _resolve_tournament(interaction, tournament)
            tournament_id = tournament_data['id']

            pool = get_pool()
            async with pool.acquire() as conn:
                team_row = await conn.fetchrow(
                    "SELECT id FROM teams WHERE name = $1 AND tournament_id = $2",
                    team, tournament_id,
                )
                if not team_row:
                    return await interaction.followup.send(
                        embed=_error_embed(f"Team '{team}' not found in {tournament_data['name']}."))

                rows = await conn.fetch(
                    """SELECT ds.district,
                              AVG(ds.current_stars) AS avg_stars,
                              AVG(ds.current_percent) AS avg_percent
                       FROM district_scores ds
                       JOIN matches m ON ds.match_id = m.id
                       WHERE ds.team_id = $1
                           AND m.tournament_id = $2
                           AND m.status = 'completed'
                           AND ds.attack2_done = TRUE
                           AND NOT (ds.current_stars = 0 AND ds.current_percent = 0)
                       GROUP BY ds.district
                       ORDER BY ds.district""",
                    team_row['id'], tournament_id,
                )
                totals = await conn.fetchrow(
                    """SELECT COUNT(*) FILTER (WHERE ds.current_stars = 3) AS three_star_count,
                              COUNT(*) FILTER (WHERE ds.current_stars = 1) AS one_star_count
                       FROM district_scores ds
                       JOIN matches m ON ds.match_id = m.id
                       WHERE ds.team_id = $1
                           AND m.tournament_id = $2
                           AND m.status = 'completed'
                           AND ds.attack2_done = TRUE""",
                    team_row['id'], tournament_id,
                )

            if not rows:
                return await interaction.followup.send(
                    embed=_error_embed(f"No district statistics for team '{team}'."))

            lines = [
                f"{DISTRICT_NAMES.get(r['district'], r['district'])} — {round(r['avg_stars'], 1)}⭐ {round(r['avg_percent'], 1)}%"
                for r in rows
            ]
            embed = discord.Embed(
                title=f"Team Stats: {to_sans_serif_bold(team)} — {tournament_data['initials']}",
                description="\n".join(lines),
                color=discord.Color.blurple(),
            )
            embed.set_footer(text=f"3⭐: {totals['three_star_count']}  •  1⭐: {totals['one_star_count']}")
            await interaction.followup.send(embed=embed)

        except Exception as e:
            log.error(f"❌ team-stat: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))

    # ── /match-stat ───────────────────────────────────────────────────────────

    @app_commands.command(name="match-stat", description="Detailed district breakdown for a completed match")
    @app_commands.autocomplete(match_id=completed_match_autocomplete, tournament=tournament_name_autocomplete_global)
    @app_commands.describe(
        match_id="The completed match",
        tournament="Tournament (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    async def match_stat(
        self,
        interaction: discord.Interaction,
        match_id: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await _resolve_tournament(interaction, tournament)
            tournament_id = tournament_data['id']

            import re
            m = re.search(r'#?(\d+)', str(match_id))
            if not m:
                return await interaction.followup.send(embed=_error_embed("Could not read a match ID."))
            mid = int(m.group(1))

            pool = get_pool()
            async with pool.acquire() as conn:
                match_row = await conn.fetchrow(
                    """SELECT m.id, m.team1_id, m.team2_id,
                              t1.name AS team1_name, t2.name AS team2_name
                       FROM matches m
                       JOIN teams t1 ON m.team1_id = t1.id
                       JOIN teams t2 ON m.team2_id = t2.id
                       WHERE m.id = $1 AND m.tournament_id = $2 AND m.status = 'completed'""",
                    mid, tournament_id,
                )
                if not match_row:
                    return await interaction.followup.send(
                        embed=_error_embed(f"Match #{mid} does not exist or is not completed in {tournament_data['name']}."))

                score_rows = await conn.fetch(
                    """SELECT district, team_id, current_stars, current_percent
                       FROM district_scores
                       WHERE match_id = $1 AND team_id IN ($2, $3)
                       ORDER BY district ASC""",
                    mid, match_row['team1_id'], match_row['team2_id'],
                )

            t1, t2 = match_row['team1_name'], match_row['team2_name']
            scores = {}
            for r in score_rows:
                scores.setdefault(r['district'], {})[r['team_id']] = (r['current_stars'], r['current_percent'])

            # Winner by totals
            t1_stars = t1_pct = t2_stars = t2_pct = 0
            for d, m2 in scores.items():
                if match_row['team1_id'] in m2:
                    t1_stars += m2[match_row['team1_id']][0]
                    t1_pct += m2[match_row['team1_id']][1]
                if match_row['team2_id'] in m2:
                    t2_stars += m2[match_row['team2_id']][0]
                    t2_pct += m2[match_row['team2_id']][1]

            if t1_stars > t2_stars or (t1_stars == t2_stars and t1_pct > t2_pct):
                winner = t1
            elif t2_stars > t1_stars or (t2_stars == t1_stars and t2_pct > t1_pct):
                winner = t2
            else:
                winner = None

            lines = [f"{to_sans_serif_bold(t1)} vs {to_sans_serif_bold(t2)} — Match #{mid}"]
            if winner:
                lines.append(f"🏆 Winner: **{winner}**")
            else:
                lines.append("🤝 Tie")
            lines.append("")

            for d in range(9):
                m2 = scores.get(d, {})
                s1 = m2.get(match_row['team1_id'], (0, 0))
                s2 = m2.get(match_row['team2_id'], (0, 0))
                lines.append(f"{DISTRICT_NAMES[d]:<20} {s1[0]}⭐ {s1[1]:<4}% | {s2[0]}⭐ {s2[1]}%")

            lines.append("")
            lines.append(f"**Total**  {t1}: {t1_stars}⭐ {t1_pct}%  |  {t2}: {t2_stars}⭐ {t2_pct}%")

            await interaction.followup.send(
                embed=discord.Embed(
                    title=f"📊 Match #{mid} — {tournament_data['initials']}",
                    description="\n".join(lines),
                    color=discord.Color.gold(),
                )
            )

        except Exception as e:
            log.error(f"❌ match-stat: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))


async def setup(bot: commands.Bot):
    await bot.add_cog(StatsCog(bot))
