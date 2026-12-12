"""
Help Cog

Role-based help command with a dropdown page navigator.
One embed per page — user picks the page from a Select menu.

Pages shown depend on the caller's role:
  - Everyone        → 📖 Public
  - Participant     → + 🎮 Participant
  - Team Leader     → + 🏅 Team Leader
  - Tournament Admin→ + 🛡️ Tournament Admin
  - Super Admin     → + 👑 Super Admin

Admin status:    DB tables (super_admins, tournament_admins)
Participant:     Discord role (participant_role_id in tournament_settings)
Team leader:     DB roster (team_roster.role IN ('leader','co-leader'))
"""

import discord
from discord.ext import commands
from discord import app_commands
import logging
from typing import Optional

from bot.db import get_pool, is_super_admin

log = logging.getLogger(__name__)


# ─────────────────────────────────────────────────────────────────────────────
# Command catalogues
# ─────────────────────────────────────────────────────────────────────────────

SUPER_ADMIN_COMMANDS = [
    ("/tournament-create",        "Create a new tournament"),
    ("/tournament-configure",     "Configure tournament settings"),
    ("/tournament-set-districts", "Set enabled districts for a tournament"),
    ("/tournament-set-status",    "Change tournament status"),
    ("/tournament-add-admin",     "Assign a tournament admin"),
    ("/tournament-remove-admin",  "Remove a tournament admin"),
    ("/tournament-delete",        "Delete a tournament"),
    ("/tournament-set-team-msg",  "Customize team channel welcome message"),
    ("/tournament-set-match-msg", "Customize match channel announcement"),
]

TOURNAMENT_ADMIN_COMMANDS = [
    # Matches
    ("/match-create",             "Create a match between two teams"),
    ("/match-schedule",           "Schedule a match time"),
    ("/match-start",              "Start a match"),
    ("/match-end",                "End a match"),
    ("/match-delete",             "Delete a match"),
    ("/ban-district",             "Ban a district for a match (Team Leader/Co-Leader)"),
    # Attacks
    ("/log-attack",               "Log both attacks for a district"),
    ("/edit-attack",              "Edit attack stars / percent"),
    ("/edit-attacker",            "Reassign an attack to a different player"),
    # Bases
    ("/send-bases",               "Post a team's bases publicly"),
    ("/remind-bases",             "Remind teams with missing bases"),
    ("/reset-base-reminder",      "Reset the auto-reminder flag for a match"),
    ("/view-bases",               "View any team's submitted bases"),
    ("/base-status",              "Check base submission status across matches"),
    # Teams
    ("/team-create",              "Create a new team"),
    ("/team-approve",             "Approve a team registration"),
    ("/team-logo",                "Set or update a team logo"),
    ("/team-announce",            "Announce a team in the teams channel"),
    ("/team-delete",              "Delete a team"),
    ("/team-roster-add",          "Add a member to a team roster"),
    ("/team-roster-remove",       "Remove a member from a team roster"),
    # Qualifier
    ("/qualifier-submit",         "Submit qualifier scores for a team (choose type: offensive/defensive)"),
    # Channel Customization
    ("/tournament-set-team-msg",  "Customize team channel welcome message"),
    ("/tournament-set-match-msg", "Customize match channel announcement"),
]

TEAM_LEADER_COMMANDS = [
    ("/team-roster-add",          "Add a member to your team's roster"),
    ("/team-roster-remove",       "Remove a member from your team's roster"),
    ("/view-bases",               "View your team's submitted bases"),
    ("/submit-base",              "Submit a layout link with an optional screenshot"),
    ("/ban-district",             "Ban a district for a match"),
]

PARTICIPANT_COMMANDS = [
    # Bases & Matches
    ("/submit-base",              "Leaders can submit a layout link with an optional screenshot"),
    ("/match-list",               "List matches in your tournament"),
    ("/match-timezones",          "Render a timezone grid for a match"),
    # Team
    ("/team-info",                "Get your team's details"),
    ("/team-roster",              "View your team's roster"),
    # Qualifier
    ("/qualifier-lb",             "Qualifier leaderboard (choose type: offensive/defensive)"),
    ("/qualifier-team-info",      "Your team's per-district qualifier scores (choose type: offensive/defensive)"),
    ("/qualifier-district-lb",    "Qualifier rankings for one district"),
    # Timezones
    ("/timezone-set",             "Set your timezone offset"),
    ("/timezone-get",             "Check a player's stored timezone"),
]

