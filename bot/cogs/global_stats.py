"""
Cross-Tournament Stats Cog

Read-only statistics aggregated across ALL tournaments.
Public commands — viewing never modifies data.

  /player-stats-global  player:@user  [tournament:]  — overall + per-tournament
  /team-stats-global    team:...      [tournament:]  — overall + per-tournament

Both support a dropdown to switch between tournaments (and back to "All").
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
)
from bot.utils.constants import DISTRICT_NAMES
from bot.utils.discord_helpers import fetch_player_link
from bot.utils.text_formatting import to_sans_serif_bold

log = logging.getLogger(__name__)

RANK_EMOJIS = ["🥇", "🥈", "🥉"]


def _rank(position: int) -> str:
    return RANK_EMOJIS[position - 1] if position <= 3 else f"#{position}"


def _error_embed(msg: str) -> discord.Embed:
    return discord.Embed(title="❌ Error", description=msg, color=discord.Color.red())


# ═════════════════════════════════════════════════════════════════════════════
# Data queries
# ═════════════════════════════════════════════════════════════════════════════

async def fetch_player_tournament_rows(player_id: int) -> list[dict]:
    """Per-tournament attack aggregates for a player (completed matches only)."""
    pool = get_pool()
    async with pool.acquire() as conn:
        return await conn.fetch(
            """SELECT t.id, t.name, t.initials, t.status,
                      COUNT(DISTINCT m.id) AS matches,
                      COUNT(a.id) AS attacks,
                      ROUND(AVG(a.stars_after)::numeric, 2) AS avg_stars,
                      ROUND(AVG(a.percent_after)::numeric, 2) AS avg_percent,
                      SUM(CASE WHEN a.stars_after = 3 THEN 1 ELSE 0 END) AS three_stars
               FROM attacks a
               JOIN matches m ON a.match_id = m.id
               JOIN tournaments t ON m.tournament_id = t.id
               WHERE a.attacker_id = $1
                   AND m.status = 'completed'
                   AND t.is_deleted = FALSE
               GROUP BY t.id, t.name, t.initials, t.status
               ORDER BY t.created_at ASC""",
            player_id,
        )


async def fetch_player_district_rows(player_id: int, tournament_id: int) -> list[dict]:
    """Per-district player stats within one tournament (same-player completed rule)."""
    pool = get_pool()
    async with pool.acquire() as conn:
        return await conn.fetch(
            """SELECT pds.district,
                      ROUND(AVG(pds.final_stars)::numeric, 2) AS avg_stars,
                      ROUND(AVG(pds.final_percent)::numeric, 2) AS avg_percent,
                      COUNT(*) AS attempts
               FROM player_district_stats pds
               JOIN matches m ON pds.match_id = m.id
               WHERE pds.player_id = $1
                   AND m.tournament_id = $2
                   AND m.status = 'completed'
                   AND pds.completed = TRUE
                   AND NOT (pds.final_stars = 0 AND pds.final_percent = 0)
               GROUP BY pds.district
               ORDER BY pds.district ASC""",
            player_id, tournament_id,
        )


async def fetch_team_tournament_rows(team_name: str) -> tuple[Optional[dict], list[dict]]:
    """Find teams with this name across tournaments + their aggregates."""
    pool = get_pool()
    async with pool.acquire() as conn:
        teams = await conn.fetch(
            """SELECT te.id, te.name, te.tournament_id,
                      t.name AS tournament_name, t.initials, t.status
               FROM teams te
               JOIN tournaments t ON te.tournament_id = t.id
               WHERE LOWER(te.name) = LOWER($1)
                   AND t.is_deleted = FALSE
               ORDER BY t.created_at ASC""",
            team_name,
        )
        if not teams:
            return None, []

        rows = []
        for te in teams:
            agg = await conn.fetchrow(
                """SELECT COUNT(DISTINCT m.id) AS matches,
                          ROUND(AVG(ds.current_stars)::numeric, 2) AS avg_stars,
                          ROUND(AVG(ds.current_percent)::numeric, 2) AS avg_percent,
                          SUM(CASE WHEN ds.current_stars = 3 THEN 1 ELSE 0 END) AS three_stars
                   FROM district_scores ds
                   JOIN matches m ON ds.match_id = m.id
                   WHERE ds.team_id = $1
                       AND m.tournament_id = $2
                       AND m.status = 'completed'
                       AND ds.attack2_done = TRUE
                       AND NOT (ds.current_stars = 0 AND ds.current_percent = 0)""",
                te['id'], te['tournament_id'],
            )
            rows.append({
                "team_id": te['id'],
                "team_name": te['name'],
                "tournament_id": te['tournament_id'],
                "tournament_name": te['tournament_name'],
                "initials": te['initials'],
                "status": te['status'],
                "matches": agg['matches'],
                "avg_stars": agg['avg_stars'],
                "avg_percent": agg['avg_percent'],
                "three_stars": agg['three_stars'],
            })
        return teams[0], rows


async def fetch_team_district_rows(team_id: int, tournament_id: int) -> list[dict]:
    """Per-district team stats within one tournament."""
    pool = get_pool()
    async with pool.acquire() as conn:
        return await conn.fetch(
            """SELECT ds.district,
                      ROUND(AVG(ds.current_stars)::numeric, 2) AS avg_stars,
                      ROUND(AVG(ds.current_percent)::numeric, 2) AS avg_percent,
                      COUNT(*) AS attempts
               FROM district_scores ds
               JOIN matches m ON ds.match_id = m.id
               WHERE ds.team_id = $1
                   AND m.tournament_id = $2
                   AND m.status = 'completed'
                   AND ds.attack2_done = TRUE
                   AND NOT (ds.current_stars = 0 AND ds.current_percent = 0)
               GROUP BY ds.district
               ORDER BY ds.district ASC""",
            team_id, tournament_id,
        )


# ═════════════════════════════════════════════════════════════════════════════
# Dropdown views
# ═════════════════════════════════════════════════════════════════════════════

class TournamentSelectView(discord.ui.View):
    """
    Dropdown that switches the embed between "All tournaments" (overall)
    and a single tournament's per-district detail.
    """

    def __init__(self, builder, options_data: list[dict], timeout: int = 180):
        super().__init__(timeout=timeout)
        self.builder = builder  # callable(tournament_id: int | None) -> Embed
        self.options_data = options_data

        select = discord.ui.Select(
            placeholder="Switch tournament…",
            min_values=1, max_values=1,
            options=self._build_options(),
        )
        select.callback = self._on_select
        self.select = select
        self.add_item(select)

    def _build_options(self) -> list[discord.SelectMenu]:
        opts = [discord.SelectOption(
            label="All Tournaments (overall)",
            value="all",
            emoji="🌍",
        )]
        for o in self.options_data[:24]:
            opts.append(discord.SelectOption(
                label=f"{o['initials']} — {o['name']}"[:100],
                value=str(o['id']),
                description=f"Status: {o['status']}",
            ))
        return opts

    async def _on_select(self, interaction: discord.Interaction):
        value = self.select.values[0]
        tournament_id = None if value == "all" else int(value)
        try:
            embed = await self.builder(tournament_id)
            await interaction.response.edit_message(embed=embed, view=self)
        except Exception as e:
            log.error(f"Tournament select error: {e}", exc_info=True)
            await interaction.response.edit_message(
                embed=_error_embed("Could not load stats for that tournament."), view=self
            )


# ═════════════════════════════════════════════════════════════════════════════
# Cog
# ═════════════════════════════════════════════════════════════════════════════

class GlobalStatsCog(commands.Cog):
    """Cross-tournament read-only statistics."""

    def __init__(self, bot: commands.Bot):
        self.bot = bot

    # ═════════════════════════════════════════════════════════════════════════
    # /player-stats-global
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="player-stats-global", description="Player stats across ALL tournaments (with tournament switcher)")
    @app_commands.describe(
        player="The player to look up",
        tournament="(Optional) Show only this tournament",
        empirical="Hide response? (default: True=hidden / False=public)",
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    async def player_stats_global(
        self,
        interaction: discord.Interaction,
        player: discord.Member,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            rows = await fetch_player_tournament_rows(player.id)

            if not rows:
                return await interaction.followup.send(
                    embed=_error_embed(f"{player.mention} has no completed attack data in any tournament."))

            # Optional single-tournament filter (jump straight to that tournament)
            focus_tournament_id = None
            if tournament:
                t_data = await get_tournament_or_raise(tournament)
                focus_tournament_id = t_data['id']

            async def build_embed(tournament_id: Optional[int]) -> discord.Embed:
                plink = await fetch_player_link(self.bot, player.id, interaction.guild)

                if tournament_id is None:
                    # Overall across all tournaments
                    total_matches = sum(r['matches'] for r in rows)
                    total_attacks = sum(r['attacks'] for r in rows)
                    total_three = sum(r['three_stars'] or 0 for r in rows)
                    all_stars = [r['avg_stars'] for r in rows if r['avg_stars'] is not None]
                    all_pcts = [r['avg_percent'] for r in rows if r['avg_percent'] is not None]
                    overall_stars = round(sum(all_stars) / len(all_stars), 2) if all_stars else 0
                    overall_pcts = round(sum(all_pcts) / len(all_pcts), 2) if all_pcts else 0

                    embed = discord.Embed(
                        title=f"🌍 Global Stats: {player.display_name}",
                        description=(
                            f"**Player:** {plink}\n"
                            f"**Tournaments:** {len(rows)}  •  **Matches:** {total_matches}  •  "
                            f"**Attacks:** {total_attacks}\n"
                            f"**Overall Avg:** {overall_stars}⭐ {overall_pcts}%  •  "
                            f"**3⭐ Attacks:** {total_three}"
                        ),
                        color=discord.Color.gold(),
                    )
                    # Per-tournament summary lines
                    t_lines = []
                    for r in rows:
                        t_lines.append(
                            f"**{r['initials']}** — {r['name']}\n"
                            f"{r['matches']} matches • {r['attacks']} attacks • "
                            f"{r['avg_stars'] or 0}⭐ {r['avg_percent'] or 0}% • 3⭐: {r['three_stars'] or 0}"
                        )
                    # Split across fields if long
                    half = (len(t_lines) + 1) // 2
                    if len(t_lines) > 6:
                        embed.add_field(name="Tournaments (1)", value="\n".join(t_lines[:half])[:1020], inline=False)
                        embed.add_field(name="Tournaments (2)", value="\n".join(t_lines[half:])[:1020], inline=False)
                    else:
                        embed.add_field(name="Per-Tournament", value="\n".join(t_lines)[:1020], inline=False)
                    embed.set_footer(text="Use the dropdown to view a single tournament's district breakdown")
                    return embed
                else:
                    # Single tournament: per-district breakdown
                    t_row = next((r for r in rows if r['id'] == tournament_id), None)
                    if not t_row:
                        return _error_embed("No data for this player in that tournament.")

                    embed = discord.Embed(
                        title=f"🌍 {player.display_name} — {t_row['initials']}",
                        description=(
                            f"**Player:** {plink}\n"
                            f"**Tournament:** {t_row['name']} ({t_row['status']})\n"
                            f"**Matches:** {t_row['matches']}  •  **Attacks:** {t_row['attacks']}\n"
                            f"**Avg:** {t_row['avg_stars'] or 0}⭐ {t_row['avg_percent'] or 0}%  •  "
                            f"**3⭐:** {t_row['three_stars'] or 0}"
                        ),
                        color=discord.Color.blurple(),
                    )

                    d_rows = await fetch_player_district_rows(player.id, tournament_id)
                    if d_rows:
                        d_lines = [
                            f"{DISTRICT_NAMES.get(d['district'], d['district'])} — "
                            f"{d['avg_stars']}⭐ {d['avg_percent']}% ({d['attempts']}x)"
                            for d in d_rows
                        ]
                        embed.add_field(name="Per-District", value="\n".join(d_lines)[:1020], inline=False)
                    else:
                        embed.add_field(
                            name="Per-District",
                            value="No completed same-player district data (attacks by different players).",
                            inline=False,
                        )
                    embed.set_footer(text="Use the dropdown to switch tournaments or view overall")
                    return embed

            # If a specific tournament was requested, open on it
            start_id = focus_tournament_id
            embed = await build_embed(start_id)

            options_data = [
                {"id": r['id'], "name": r['name'], "initials": r['initials'], "status": r['status']}
                for r in rows
            ]
            view = TournamentSelectView(build_embed, options_data)
            # Pre-select the focused tournament in the dropdown
            if start_id is not None:
                for opt in view.select.options:
                    if opt.value == str(start_id):
                        opt.default = True
                view.select.placeholder = next(
                    (f"{r['initials']} — {r['name']}"[:100] for r in rows if r['id'] == start_id),
                    "Switch tournament…",
                )

            await interaction.followup.send(embed=embed, view=view)

        except Exception as e:
            log.error(f"❌ player-stats-global: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))

    # ═════════════════════════════════════════════════════════════════════════
    # /team-stats-global
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="team-stats-global", description="Team stats across ALL tournaments (with tournament switcher)")
    @app_commands.describe(
        team="Team name (searched across all tournaments)",
        empirical="Hide response? (default: False=public)",
    )
    async def team_stats_global(
        self,
        interaction: discord.Interaction,
        team: str,
        empirical: Optional[bool] = False,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            _, rows = await fetch_team_tournament_rows(team)

            if not rows:
                return await interaction.followup.send(
                    embed=_error_embed(f"No team named **{team}** found in any tournament."))

            team_name = rows[0]['team_name']

            async def build_embed(tournament_id: Optional[int]) -> discord.Embed:
                if tournament_id is None:
                    total_matches = sum(r['matches'] for r in rows)
                    total_three = sum(r['three_stars'] or 0 for r in rows)
                    avg_stars_list = [r['avg_stars'] for r in rows if r['avg_stars'] is not None]
                    avg_pct_list = [r['avg_percent'] for r in rows if r['avg_percent'] is not None]
                    overall_stars = round(sum(avg_stars_list) / len(avg_stars_list), 2) if avg_stars_list else 0
                    overall_pcts = round(sum(avg_pct_list) / len(avg_pct_list), 2) if avg_pct_list else 0

                    embed = discord.Embed(
                        title=f"🌍 Global Stats: {to_sans_serif_bold(team_name)}",
                        description=(
                            f"**Tournaments:** {len(rows)}  •  **Matches:** {total_matches}\n"
                            f"**Overall Avg:** {overall_stars}⭐ {overall_pcts}%  •  "
                            f"**3⭐:** {total_three}"
                        ),
                        color=discord.Color.gold(),
                    )
                    t_lines = [
                        f"**{r['initials']}** — {r['tournament_name']}\n"
                        f"{r['matches']} matches • {r['avg_stars'] or 0}⭐ {r['avg_percent'] or 0}% • "
                        f"3⭐: {r['three_stars'] or 0} ({r['status']})"
                        for r in rows
                    ]
                    half = (len(t_lines) + 1) // 2
                    if len(t_lines) > 6:
                        embed.add_field(name="Tournaments (1)", value="\n".join(t_lines[:half])[:1020], inline=False)
                        embed.add_field(name="Tournaments (2)", value="\n".join(t_lines[half:])[:1020], inline=False)
                    else:
                        embed.add_field(name="Per-Tournament", value="\n".join(t_lines)[:1020], inline=False)
                    embed.set_footer(text="Use the dropdown to view a single tournament's district breakdown")
                    return embed
                else:
                    row = next((r for r in rows if r['tournament_id'] == tournament_id), None)
                    if not row:
                        return _error_embed("No data for this team in that tournament.")

                    embed = discord.Embed(
                        title=f"🌍 {to_sans_serif_bold(team_name)} — {row['initials']}",
                        description=(
                            f"**Tournament:** {row['tournament_name']} ({row['status']})\n"
                            f"**Matches:** {row['matches']}\n"
                            f"**Avg:** {row['avg_stars'] or 0}⭐ {row['avg_percent'] or 0}%  •  "
                            f"**3⭐:** {row['three_stars'] or 0}"
                        ),
                        color=discord.Color.blurple(),
                    )

                    d_rows = await fetch_team_district_rows(row['team_id'], tournament_id)
                    if d_rows:
                        d_lines = [
                            f"{DISTRICT_NAMES.get(d['district'], d['district'])} — "
                            f"{d['avg_stars']}⭐ {d['avg_percent']}% ({d['attempts']}x)"
                            for d in d_rows
                        ]
                        embed.add_field(name="Per-District", value="\n".join(d_lines)[:1020], inline=False)
                    else:
                        embed.add_field(name="Per-District", value="No completed district data.", inline=False)
                    embed.set_footer(text="Use the dropdown to switch tournaments or view overall")
                    return embed

            embed = await build_embed(None)
            options_data = [
                {"id": r['tournament_id'], "name": r['tournament_name'],
                 "initials": r['initials'], "status": r['status']}
                for r in rows
            ]
            view = TournamentSelectView(build_embed, options_data)
            await interaction.followup.send(embed=embed, view=view)

        except Exception as e:
            log.error(f"❌ team-stats-global: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)))


async def setup(bot: commands.Bot):
    await bot.add_cog(GlobalStatsCog(bot))
