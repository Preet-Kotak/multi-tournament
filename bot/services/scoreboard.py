"""
Scoreboard Service

Builds and maintains the monospace match scoreboard message
posted in the results channel. Zero scores on match start,
edited as 2nd attacks complete per district.
"""

import discord
import logging
from bot.db import get_pool
from bot.utils.constants import DISTRICT_NAMES
from bot.utils.text_formatting import to_sans_serif_bold

log = logging.getLogger(__name__)


DISTRICT_ORDER = list(range(9))  # 0-8


async def build_scoreboard_text(match_id: int, team1_name: str, team2_name: str) -> str:
    """
    Build the monospace scoreboard for a match.
    Reads current district_scores for both teams.
    Returns the text WITHOUT code fences (caller adds them).
    """
    pool = get_pool()

    # Fetch scores: rows of (team_id, district, stars, percent)
    async with pool.acquire() as conn:
        rows = await conn.fetch("""
            SELECT team_id, district, current_stars, current_percent
            FROM district_scores
            WHERE match_id = $1
        """, match_id)

    # Build lookup: (team_id, district) -> (stars, percent)
    scores = {}
    for r in rows:
        scores[(r['team_id'], r['district'])] = (r['current_stars'], r['current_percent'])

    # Team1 = match team1_id, Team2 = team2_id
    # We need team ids — caller provides names, so fetch from match
    async with pool.acquire() as conn:
        match = await conn.fetchrow(
            "SELECT team1_id, team2_id FROM matches WHERE id = $1",
            match_id
        )
    t1_id, t2_id = match['team1_id'], match['team2_id']

    # Column widths — longest district name is "Builder's Workshop" (18 chars)
    DIST_COL = 20
    TEAM_COL = 13  # "12⭐ 100%" fits

    def fmt_cell(district: int, team_id: int) -> str:
        if (team_id, district) in scores:
            stars, percent = scores[(team_id, district)]
            return f"{stars}⭐ {percent}%"
        return "0⭐ 0%"

    lines = []
    # Header
    t1_short = team1_name[:10]
    t2_short = team2_name[:10]
    header = f"{'District':<{DIST_COL}} {t1_short:<{TEAM_COL}} {t2_short:<{TEAM_COL}}"
    lines.append(header)
    lines.append("-" * (DIST_COL + TEAM_COL * 2 + 2))

    # District rows
    total1_stars = total1_pct = total2_stars = total2_pct = 0
    for d in DISTRICT_ORDER:
        name = DISTRICT_NAMES[d]
        c1 = fmt_cell(d, t1_id)
        c2 = fmt_cell(d, t2_id)

        # Parse back for totals
        try:
            s1, p1 = c1.replace("⭐", " ").split()
            s2, p2 = c2.replace("⭐", " ").split()
            total1_stars += int(s1)
            total1_pct += int(p1.rstrip("%"))
            total2_stars += int(s2)
            total2_pct += int(p2.rstrip("%"))
        except (ValueError, AttributeError):
            pass

        lines.append(f"{name:<{DIST_COL}} {c1:<{TEAM_COL}} {c2:<{TEAM_COL}}")

    lines.append("-" * (DIST_COL + TEAM_COL * 2 + 2))
    lines.append(f"{'Total':<{DIST_COL}} {total1_stars}⭐ {total1_pct}%{'':<{TEAM_COL - 8}} {total2_stars}⭐ {total2_pct}%")

    return "\n".join(lines)


async def post_initial_scoreboard(
    channel: discord.TextChannel,
    match_id: int,
    team1_name: str,
    team2_name: str,
    tournament_name: str = ""
) -> int | None:
    """
    Post the initial scoreboard (all 0⭐ 0%) in the results channel.
    Returns the message ID for later edits, or None on failure.
    """
    try:
        # Initialize district_scores rows at 0 if not present
        pool = get_pool()
        async with pool.acquire() as conn:
            match = await conn.fetchrow(
                "SELECT team1_id, team2_id FROM matches WHERE id = $1",
                match_id
            )
            for team_id in (match['team1_id'], match['team2_id']):
                for d in DISTRICT_ORDER:
                    await conn.execute("""
                        INSERT INTO district_scores (match_id, team_id, district, current_stars, current_percent, attack2_done)
                        VALUES ($1, $2, $3, 0, 0, FALSE)
                        ON CONFLICT DO NOTHING
                    """, match_id, team_id, d)

        text = await build_scoreboard_text(match_id, team1_name, team2_name)

        embed = discord.Embed(
            title=f"⚔️ {to_sans_serif_bold(team1_name)} vs {to_sans_serif_bold(team2_name)}",
            description=f"```\n{text}\n```",
            color=discord.Color.blurple()
        )
        embed.add_field(name="Match ID", value=f"#{match_id}", inline=True)
        if tournament_name:
            embed.add_field(name="Tournament", value=tournament_name, inline=True)

        msg = await channel.send(embed=embed)
        return msg.id

    except Exception as e:
        log.error(f"❌ Failed to post initial scoreboard: {e}")
        return None


async def refresh_scoreboard_message(
    bot,
    channel_id: int,
    message_id: int,
    match_id: int,
    team1_name: str,
    team2_name: str
) -> bool:
    """
    Re-fetch scores and edit the scoreboard message in place.
    Call this after each 2nd attack on a district.
    """
    try:
        channel = bot.get_channel(channel_id)
        if not channel:
            return False
        msg = await channel.fetch_message(message_id)
        if not msg:
            return False

        text = await build_scoreboard_text(match_id, team1_name, team2_name)

        embed = msg.embeds[0] if msg.embeds else discord.Embed()
        embed.description = f"```\n{text}\n```"
        await msg.edit(embed=embed)
        return True

    except Exception as e:
        log.error(f"❌ Failed to refresh scoreboard: {e}")
        return False