PUBLIC_COMMANDS = [
    # Tournament info
    ("/tournament-list",          "List all tournaments"),
    ("/tournament-info",          "Get details about a tournament"),
    ("/tournament-current",       "Show the active tournament"),
    ("/tournament-admins",        "List admins of a tournament"),
    # Teams
    ("/team-list",                "List all teams in a tournament"),
    ("/team-info",                "Get team details"),
    ("/team-roster",              "View a team's roster"),
    # Stats (all public)
    ("/district-stat-team",       "Team rankings for a district"),
    ("/district-stat-log",        "Score history for a district"),
    ("/district-stat-player",     "Player rankings for a district"),
    ("/tournament-stat",          "Average scores for all districts"),
    ("/player-stat",              "Per-district average stats for a player"),
    ("/player-stat-log",          "Full attack history for a player"),
    ("/team-stat",                "Per-district average stats for a team"),
    ("/team-stat-log",            "Full attack history for a team"),
    ("/match-stat",               "Detailed breakdown for a completed match"),
    ("/player-stats-global",      "Player stats across all tournaments"),
    ("/team-stats-global",        "Team stats across all tournaments"),
]


# ─────────────────────────────────────────────────────────────────────────────
# Embed builders  (one per page)
# ─────────────────────────────────────────────────────────────────────────────

def _fmt(cmds: list[tuple[str, str]]) -> str:
    return "\n".join(f"`{n}` — {d}" for n, d in cmds)


def _build_public_embed() -> discord.Embed:
    e = discord.Embed(
        title="📖 Public Commands",
        description="Available to everyone.",
        color=discord.Color.blurple(),
    )
    e.add_field(name="🏆 Tournaments", inline=False,
                value=_fmt([c for c in PUBLIC_COMMANDS if c[0].startswith("/tournament")]))
    e.add_field(name="👥 Teams", inline=False,
                value=_fmt([c for c in PUBLIC_COMMANDS if c[0].startswith("/team")]))
    e.add_field(name="📊 Stats", inline=False,
                value=_fmt([c for c in PUBLIC_COMMANDS if "stat" in c[0] or "global" in c[0]]))
    return e


def _build_participant_embed(tournament_name: str) -> discord.Embed:
    e = discord.Embed(
        title="🎮 Participant Commands",
        description=f"You are a participant of **{tournament_name}**.",
        color=discord.Color.green(),
    )
    e.add_field(name="🏰 Bases & Matches", inline=False,
                value=_fmt([c for c in PARTICIPANT_COMMANDS if "base" in c[0] or "match" in c[0]]))
    e.add_field(name="👥 Team", inline=False,
                value=_fmt([c for c in PARTICIPANT_COMMANDS if c[0].startswith("/team")]))
    e.add_field(name="🎯 Qualifier", inline=False,
                value=_fmt([c for c in PARTICIPANT_COMMANDS if "qualifier" in c[0]]))
    e.add_field(name="🌍 Timezones", inline=False,
                value=_fmt([c for c in PARTICIPANT_COMMANDS if "timezone" in c[0]]))
    return e


def _build_leader_embed(team_name: str) -> discord.Embed:
    e = discord.Embed(
        title="🏅 Team Leader Commands",
        description=f"Extra commands for leaders of **{team_name}**.",
        color=discord.Color.teal(),
    )
    e.add_field(name="👥 Team Management", inline=False, value=_fmt(TEAM_LEADER_COMMANDS))
    return e


def _build_tournament_admin_embed(tournament_name: str) -> discord.Embed:
    e = discord.Embed(
        title="🛡️ Tournament Admin Commands",
        description=f"You are an admin of **{tournament_name}**.",
        color=discord.Color.gold(),
    )
    e.add_field(name="⚔️ Matches", inline=False,
                value=_fmt([c for c in TOURNAMENT_ADMIN_COMMANDS if "match" in c[0]]))
    e.add_field(name="💥 Attacks", inline=False,
                value=_fmt([c for c in TOURNAMENT_ADMIN_COMMANDS if "attack" in c[0]]))
    e.add_field(name="🏰 Bases", inline=False,
                value=_fmt([c for c in TOURNAMENT_ADMIN_COMMANDS if "base" in c[0]]))
    e.add_field(name="👥 Teams", inline=False,
                value=_fmt([c for c in TOURNAMENT_ADMIN_COMMANDS if c[0].startswith("/team")]))
    e.add_field(name="🎯 Qualifier", inline=False,
                value=_fmt([c for c in TOURNAMENT_ADMIN_COMMANDS if "qualifier" in c[0]]))
    return e


def _build_super_admin_embed() -> discord.Embed:
    e = discord.Embed(
        title="👑 Super Admin Commands",
        description="Tournament lifecycle management.",
        color=discord.Color.red(),
    )
    e.add_field(name="🏆 Tournaments", inline=False, value=_fmt(SUPER_ADMIN_COMMANDS))
    return e


# ─────────────────────────────────────────────────────────────────────────────
# Page registry — ordered list of (key, label, emoji, embed_builder)
# ─────────────────────────────────────────────────────────────────────────────

# Built at runtime with the caller's context; see HelpView below.
# This tuple type is what we pass around:
#   PageDef = (key: str, label: str, emoji: str, embed: discord.Embed)


# ─────────────────────────────────────────────────────────────────────────────
# UI components
# ─────────────────────────────────────────────────────────────────────────────

