"""
Timezone Cog

Handles player timezone storage and match timezone grid image rendering.
"""

import discord
from discord.ext import commands
from discord import app_commands
import logging
from typing import Optional
from datetime import datetime, timezone, timedelta
from io import BytesIO
import os

import pytz

from bot.db import get_pool, is_tournament_admin, is_super_admin
from bot.utils import (
    get_tournament_or_raise,
    get_active_tournament_or_raise,
    tournament_name_autocomplete,
)
from bot.utils.discord_helpers import fetch_player_link
from bot.utils.text_formatting import to_sans_serif_bold
from bot.cogs.matches import match_autocomplete, parse_match_id

log = logging.getLogger(__name__)

FONTS_DIR = os.path.join(os.path.dirname(os.path.dirname(__file__)), "assets", "fonts")


# ─────────────────────────────────────────────────────────────────────────────
# Timezone parsing
# ─────────────────────────────────────────────────────────────────────────────

def parse_timezone_offset(tz_string: str) -> tuple[int, str]:
    """
    Parse a timezone offset string into (offset_minutes, display).
    Accepts: "+05:30", "-08:00", "UTC", "+00:00", "0"
    Returns: (330, "+05:30")
    Raises: ValueError if invalid
    """
    tz_string = tz_string.strip()

    if tz_string.upper() == "UTC" or tz_string == "0" or tz_string == "+00:00" or tz_string == "-00:00":
        return 0, "UTC"

    if not (tz_string.startswith('+') or tz_string.startswith('-')):
        raise ValueError("Offset must start with + or - (e.g. +05:30 or -08:00)")

    sign = 1 if tz_string[0] == '+' else -1
    parts = tz_string[1:].split(':')

    if len(parts) != 2:
        raise ValueError("Format must be ±HH:MM (e.g. +05:30)")

    try:
        hours = int(parts[0])
        minutes = int(parts[1])
    except ValueError:
        raise ValueError("Hours and minutes must be numbers (e.g. +05:30)")

    if hours > 14 or minutes > 59:
        raise ValueError("Invalid offset: hours must be ≤14, minutes ≤59")

    total_minutes = sign * (hours * 60 + minutes)
    display = f"{tz_string[0]}{hours:02d}:{minutes:02d}"
    return total_minutes, display


def offset_to_local_time(gmt_hour: int, offset_minutes: int) -> str:
    """Convert a GMT hour to local time string given an offset in minutes."""
    total_minutes = gmt_hour * 60 + offset_minutes
    # Wrap around 24h
    total_minutes = total_minutes % (24 * 60)
    h = total_minutes // 60
    m = total_minutes % 60
    return f"{h:02d}:{m:02d}"


# ─────────────────────────────────────────────────────────────────────────────
# Image rendering
# ─────────────────────────────────────────────────────────────────────────────

