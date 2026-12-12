"""
Match Management Cog

Handles match creation, scheduling, starting, ending, and listing.
Tournament admin commands.
"""

import discord
from discord.ext import commands
from discord import app_commands
import logging
from typing import Optional
from datetime import datetime, timezone as dt_timezone
import pytz

from bot.db import get_pool, is_tournament_admin, is_super_admin
from bot.utils import (
    get_tournament_or_raise,
    get_active_tournament_or_raise,
    tournament_name_autocomplete,
    team_name_autocomplete,
)
from bot.utils.discord_helpers import fetch_player_link
from bot.utils.text_formatting import to_bold_serif, to_sans_serif_bold
from bot.utils.cache import cached_autocomplete
from discord.ext import tasks
from bot.cogs.attacks import district_autocomplete

log = logging.getLogger(__name__)


# ─────────────────────────────────────────────────────────────────────────────
# Autocomplete
# ─────────────────────────────────────────────────────────────────────────────

@cached_autocomplete('matches_all', ttl_seconds=30)
async def match_autocomplete(
    interaction: discord.Interaction,
    current: str,
) -> list[app_commands.Choice[str]]:
    """Autocomplete for match IDs — shows {id}: team1 vs team2. Cached for 30 seconds."""
    pool = get_pool()
    try:
        async with pool.acquire() as conn:
            tournament = await conn.fetchrow("""
                SELECT id FROM tournaments
                WHERE server_id = $1 AND is_deleted = FALSE
                    AND status IN ('registration','qualifier','active','paused')
                ORDER BY CASE status WHEN 'registration' THEN 1 WHEN 'qualifier' THEN 2 WHEN 'active' THEN 3 WHEN 'paused' THEN 4 END ASC LIMIT 1
            """, interaction.guild.id)

        if not tournament:
            return []

        async with pool.acquire() as conn:
            matches = await conn.fetch("""
                SELECT m.id, t1.name AS team1, t2.name AS team2, m.status
                FROM matches m
                JOIN teams t1 ON m.team1_id = t1.id
                JOIN teams t2 ON m.team2_id = t2.id
                WHERE m.tournament_id = $1
                ORDER BY m.id DESC
                LIMIT 25
            """, tournament['id'])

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

async def _is_admin(user_id: int, tournament_id: int) -> bool:
    return await is_tournament_admin(user_id, tournament_id) or await is_super_admin(user_id)


def parse_match_id(raw: str) -> int:
    """
    Extract a match ID from any string form:
    '3', '#3', '#3: TeamA vs TeamB (active)', 'Match #3'.
    Raises ValueError if no ID found.
    """
    import re
    m = re.search(r'#?(\d+)', str(raw))
    if not m:
        raise ValueError(f"Could not read a match ID from '{raw}'. Use the autocomplete or '#<id>'.")
    return int(m.group(1))


async def _get_match(conn, match_id: int, tournament_id: int):
    """Fetch match and validate it belongs to the tournament."""
    match = await conn.fetchrow(
        "SELECT * FROM matches WHERE id = $1 AND tournament_id = $2",
        match_id, tournament_id
    )
    if not match:
        raise ValueError(f"Match #{match_id} not found in this tournament.")
    return match


def _permission_denied_embed():
    return discord.Embed(
        title="❌ Permission Denied",
        description="Only tournament admins can run this command.",
        color=discord.Color.red()
    )


def _error_embed(msg: str):
    return discord.Embed(title="❌ Error", description=msg, color=discord.Color.red())


# ─────────────────────────────────────────────────────────────────────────────
# Cog
# ─────────────────────────────────────────────────────────────────────────────