class HelpSelect(discord.ui.Select):
    def __init__(self, pages: list[tuple[str, str, str, discord.Embed]]):
        # pages: list of (key, label, emoji, embed)
        self.pages = {p[0]: p[3] for p in pages}
        options = [
            discord.SelectOption(label=label, value=key, emoji=emoji)
            for key, label, emoji, _ in pages
        ]
        super().__init__(
            placeholder="Choose a section…",
            min_values=1,
            max_values=1,
            options=options,
        )

    async def callback(self, interaction: discord.Interaction):
        embed = self.pages[self.values[0]]
        await interaction.response.edit_message(embed=embed, view=self.view)


class HelpView(discord.ui.View):
    def __init__(self, pages: list[tuple[str, str, str, discord.Embed]]):
        super().__init__(timeout=120)
        self.add_item(HelpSelect(pages))

    async def on_timeout(self):
        # Disable the select on timeout — but we don't have the message ref here,
        # so we just let it expire silently. Discord auto-disables after the
        # interaction token window anyway.
        pass


# ─────────────────────────────────────────────────────────────────────────────
# Cog
# ─────────────────────────────────────────────────────────────────────────────

class HelpCog(commands.Cog):
    """Role-based paginated help."""

    def __init__(self, bot: commands.Bot):
        self.bot = bot

    @app_commands.command(name="help", description="Show available commands based on your role")
    async def help_command(
        self,
        interaction: discord.Interaction,
        empirical: Optional[bool] = True,
    ):
        await interaction.response.defer(ephemeral=empirical)

        user_id  = interaction.user.id
        guild_id = interaction.guild.id if interaction.guild else None

        # ── Determine caller's roles ──────────────────────────────────────────
        is_super       = await is_super_admin(user_id)
        is_t_admin     = False
        is_participant = False
        is_leader      = False

        t_name           = "your tournament"
        participant_t    = "your tournament"
        leader_team      = "your team"

        if guild_id:
            pool = get_pool()

            # Tournament admin (DB)
            async with pool.acquire() as conn:
                row = await conn.fetchrow("""
                    SELECT t.name
                    FROM tournament_admins ta
                    JOIN tournaments t ON t.id = ta.tournament_id
                    WHERE ta.user_id = $1
                      AND t.server_id = $2
                      AND t.is_deleted = FALSE
                    LIMIT 1
                """, user_id, guild_id)
            if row:
                is_t_admin = True
                t_name = row["name"]

            # Participant (Discord role stored in tournament_settings)
            member = interaction.guild.get_member(user_id)
            if member:
                async with pool.acquire() as conn:
                    setting_rows = await conn.fetch("""
                        SELECT ts.participant_role_id, t.name
                        FROM tournament_settings ts
                        JOIN tournaments t ON t.id = ts.tournament_id
                        WHERE t.server_id = $1
                          AND t.is_deleted = FALSE
                          AND ts.participant_role_id IS NOT NULL
                    """, guild_id)
                member_role_ids = {r.id for r in member.roles}
                for s in setting_rows:
                    if s["participant_role_id"] in member_role_ids:
                        is_participant = True
                        participant_t = s["name"]
                        break

            # Team leader / co-leader (DB roster)
            if is_participant or is_t_admin or is_super:
                async with pool.acquire() as conn:
                    lr = await conn.fetchrow("""
                        SELECT te.name AS team_name
                        FROM team_members tm
                        JOIN teams te ON te.id = tm.team_id
                        JOIN tournaments t ON t.id = te.tournament_id
                        WHERE tm.user_id = $1
                          AND t.server_id = $2
                          AND t.is_deleted = FALSE
                          AND tm.role IN ('leader', 'sudo')
                        LIMIT 1
                    """, user_id, guild_id)
                if lr:
                    is_leader = True
                    leader_team = lr["team_name"]

        # ── Build ordered page list ───────────────────────────────────────────
        # (key, label, emoji, embed)
        pages: list[tuple[str, str, str, discord.Embed]] = []

        pages.append(("public", "Public", "📖", _build_public_embed()))

        if is_participant or is_t_admin or is_super:
            pages.append(("participant", "Participant", "🎮",
                          _build_participant_embed(participant_t if is_participant else t_name)))

        if is_leader or is_t_admin or is_super:
            pages.append(("leader", "Team Leader", "🏅",
                          _build_leader_embed(leader_team)))

        if is_t_admin or is_super:
            pages.append(("admin", "Tournament Admin", "🛡️",
                          _build_tournament_admin_embed(t_name)))

        if is_super:
            pages.append(("super", "Super Admin", "👑",
                          _build_super_admin_embed()))

        # Start on the highest-access page (last one)
        first_embed = pages[-1][3]

        # Only show the select if there is more than one page
        if len(pages) == 1:
            await interaction.followup.send(embed=first_embed, ephemeral=empirical)
        else:
            view = HelpView(pages)
            await interaction.followup.send(embed=first_embed, view=view, ephemeral=empirical)


# ─────────────────────────────────────────────────────────────────────────────
# Setup
# ─────────────────────────────────────────────────────────────────────────────

async def setup(bot: commands.Bot):
    await bot.add_cog(HelpCog(bot))