def render_match_timezone_image(
    match_title: str,
    teams: list  # list of (team_name, [{"display_name": str, "offset_minutes": int|None, "timezone_display": str|None}])
) -> BytesIO:
    """
    Render a timezone grid image for a match.
    Returns PNG as BytesIO.
    """
    from PIL import Image, ImageDraw, ImageFont

    GMT_START = 9
    GMT_END = 21
    GMT_HOURS = list(range(GMT_START, GMT_END + 1))  # 9 to 21 inclusive = 13 columns

    COL_PLAYER = 160
    COL_TZ = 80
    COL_HOUR = 50
    PADDING = 20
    ROW_H = 40
    HEADER_H = 46
    TEAM_GAP = 14
    SEP_H = 10

    # Count total rows
    total_players = sum(len(players) for _, players in teams)
    total_separators = len(teams) - 1

    total_width = PADDING * 2 + COL_PLAYER + COL_TZ + COL_HOUR * len(GMT_HOURS)
    total_height = (PADDING * 2 + HEADER_H + ROW_H * total_players
                    + TEAM_GAP * len(teams) + SEP_H * total_separators + 10)

    img = Image.new("RGB", (total_width, total_height), "#ffffff")
    draw = ImageDraw.Draw(img)

    # Load fonts
    bold_font = regular_font = small_font = None
    try:
        bold_path = os.path.join(FONTS_DIR, "Roboto-Bold.ttf")
        regular_path = os.path.join(FONTS_DIR, "Roboto-Regular.ttf")
        if os.path.exists(bold_path) and os.path.exists(regular_path):
            bold_font = ImageFont.truetype(bold_path, 14)
            regular_font = ImageFont.truetype(regular_path, 13)
            small_font = ImageFont.truetype(regular_path, 11)
    except Exception as e:
        log.warning(f"Could not load Roboto fonts: {e}")

    if bold_font is None:
        bold_font = ImageFont.load_default()
        regular_font = ImageFont.load_default()
        small_font = ImageFont.load_default()

    TEXT_DARK = "#111827"
    TEXT_MED = "#374151"
    ROW_ALT = "#f3f4f6"
    SEP_COLOR = "#e5e7eb"
    HEADER_BG = "#1f2937"
    HEADER_TEXT = "#ffffff"

    # Title
    title_y = PADDING
    draw.text((total_width // 2, title_y), match_title, font=bold_font, fill=TEXT_DARK, anchor="mt")

    # Header row
    header_y = title_y + 24
    draw.rectangle([PADDING, header_y, total_width - PADDING, header_y + HEADER_H], fill=HEADER_BG)

    x = PADDING
    draw.text((x + 6, header_y + HEADER_H // 2), "Player", font=bold_font, fill=HEADER_TEXT, anchor="lm")
    x += COL_PLAYER
    draw.text((x + 6, header_y + HEADER_H // 2), "Timezone", font=bold_font, fill=HEADER_TEXT, anchor="lm")
    x += COL_TZ
    for h in GMT_HOURS:
        label = f"{h}:00"
        draw.text((x + COL_HOUR // 2, header_y + HEADER_H // 2), label, font=small_font, fill=HEADER_TEXT, anchor="mm")
        x += COL_HOUR

    # Rows
    row_y = header_y + HEADER_H
    row_index = 0

    for team_index, (team_name, players) in enumerate(teams):
        # Team gap + label
        row_y += TEAM_GAP
        draw.text((PADDING + 4, row_y - TEAM_GAP // 2), f"▸ {team_name}", font=bold_font, fill=TEXT_MED, anchor="lm")

        for player in players:
            bg = "#ffffff" if row_index % 2 == 0 else ROW_ALT
            draw.rectangle([PADDING, row_y, total_width - PADDING, row_y + ROW_H], fill=bg)

            x = PADDING
            # Player name
            draw.text((x + 6, row_y + ROW_H // 2), player["display_name"][:22], font=regular_font, fill=TEXT_DARK, anchor="lm")
            x += COL_PLAYER

            # Timezone display
            tz_label = player.get("timezone_display") or "--"
            draw.text((x + 6, row_y + ROW_H // 2), tz_label, font=regular_font, fill=TEXT_MED, anchor="lm")
            x += COL_TZ

            # Hour cells
            offset = player.get("offset_minutes")
            for h in GMT_HOURS:
                if offset is not None:
                    cell_text = offset_to_local_time(h, offset)
                else:
                    cell_text = "--"
                draw.text((x + COL_HOUR // 2, row_y + ROW_H // 2), cell_text, font=small_font, fill=TEXT_DARK, anchor="mm")
                # Cell divider
                draw.line([(x, row_y), (x, row_y + ROW_H)], fill=SEP_COLOR, width=1)
                x += COL_HOUR

            # Row bottom line
            draw.line([(PADDING, row_y + ROW_H), (total_width - PADDING, row_y + ROW_H)], fill=SEP_COLOR, width=1)

            row_y += ROW_H
            row_index += 1

        # Team separator
        if team_index < len(teams) - 1:
            row_y += SEP_H
            draw.line([(PADDING, row_y - SEP_H // 2), (total_width - PADDING, row_y - SEP_H // 2)], fill="#6b7280", width=2)

    buf = BytesIO()
    img.save(buf, format="PNG")
    buf.seek(0)
    return buf


# ─────────────────────────────────────────────────────────────────────────────
# Cog
# ─────────────────────────────────────────────────────────────────────────────

class TimezoneCog(commands.Cog):
    """Player timezone management and match timezone visualization."""

    def __init__(self, bot: commands.Bot):
        self.bot = bot

    # ═════════════════════════════════════════════════════════════════════════
    # /timezone-set
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="timezone-set", description="Set a player's timezone offset")
    @app_commands.describe(
        timezone_offset="Offset from UTC, e.g. +05:30, -08:00, UTC",
        user="Set timezone for another user (admin/leader only)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    async def timezone_set(
        self,
        interaction: discord.Interaction,
        timezone_offset: str,
        user: Optional[discord.User] = None,
        empirical: Optional[bool] = True
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            target = user if user else interaction.user

            # If setting for someone else, must be admin
            if user and user.id != interaction.user.id:
                pool = get_pool()
                # Check if super admin or any tournament admin in this guild
                is_sadmin = await is_super_admin(interaction.user.id)
                if not is_sadmin:
                    async with pool.acquire() as conn:
                        t_admin = await conn.fetchval("""
                            SELECT ta.id FROM tournament_admins ta
                            JOIN tournaments t ON ta.tournament_id = t.id
                            WHERE ta.user_id = $1 AND t.server_id = $2
                            LIMIT 1
                        """, interaction.user.id, interaction.guild.id)
                    if not t_admin:
                        return await interaction.followup.send(
                            embed=discord.Embed(
                                title="❌ Permission Denied",
                                description="Only tournament admins can set timezones for other players.",
                                color=discord.Color.red()
                            ),
                            ephemeral=True
                        )

            # Parse offset
            try:
                offset_minutes, display = parse_timezone_offset(timezone_offset)
            except ValueError as e:
                return await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Invalid Timezone",
                        description=f"{e}\n\n**Examples:** `+05:30`, `-08:00`, `UTC`, `+00:00`",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )

            # Store in DB
            pool = get_pool()
            async with pool.acquire() as conn:
                await conn.execute("""
                    INSERT INTO player_timezones (user_id, timezone_offset_minutes, timezone_display, updated_at)
                    VALUES ($1, $2, $3, NOW())
                    ON CONFLICT (user_id) DO UPDATE
                        SET timezone_offset_minutes = $2,
                            timezone_display = $3,
                            updated_at = NOW()
                """, target.id, offset_minutes, display)

            # Show current local time for confirmation
            now_utc = datetime.now(timezone.utc)
            local_time = now_utc + timedelta(minutes=offset_minutes)
            local_str = local_time.strftime("%H:%M on %Y-%m-%d")

            embed = discord.Embed(
                title="✅ Timezone Set",
                color=discord.Color.green()
            )
            embed.add_field(name="Player", value=target.mention, inline=True)
            embed.add_field(name="Timezone", value=display, inline=True)
            embed.add_field(name="Their Current Time", value=local_str, inline=True)

            if not empirical:
                setter_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Set By", value=setter_link, inline=False)

            await interaction.followup.send(embed=embed, ephemeral=True)

        except Exception as e:
            log.error(f"❌ timezone-set error: {e}")
            await interaction.followup.send(
                embed=discord.Embed(title="❌ Error", description=str(e), color=discord.Color.red()),
                ephemeral=True
            )

    # ═════════════════════════════════════════════════════════════════════════
    # /timezone-get
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="timezone-get", description="Check a player's stored timezone")
    @app_commands.describe(
        user="Player to check (defaults to yourself)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    async def timezone_get(
        self,
        interaction: discord.Interaction,
        user: Optional[discord.User] = None,
        empirical: Optional[bool] = True
    ):
        await interaction.response.defer(ephemeral=empirical)
        try:
            target = user if user else interaction.user
            pool = get_pool()

            async with pool.acquire() as conn:
                row = await conn.fetchrow(
                    "SELECT timezone_offset_minutes, timezone_display FROM player_timezones WHERE user_id = $1",
                    target.id
                )

            if not row:
                return await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ No Timezone Set",
                        description=f"{target.mention} has not set a timezone yet. Use `/timezone-set` to set one.",
                        color=discord.Color.orange()
                    ),
                    ephemeral=True
                )

            offset_minutes = row['timezone_offset_minutes']
            now_utc = datetime.now(timezone.utc)
            local_time = now_utc + timedelta(minutes=offset_minutes)

            embed = discord.Embed(title="🕐 Player Timezone", color=discord.Color.blurple())
            embed.add_field(name="Player", value=target.mention, inline=True)
            embed.add_field(name="Timezone", value=row['timezone_display'], inline=True)
            embed.add_field(name="Current Local Time", value=local_time.strftime("%H:%M on %Y-%m-%d"), inline=True)

            if not empirical:
                requester_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Requested By", value=requester_link, inline=False)

            await interaction.followup.send(embed=embed, ephemeral=True)

        except Exception as e:
            log.error(f"❌ timezone-get error: {e}")
            await interaction.followup.send(
                embed=discord.Embed(title="❌ Error", description=str(e), color=discord.Color.red()),
                ephemeral=True
            )

    # ═════════════════════════════════════════════════════════════════════════
    # /match-timezones
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="match-timezones", description="Render timezone grid for a match")
    @app_commands.describe(
        match_id="Match ID",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete, match_id=match_autocomplete)
    async def match_timezones(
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

            pool = get_pool()
            async with pool.acquire() as conn:
                match = await conn.fetchrow(
                    "SELECT * FROM matches WHERE id = $1 AND tournament_id = $2",
                    parse_match_id(match_id), tournament_id
                )
                if not match:
                    return await interaction.followup.send(
                        embed=discord.Embed(title="❌ Error", description=f"Match #{match_id} not found.", color=discord.Color.red()),
                        ephemeral=True
                    )

                t1 = await conn.fetchrow("SELECT id, name FROM teams WHERE id = $1", match['team1_id'])
                t2 = await conn.fetchrow("SELECT id, name FROM teams WHERE id = $1", match['team2_id'])

                # Get rosters
                t1_members = await conn.fetch(
                    "SELECT user_id FROM team_members WHERE team_id = $1", t1['id']
                )
                t2_members = await conn.fetch(
                    "SELECT user_id FROM team_members WHERE team_id = $1", t2['id']
                )

            # Build player dicts with timezone info
            async def build_player_list(members):
                players = []
                for m in members:
                    member = interaction.guild.get_member(m['user_id'])
                    display_name = member.display_name if member else str(m['user_id'])

                    async with pool.acquire() as conn:
                        tz_row = await conn.fetchrow(
                            "SELECT timezone_offset_minutes, timezone_display FROM player_timezones WHERE user_id = $1",
                            m['user_id']
                        )

                    players.append({
                        "display_name": display_name,
                        "offset_minutes": tz_row['timezone_offset_minutes'] if tz_row else None,
                        "timezone_display": tz_row['timezone_display'] if tz_row else None,
                    })
                return players

            t1_players = await build_player_list(t1_members)
            t2_players = await build_player_list(t2_members)

            match_title = f"{t1['name']} vs {t2['name']}"
            teams_data = [
                (t1['name'], t1_players),
                (t2['name'], t2_players),
            ]

            # Render image — send the image only
            buf = render_match_timezone_image(match_title, teams_data)

            await interaction.followup.send(
                file=discord.File(buf, filename="timezones.png"),
                ephemeral=True
            )

        except Exception as e:
            log.error(f"❌ match-timezones error: {e}")
            await interaction.followup.send(
                embed=discord.Embed(title="❌ Error", description=str(e), color=discord.Color.red()),
                ephemeral=True
            )


async def setup(bot: commands.Bot):
    await bot.add_cog(TimezoneCog(bot))