class MatchCog(commands.Cog):
    """Match management commands for tournament admins."""

    def __init__(self, bot: commands.Bot):
        self.bot = bot
        self.ban_reveal_task.start()

    def cog_unload(self):
        self.ban_reveal_task.cancel()

    @tasks.loop(minutes=30)
    async def ban_reveal_task(self):
        """Auto-reveal bans after 24 hours if match was created >24h ago."""
        try:
            from bot.utils.constants import DISTRICT_NAMES
            pool = get_pool()
            async with pool.acquire() as conn:
                # Find matches that are pending/scheduled, created >24h ago, bans not yet revealed
                pending = await conn.fetch("""
                    SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
                    FROM matches m
                    JOIN teams t1 ON m.team1_id = t1.id
                    JOIN teams t2 ON m.team2_id = t2.id
                    WHERE m.status IN ('pending', 'scheduled')
                        AND m.bans_revealed_at IS NULL
                        AND m.created_at < NOW() - INTERVAL '24 hours'
                """)

            for match in pending:
                # Only process if at least one team banned
                if match['team1_ban'] is None and match['team2_ban'] is None:
                    continue

                # Collect banned districts
                banned = []
                if match['team1_ban'] is not None:
                    banned.append(match['team1_ban'])
                if match['team2_ban'] is not None:
                    banned.append(match['team2_ban'])

                # Update database
                async with pool.acquire() as conn:
                    await conn.execute("""
                        UPDATE matches SET banned_districts = $1, bans_revealed_at = NOW()
                        WHERE id = $2
                    """, banned, match['id'])

                # Post to match channel
                if match.get('match_channel_id'):
                    channel = self.bot.get_channel(match['match_channel_id'])
                    if channel:
                        t1_ban_str = DISTRICT_NAMES[match['team1_ban']] if match['team1_ban'] is not None else "❌ No ban"
                        t2_ban_str = DISTRICT_NAMES[match['team2_ban']] if match['team2_ban'] is not None else "❌ No ban"
                        
                        embed = discord.Embed(
                            title="🚫 District Bans Revealed (24h Auto-Reveal)",
                            description=(
                                f"**{match['team1_name']}** banned: **{t1_ban_str}**\n"
                                f"**{match['team2_name']}** banned: **{t2_ban_str}**\n\n"
                                f"These districts will **not** count for this match."
                            ),
                            color=discord.Color.red(),
                        )
                        try:
                            await channel.send(embed=embed)
                        except Exception as e:
                            log.warning(f"Could not auto-reveal bans for match #{match['id']}: {e}")
        except Exception as e:
            log.error(f"❌ ban_reveal_task error: {e}", exc_info=True)

    @ban_reveal_task.before_loop
    async def before_ban_reveal(self):
        await self.bot.wait_until_ready()

    # ═════════════════════════════════════════════════════════════════════════
    # /match-create
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="match-create", description="Create a match between two teams (Tournament Admin only)")
    @app_commands.describe(
        team1="First team",
        team2="Second team",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete, team1=team_name_autocomplete, team2=team_name_autocomplete)
    async def match_create(
        self,
        interaction: discord.Interaction,
        team1: str,
        team2: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await (get_tournament_or_raise(tournament, interaction.guild.id) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            if not await _is_admin(interaction.user.id, tournament_id):
                return await interaction.followup.send(embed=_permission_denied_embed(), ephemeral=True)

            if team1.lower() == team2.lower():
                return await interaction.followup.send(embed=_error_embed("A team cannot play against itself."), ephemeral=True)

            pool = get_pool()
            async with pool.acquire() as conn:
                t1 = await conn.fetchrow(
                    "SELECT id, name FROM teams WHERE name = $1 AND tournament_id = $2 AND is_approved = TRUE",
                    team1, tournament_id
                )
                t2 = await conn.fetchrow(
                    "SELECT id, name FROM teams WHERE name = $1 AND tournament_id = $2 AND is_approved = TRUE",
                    team2, tournament_id
                )

            if not t1:
                return await interaction.followup.send(embed=_error_embed(f"Team **{team1}** not found or not approved."), ephemeral=True)
            if not t2:
                return await interaction.followup.send(embed=_error_embed(f"Team **{team2}** not found or not approved."), ephemeral=True)

            # Create match record
            async with pool.acquire() as conn:
                match_id = await conn.fetchval("""
                    INSERT INTO matches (tournament_id, team1_id, team2_id, status)
                    VALUES ($1, $2, $3, 'pending')
                    RETURNING id
                """, tournament_id, t1['id'], t2['id'])

            # Create match channel
            settings = await pool.fetchrow(
                "SELECT matches_category_id FROM tournament_settings WHERE tournament_id = $1",
                tournament_id
            )

            match_channel = None
            if settings and settings['matches_category_id']:
                category = self.bot.get_channel(settings['matches_category_id'])
                if category:
                    raw_name = f"{t1['name']}-vs-{t2['name']}".replace(' ', '-')
                    channel_name = to_bold_serif(raw_name)[:100]
                    try:
                        # Get team roles for channel permissions
                        async with pool.acquire() as conn:
                            t1_role_id = await conn.fetchval("SELECT role_id FROM teams WHERE id = $1", t1['id'])
                            t2_role_id = await conn.fetchval("SELECT role_id FROM teams WHERE id = $1", t2['id'])
                        
                        # Set up channel permissions - only the two team roles can see/chat
                        overwrites = {
                            interaction.guild.default_role: discord.PermissionOverwrite(view_channel=False)
                        }
                        
                        # Get participant role to explicitly deny access
                        async with pool.acquire() as conn:
                            role_settings = await conn.fetchrow(
                                "SELECT participant_role_id FROM tournament_settings WHERE tournament_id = $1",
                                tournament_id
                            )
                        
                        if role_settings and role_settings['participant_role_id']:
                            participant_role = interaction.guild.get_role(role_settings['participant_role_id'])
                            if participant_role:
                                overwrites[participant_role] = discord.PermissionOverwrite(view_channel=False)
                        
                        if t1_role_id:
                            t1_role = interaction.guild.get_role(t1_role_id)
                            if t1_role:
                                overwrites[t1_role] = discord.PermissionOverwrite(view_channel=True, send_messages=True)
                        
                        if t2_role_id:
                            t2_role = interaction.guild.get_role(t2_role_id)
                            if t2_role:
                                overwrites[t2_role] = discord.PermissionOverwrite(view_channel=True, send_messages=True)
                        
                        # Add admin role if it exists
                        async with pool.acquire() as conn:
                            role_settings = await conn.fetchrow(
                                "SELECT admin_role_id FROM tournament_settings WHERE tournament_id = $1",
                                tournament_id
                            )
                        if role_settings and role_settings['admin_role_id']:
                            admin_role = interaction.guild.get_role(role_settings['admin_role_id'])
                            if admin_role:
                                overwrites[admin_role] = discord.PermissionOverwrite(view_channel=True, send_messages=True, manage_messages=True)
                        
                        match_channel = await interaction.guild.create_text_channel(
                            name=channel_name,
                            category=category,
                            reason=f"Match #{match_id}: {t1['name']} vs {t2['name']}",
                            overwrites=overwrites
                        )

                        # Get participant role for pings
                        async with pool.acquire() as conn:
                            role_settings = await conn.fetchrow(
                                "SELECT participant_role_id FROM tournament_settings WHERE tournament_id = $1",
                                tournament_id
                            )

                        # Ping both teams outside embed
                        ping_parts = []
                        if t1_role_id:
                            ping_parts.append(f"<@&{t1_role_id}>")
                        if t2_role_id:
                            ping_parts.append(f"<@&{t2_role_id}>")
                        ping_content = " ".join(ping_parts) if ping_parts else ""

                        t1_squad = to_sans_serif_bold(t1['name'])
                        t2_squad = to_sans_serif_bold(t2['name'])
                        
                        # Get custom match channel message from settings
                        async with pool.acquire() as conn:
                            settings = await conn.fetchrow(
                                "SELECT match_channel_message FROM tournament_settings WHERE tournament_id = $1",
                                tournament_id
                            )
                        
                        match_message = settings['match_channel_message'] if settings and settings['match_channel_message'] else "Further announcements will be posted here."
                        
                        # Replace placeholders in message
                        match_message = match_message.replace("{team1_name}", t1['name'])
                        match_message = match_message.replace("{team2_name}", t2['name'])
                        match_message = match_message.replace("{match_id}", str(match_id))
                        
                        announce = discord.Embed(
                            description=match_message,
                            color=discord.Color.blurple()
                        )

                        await match_channel.send(content=ping_content, embed=announce)

                        async with pool.acquire() as conn:
                            await conn.execute(
                                "UPDATE matches SET match_channel_id = $1 WHERE id = $2",
                                match_channel.id, match_id
                            )
                    except Exception as e:
                        log.warning(f"Could not create match channel: {e}")

            # Admin log
            async with pool.acquire() as conn:
                log_settings = await conn.fetchrow(
                    "SELECT admin_log_channel_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            if log_settings and log_settings['admin_log_channel_id']:
                log_channel = self.bot.get_channel(log_settings['admin_log_channel_id'])
                if log_channel:
                    log_embed = discord.Embed(
                        title=f"⚔️ Match Created: {to_sans_serif_bold(t1['name'])} vs {to_sans_serif_bold(t2['name'])}",
                        color=discord.Color.blue()
                    )
                    log_embed.add_field(name="Match ID", value=str(match_id), inline=True)
                    log_embed.add_field(name="Status", value="Pending", inline=True)
                    if match_channel:
                        log_embed.add_field(name="Channel", value=match_channel.mention, inline=True)
                    creator_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                    log_embed.add_field(name="Created By", value=creator_link, inline=False)
                    try:
                        await log_channel.send(embed=log_embed)
                    except Exception as e:
                        log.warning(f"Could not post to admin-log: {e}")

            embed = discord.Embed(
                title="✅ Match Created",
                color=discord.Color.green()
            )
            embed.add_field(name="Match ID", value=f"#{match_id}", inline=True)
            embed.add_field(name="Teams", value=f"{to_sans_serif_bold(t1['name'])} vs {to_sans_serif_bold(t2['name'])}", inline=True)
            embed.add_field(name="Status", value="Pending", inline=True)
            if match_channel:
                embed.add_field(name="Channel", value=match_channel.mention, inline=False)
            if not empirical:
                creator_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Created By", value=creator_link, inline=False)

            await interaction.followup.send(embed=embed, ephemeral=True)

        except Exception as e:
            log.error(f"❌ match-create error: {e}")
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)

    # ═════════════════════════════════════════════════════════════════════════
    # /match-schedule
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="match-schedule", description="Schedule a match time (Tournament Admin only)")
    @app_commands.describe(
        match_id="Match ID",
        hammer_time="Discord timestamp (e.g. <t:1733419800:f>) or raw unix seconds",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete, match_id=match_autocomplete)
    async def match_schedule(
        self,
        interaction: discord.Interaction,
        match_id: str,
        hammer_time: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await (get_tournament_or_raise(tournament, interaction.guild.id) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            if not await _is_admin(interaction.user.id, tournament_id):
                return await interaction.followup.send(embed=_permission_denied_embed(), ephemeral=True)

            # Parse hammer time — Discord format <t:1234567:f> (any style) or raw unix seconds
            import re
            m = re.search(r'<t:(\d+)(?::[a-zA-Z])?>', hammer_time)
            if m:
                epoch = int(m.group(1))
            else:
                try:
                    epoch = int(hammer_time.strip())
                except ValueError:
                    return await interaction.followup.send(
                        embed=_error_embed("Invalid time. Paste a Discord timestamp like `<t:1733419800:f>` or raw unix seconds (e.g. `1733419800`)."),
                        ephemeral=True
                    )

            utc_dt = datetime.fromtimestamp(epoch, tz=pytz.UTC)
            ist_dt = utc_dt.astimezone(pytz.timezone('Asia/Kolkata'))

            pool = get_pool()
            async with pool.acquire() as conn:
                match = await _get_match(conn, parse_match_id(match_id), tournament_id)
                await conn.execute(
                    "UPDATE matches SET scheduled_time = $1, status = 'scheduled' WHERE id = $2",
                    utc_dt.replace(tzinfo=None), parse_match_id(match_id)
                )
                t1 = await conn.fetchrow("SELECT name FROM teams WHERE id = $1", match['team1_id'])
                t2 = await conn.fetchrow("SELECT name FROM teams WHERE id = $1", match['team2_id'])

            # Post schedule announcement in the matches channel (updates category)
            async with pool.acquire() as conn:
                upd_settings = await conn.fetchrow(
                    "SELECT announcements_channel_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            if upd_settings and upd_settings['announcements_channel_id']:
                matches_channel = self.bot.get_channel(upd_settings['announcements_channel_id'])
                if matches_channel:
                    sched_embed = discord.Embed(
                        title=f"📅 Match Scheduled — {to_sans_serif_bold(t1['name'])} vs {to_sans_serif_bold(t2['name'])}",
                        description=f"**Time:** <t:{epoch}:F>\n(<t:{epoch}:R>)",
                        color=discord.Color.blue()
                    )
                    sched_embed.add_field(name="Match ID", value=f"#{match_id}", inline=True)
                    try:
                        await matches_channel.send(embed=sched_embed)
                    except Exception as e:
                        log.warning(f"Could not post schedule announcement: {e}")

            embed = discord.Embed(
                title="✅ Match Scheduled",
                color=discord.Color.green()
            )
            embed.add_field(name="Match", value=f"#{match_id}: {to_sans_serif_bold(t1['name'])} vs {to_sans_serif_bold(t2['name'])}", inline=False)
            embed.add_field(name="Time", value=f"<t:{epoch}:F>", inline=True)
            embed.add_field(name="IST", value=ist_dt.strftime("%Y-%m-%d %H:%M IST"), inline=True)
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Scheduled By", value=admin_link, inline=False)

            await interaction.followup.send(embed=embed, ephemeral=True)

        except Exception as e:
            log.error(f"❌ match-schedule error: {e}")
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)

    # ═════════════════════════════════════════════════════════════════════════
    # /match-start
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="match-start", description="Start a match (Tournament Admin only)")
    @app_commands.describe(
        match_id="Match ID",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete, match_id=match_autocomplete)
    async def match_start(
        self,
        interaction: discord.Interaction,
        match_id: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await (get_tournament_or_raise(tournament, interaction.guild.id) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            if not await _is_admin(interaction.user.id, tournament_id):
                return await interaction.followup.send(embed=_permission_denied_embed(), ephemeral=True)

            pool = get_pool()
            async with pool.acquire() as conn:
                match = await _get_match(conn, parse_match_id(match_id), tournament_id)

                if match['status'] not in ('pending', 'scheduled'):
                    return await interaction.followup.send(
                        embed=_error_embed(f"Match is `{match['status']}` — can only start pending or scheduled matches."),
                        ephemeral=True
                    )

                t1 = await conn.fetchrow("SELECT name FROM teams WHERE id = $1", match['team1_id'])
                t2 = await conn.fetchrow("SELECT name FROM teams WHERE id = $1", match['team2_id'])
                await conn.execute("UPDATE matches SET status = 'active' WHERE id = $1", parse_match_id(match_id))

            # Ping participants in the MATCHES channel (updates category) — match is starting
            async with pool.acquire() as conn:
                upd_settings = await conn.fetchrow(
                    "SELECT announcements_channel_id, participant_role_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            if upd_settings and upd_settings['announcements_channel_id']:
                matches_channel = self.bot.get_channel(upd_settings['announcements_channel_id'])
                if matches_channel:
                    ping = "This match is starting! 🔴"
                    if upd_settings['participant_role_id']:
                        ping = f"<@&{upd_settings['participant_role_id']}> This match is starting! 🔴"

                    live_embed = discord.Embed(
                        title=f"⚔️ {to_sans_serif_bold(t1['name'])} vs {to_sans_serif_bold(t2['name'])}",
                        description="Match is now **LIVE**!",
                        color=discord.Color.red()
                    )
                    live_embed.add_field(name="Match ID", value=f"#{match_id}", inline=True)
                    live_embed.add_field(name="Status", value="🔴 Active", inline=True)
                    live_embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
                    if match['scheduled_time']:
                        live_embed.add_field(
                            name="Scheduled Time",
                            value=f"<t:{int(match['scheduled_time'].replace(tzinfo=dt_timezone.utc).timestamp())}:F>",
                            inline=True
                        )
                    try:
                        await matches_channel.send(content=ping, embed=live_embed)
                    except Exception as e:
                        log.warning(f"Could not post live announcement: {e}")

            # Post initial scoreboard (all 0⭐ 0%) in results channel
            async with pool.acquire() as conn:
                res_settings = await conn.fetchrow(
                    "SELECT results_channel_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            if res_settings and res_settings['results_channel_id']:
                results_channel = self.bot.get_channel(res_settings['results_channel_id'])
                if results_channel:
                    from bot.services.scoreboard import post_initial_scoreboard
                    sb_msg_id = await post_initial_scoreboard(
                        results_channel,
                        parse_match_id(match_id),
                        t1['name'],
                        t2['name'],
                        tournament_data['name']
                    )
                    if sb_msg_id:
                        async with pool.acquire() as conn:
                            await conn.execute(
                                "UPDATE matches SET scoreboard_message_id = $1, scoreboard_channel_id = $2 WHERE id = $3",
                                sb_msg_id, res_settings['results_channel_id'], parse_match_id(match_id)
                            )

            embed = discord.Embed(
                title="✅ Match Started",
                description=f"**{to_sans_serif_bold(t1['name'])}** vs **{to_sans_serif_bold(t2['name'])}** is now live!",
                color=discord.Color.green()
            )
            embed.add_field(name="Match ID", value=f"#{match_id}", inline=True)
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Started By", value=admin_link, inline=False)

            await interaction.followup.send(embed=embed, ephemeral=True)

        except Exception as e:
            log.error(f"❌ match-start error: {e}")
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)

    # ═════════════════════════════════════════════════════════════════════════
    # /match-end
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="match-end", description="End a match (Tournament Admin only)")
    @app_commands.describe(
        match_id="Match ID",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete, match_id=match_autocomplete)
    async def match_end(
        self,
        interaction: discord.Interaction,
        match_id: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await (get_tournament_or_raise(tournament, interaction.guild.id) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            if not await _is_admin(interaction.user.id, tournament_id):
                return await interaction.followup.send(embed=_permission_denied_embed(), ephemeral=True)

            pool = get_pool()
            async with pool.acquire() as conn:
                match = await _get_match(conn, parse_match_id(match_id), tournament_id)

                if match['status'] != 'active':
                    return await interaction.followup.send(
                        embed=_error_embed(f"Match is `{match['status']}` — can only end active matches."),
                        ephemeral=True
                    )

                t1 = await conn.fetchrow("SELECT name FROM teams WHERE id = $1", match['team1_id'])
                t2 = await conn.fetchrow("SELECT name FROM teams WHERE id = $1", match['team2_id'])
                await conn.execute(
                    "UPDATE matches SET status = 'completed', completed_at = NOW() WHERE id = $1",
                    parse_match_id(match_id)
                )

                # Calculate winner from district_scores totals
                scores = await conn.fetch("""
                    SELECT team_id, SUM(current_stars) AS total_stars, SUM(current_percent) AS total_percent
                    FROM district_scores
                    WHERE match_id = $1
                    GROUP BY team_id
                """, parse_match_id(match_id))

            team_totals = {s['team_id']: (s['total_stars'], s['total_percent']) for s in scores}
            t1_stars, t1_pct = team_totals.get(match['team1_id'], (0, 0))
            t2_stars, t2_pct = team_totals.get(match['team2_id'], (0, 0))

            if t1_stars > t2_stars or (t1_stars == t2_stars and t1_pct > t2_pct):
                winner, winner_stars, winner_pct = t1, t1_stars, t1_pct
            elif t2_stars > t1_stars or (t2_stars == t1_stars and t2_pct > t1_pct):
                winner, winner_stars, winner_pct = t2, t2_stars, t2_pct
            else:
                winner = None

            # Post result in match channel (keep scoreboard in results channel)
            if match['match_channel_id']:
                match_channel = self.bot.get_channel(match['match_channel_id'])
                if match_channel:
                    if winner:
                        result_text = f"🏆 **{winner['name']}** won the match! ({winner_stars}⭐ {winner_pct}%)"
                    else:
                        result_text = "🤝 The match ended in a tie!"
                    result_embed = discord.Embed(
                        title="🏁 Match Completed",
                        description=f"{to_sans_serif_bold(t1['name'])} vs {to_sans_serif_bold(t2['name'])}\n\n{result_text}",
                        color=discord.Color.gold()
                    )
                    result_embed.add_field(name="Match ID", value=f"#{match_id}", inline=True)
                    result_embed.add_field(
                        name="Final Score",
                        value=f"{t1['name']}: {t1_stars}⭐ {t1_pct}%\n{t2['name']}: {t2_stars}⭐ {t2_pct}%",
                        inline=True
                    )
                    try:
                        await match_channel.send(embed=result_embed)
                    except Exception as e:
                        log.warning(f"Could not post result embed: {e}")

            # Edit the scoreboard message to show winner — no separate send
            async with pool.acquire() as conn:
                res_settings = await conn.fetchrow(
                    "SELECT results_channel_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            if res_settings and res_settings['results_channel_id']:
                results_channel = self.bot.get_channel(res_settings['results_channel_id'])
                if results_channel and match['scoreboard_message_id']:
                    try:
                        msg = await results_channel.fetch_message(match['scoreboard_message_id'])
                        if msg and msg.embeds:
                            edited_embed = msg.embeds[0]
                            if winner:
                                edited_embed.color = discord.Color.gold()
                                edited_embed.set_footer(text=f"🏆 {winner['name']} won! — {winner_stars}⭐ {winner_pct}%")
                            else:
                                edited_embed.color = discord.Color.greyple()
                                edited_embed.set_footer(text="🤝 Match ended in a tie!")
                            await msg.edit(embed=edited_embed)
                    except Exception as e:
                        log.warning(f"Could not edit scoreboard with result: {e}")

            embed = discord.Embed(
                title="✅ Match Ended",
                description=f"**{to_sans_serif_bold(t1['name'])}** vs **{to_sans_serif_bold(t2['name'])}** completed.",
                color=discord.Color.green()
            )
            embed.add_field(name="Match ID", value=f"#{match_id}", inline=True)
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Ended By", value=admin_link, inline=False)

            await interaction.followup.send(embed=embed, ephemeral=True)

        except Exception as e:
            log.error(f"❌ match-end error: {e}")
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)

    # ═════════════════════════════════════════════════════════════════════════
    # /match-delete
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="match-delete", description="Delete a match (Tournament Admin only)")
    @app_commands.describe(
        match_id="Match ID",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Hide response? (default: True=hidden / False=public)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete, match_id=match_autocomplete)
    async def match_delete(
        self,
        interaction: discord.Interaction,
        match_id: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await (get_tournament_or_raise(tournament, interaction.guild.id) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            if not await _is_admin(interaction.user.id, tournament_id):
                return await interaction.followup.send(embed=_permission_denied_embed(), ephemeral=True)

            pool = get_pool()
            async with pool.acquire() as conn:
                match = await _get_match(conn, parse_match_id(match_id), tournament_id)
                t1 = await conn.fetchrow("SELECT name FROM teams WHERE id = $1", match['team1_id'])
                t2 = await conn.fetchrow("SELECT name FROM teams WHERE id = $1", match['team2_id'])
                await conn.execute("DELETE FROM matches WHERE id = $1", parse_match_id(match_id))

            # Delete match channel
            if match['match_channel_id']:
                channel = self.bot.get_channel(match['match_channel_id'])
                if channel:
                    try:
                        await channel.delete(reason=f"Match #{match_id} deleted")
                    except Exception as e:
                        log.warning(f"Could not delete match channel: {e}")

            embed = discord.Embed(
                title="✅ Match Deleted",
                description=f"Match **#{match_id}** ({t1['name']} vs {t2['name']}) has been deleted.",
                color=discord.Color.green()
            )
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Deleted By", value=admin_link, inline=False)

            await interaction.followup.send(embed=embed, ephemeral=True)

        except Exception as e:
            log.error(f"❌ match-delete error: {e}")
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)

    # ═════════════════════════════════════════════════════════════════════════
    # /match-list
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="match-list", description="List matches in a tournament")
    @app_commands.describe(
        tournament="Tournament name or initials (defaults to active)",
        status="Filter by status",
        empirical="Hide response? (default: True=hidden / False=public)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    @app_commands.choices(status=[
        app_commands.Choice(name="All", value="all"),
        app_commands.Choice(name="Pending", value="pending"),
        app_commands.Choice(name="Scheduled", value="scheduled"),
        app_commands.Choice(name="Active", value="active"),
        app_commands.Choice(name="Completed", value="completed"),
    ])
    async def match_list(
        self,
        interaction: discord.Interaction,
        tournament: Optional[str] = None,
        status: Optional[str] = "all",
        empirical: Optional[bool] = True
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            tournament_data = await (get_tournament_or_raise(tournament, interaction.guild.id) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            pool = get_pool()
            async with pool.acquire() as conn:
                if status == "all":
                    matches = await conn.fetch("""
                        SELECT m.id, m.status, m.scheduled_time,
                               t1.name AS team1, t2.name AS team2
                        FROM matches m
                        JOIN teams t1 ON m.team1_id = t1.id
                        JOIN teams t2 ON m.team2_id = t2.id
                        WHERE m.tournament_id = $1
                        ORDER BY m.id DESC LIMIT 10
                    """, tournament_id)
                else:
                    matches = await conn.fetch("""
                        SELECT m.id, m.status, m.scheduled_time,
                               t1.name AS team1, t2.name AS team2
                        FROM matches m
                        JOIN teams t1 ON m.team1_id = t1.id
                        JOIN teams t2 ON m.team2_id = t2.id
                        WHERE m.tournament_id = $1 AND m.status = $2
                        ORDER BY m.id DESC LIMIT 10
                    """, tournament_id, status)

            status_emoji = {
                "pending": "⏳", "scheduled": "📅",
                "active": "🔴", "completed": "✅"
            }

            embed = discord.Embed(
                title=f"⚔️ Matches — {tournament_data['name']}",
                color=discord.Color.blurple()
            )

            if not matches:
                embed.description = "No matches found."
            else:
                for m in matches:
                    emoji = status_emoji.get(m['status'], "❓")
                    time_str = ""
                    if m['scheduled_time']:
                        time_str = f"\n🕐 {m['scheduled_time'].strftime('%Y-%m-%d %H:%M UTC')}"
                    embed.add_field(
                        name=f"{emoji} #{m['id']}: {m['team1']} vs {m['team2']}",
                        value=f"Status: **{m['status'].capitalize()}**{time_str}",
                        inline=False
                    )

            if not empirical:
                requester_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Requested By", value=requester_link, inline=False)

            await interaction.followup.send(embed=embed, ephemeral=True)

        except Exception as e:
            log.error(f"❌ match-list error: {e}")
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)

    # ═════════════════════════════════════════════════════════════════════════
    # /ban-district
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="ban-district", description="Ban a district for a match (Team Leader/Co-Leader only)")
    @app_commands.describe(
        match_id="The match to ban a district in",
        district="District to ban",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Hide response? (default: True=hidden)",
    )
    @app_commands.autocomplete(
        match_id=match_autocomplete,
        district=district_autocomplete,
        tournament=tournament_name_autocomplete,
    )
    async def ban_district(
        self,
        interaction: discord.Interaction,
        match_id: str,
        district: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True,
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            from bot.utils.constants import resolve_district, DISTRICT_NAMES
            tournament_data = await (get_tournament_or_raise(tournament, interaction.guild.id) if tournament
                                     else get_active_tournament_or_raise(interaction.guild.id))
            tournament_id = tournament_data['id']

            district_num = resolve_district(district)
            if district_num is None:
                return await interaction.followup.send(embed=_error_embed(f"Unknown district: '{district}'"), ephemeral=True)

            pool = get_pool()
            mid = parse_match_id(match_id)

            async with pool.acquire() as conn:
                match = await conn.fetchrow("""
                    SELECT m.*, t1.name AS team1_name, t2.name AS team2_name,
                           t1.role_id AS t1_role_id, t2.role_id AS t2_role_id
                    FROM matches m
                    JOIN teams t1 ON m.team1_id = t1.id
                    JOIN teams t2 ON m.team2_id = t2.id
                    WHERE m.id = $1 AND m.tournament_id = $2
                """, mid, tournament_id)

                if not match:
                    return await interaction.followup.send(embed=_error_embed(f"Match #{mid} not found."), ephemeral=True)

                if match['status'] not in ('pending', 'scheduled'):
                    return await interaction.followup.send(
                        embed=_error_embed("Bans can only be set for pending or scheduled matches."), ephemeral=True
                    )

                # Check user is a leader/sudo of one of the two teams
                member_row = await conn.fetchrow("""
                    SELECT tm.team_id, tm.role FROM team_members tm
                    JOIN teams t ON tm.team_id = t.id
                    WHERE tm.user_id = $1 AND t.tournament_id = $2
                        AND tm.team_id IN ($3, $4)
                        AND tm.role IN ('leader', 'sudo')
                """, interaction.user.id, tournament_id, match['team1_id'], match['team2_id'])

                # Also allow tournament admins to set bans
                is_admin = await _is_admin(interaction.user.id, tournament_id)

                # Enforce: only team leaders/co-leaders or tournament admins can ban
                if not member_row and not is_admin:
                    # User is either not on a team in this match, or is a member (not leader/co-leader)
                    return await interaction.followup.send(
                        embed=_error_embed("❌ Only **team leaders/co-leaders** can ban districts. Members cannot ban."), ephemeral=True
                    )

                # Determine which team slot to fill
                if is_admin and not member_row:
                    # Admin must specify — just check which team they want via the team param
                    # For simplicity, treat as team1 if team1 not set, else team2
                    team_id = match['team1_id'] if not match['team1_ban'] else match['team2_id']
                    log.info(f"🔧 Admin {interaction.user.id} banning for team {team_id}")
                else:
                    team_id = member_row['team_id']
                    role = member_row['role']
                    log.info(f"🔧 {role.upper()} {interaction.user.id} banning for team {team_id}")

                is_team1 = (team_id == match['team1_id'])
                ban_col = 'team1_ban' if is_team1 else 'team2_ban'
                team_name = match['team1_name'] if is_team1 else match['team2_name']

                if match[ban_col] is not None:
                    return await interaction.followup.send(
                        embed=_error_embed(f"**{team_name}** has already set their ban: **{DISTRICT_NAMES[match[ban_col]]}**."),
                        ephemeral=True
                    )

                # Set the ban
                await conn.execute(
                    f"UPDATE matches SET {ban_col} = $1 WHERE id = $2",
                    district_num, mid
                )

                # Reload to check if both bans are now set
                match = await conn.fetchrow("SELECT * FROM matches WHERE id = $1", mid)
                
                # Update banned_districts array: add this ban to it (or create array if first ban)
                current_banned = match['banned_districts'] or []
                if district_num not in current_banned:
                    current_banned.append(district_num)
                    await conn.execute(
                        "UPDATE matches SET banned_districts = $1 WHERE id = $2",
                        sorted(current_banned), mid
                    )
                
                # Get log settings in same connection
                log_settings = await conn.fetchrow(
                    "SELECT admin_log_channel_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )

            # Post admin log outside of connection
            if log_settings and log_settings['admin_log_channel_id']:
                log_channel = self.bot.get_channel(log_settings['admin_log_channel_id'])
                if log_channel:
                    banning_user_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                    log_embed = discord.Embed(
                        title=f"🚫 District Ban: {team_name}",
                        color=discord.Color.orange()
                    )
                    log_embed.add_field(name="Match ID", value=f"#{mid}", inline=True)
                    log_embed.add_field(name="Team", value=team_name, inline=True)
                    log_embed.add_field(name="District", value=DISTRICT_NAMES[district_num], inline=True)
                    log_embed.add_field(name="Banned By", value=banning_user_link, inline=False)
                    try:
                        await log_channel.send(embed=log_embed)
                    except Exception as e:
                        log.warning(f"Could not post ban to admin-log: {e}")

            await interaction.followup.send(
                embed=discord.Embed(
                    title="✅ District Banned",
                    description=f"**{team_name}** banned **{DISTRICT_NAMES[district_num]}** for match #{mid}.",
                    color=discord.Color.orange(),
                ),
                ephemeral=True,
            )

            # Check if both teams have banned — reveal if so
            await self._try_reveal_bans(match, interaction.guild, tournament_id)

        except Exception as e:
            log.error(f"❌ ban-district error: {e}", exc_info=True)
            await interaction.followup.send(embed=_error_embed(str(e)), ephemeral=True)

    async def _try_reveal_bans(self, match: dict, guild: discord.Guild, tournament_id: int):
        """Mark bans as revealed and announce in match channel when both teams have set them."""
        if match['team1_ban'] is None or match['team2_ban'] is None:
            return

        from bot.utils.constants import DISTRICT_NAMES
        pool = get_pool()

        # Mark bans as revealed (banned_districts already populated when each ban was set)
        async with pool.acquire() as conn:
            await conn.execute(
                "UPDATE matches SET bans_revealed_at = NOW() WHERE id = $1",
                match['id']
            )

            t1 = await conn.fetchrow("SELECT name FROM teams WHERE id = $1", match['team1_id'])
            t2 = await conn.fetchrow("SELECT name FROM teams WHERE id = $1", match['team2_id'])

        if match.get('match_channel_id'):
            channel = self.bot.get_channel(match['match_channel_id'])
            if channel:
                embed = discord.Embed(
                    title="🚫 District Bans Revealed",
                    description=(
                        f"Both teams have submitted their bans!\n\n"
                        f"**{t1['name']}** banned: **{DISTRICT_NAMES[match['team1_ban']]}**\n"
                        f"**{t2['name']}** banned: **{DISTRICT_NAMES[match['team2_ban']]}**\n\n"
                        f"These districts will **not** count for this match."
                    ),
                    color=discord.Color.red(),
                )
                try:
                    await channel.send(embed=embed)
                except Exception as e:
                    log.warning(f"Could not reveal bans: {e}")


async def setup(bot: commands.Bot):
    await bot.add_cog(MatchCog(bot))
