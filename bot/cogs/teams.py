"""
Team Management Cog

Handles team creation, management, roster updates, and approvals.
Tournament admin commands.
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
    team_name_autocomplete,
)
from bot.utils.discord_helpers import fetch_player_link
from bot.utils.text_formatting import to_sans_serif_bold, to_bold_serif
from bot.services.cloudinary_service import upload_image_to_cloudinary
import aiohttp
import tempfile
import os

log = logging.getLogger(__name__)


class ApproveTeamView(discord.ui.View):
    """Button view for approving teams."""
    
    def __init__(self, bot: commands.Bot, team_id: int, tournament_id: int, guild: discord.Guild):
        super().__init__(timeout=None)
        self.bot = bot
        self.team_id = team_id
        self.tournament_id = tournament_id
        self.guild = guild
    
    @discord.ui.button(label="✅ Approve Team", style=discord.ButtonStyle.green)
    async def approve_button(self, interaction: discord.Interaction, button: discord.ui.Button):
        """Approve team, create channel and roles, assign to members."""
        
        await interaction.response.defer(ephemeral=True)
        
        try:
            pool = get_pool()
            
            # Permission check: tournament admin or super admin only
            is_admin = await is_tournament_admin(interaction.user.id, self.tournament_id) or await is_super_admin(interaction.user.id)
            if not is_admin:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Permission Denied",
                        description="Only tournament admins can approve teams.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            # Get team info
            async with pool.acquire() as conn:
                team = await conn.fetchrow(
                    "SELECT name, is_approved, logo_url FROM teams WHERE id = $1",
                    self.team_id
                )
                
                if not team:
                    await interaction.followup.send("❌ Team not found", ephemeral=True)
                    return
                
                if team['is_approved']:
                    await interaction.followup.send("⚠️ Team is already approved", ephemeral=True)
                    return
            
            # Get tournament info
            tournament_data = await get_pool().fetchrow(
                "SELECT initials, name FROM tournaments WHERE id = $1",
                self.tournament_id
            )
            
            # Approve team
            async with pool.acquire() as conn:
                await conn.execute(
                    "UPDATE teams SET is_approved = TRUE WHERE id = $1",
                    self.team_id
                )
            
            # Get settings (category, participant role)
            settings = await pool.fetchrow(
                "SELECT teams_category_id, participant_role_id, admin_role_id FROM tournament_settings WHERE tournament_id = $1",
                self.tournament_id
            )
            
            # Fetch roster user IDs
            async with pool.acquire() as conn:
                roster_ids = await conn.fetch(
                    "SELECT user_id FROM team_members WHERE team_id = $1",
                    self.team_id
                )
            member_ids = [r['user_id'] for r in roster_ids]
            
            # Create team role: {initials}-team-{name}
            team_role = None
            try:
                raw_role_name = f"{tournament_data['initials']}-team-{team['name'].replace(' ', '-')}"[:100]
                team_role = await self.guild.create_role(
                    name=raw_role_name,
                    color=discord.Color.blurple(),
                    reason=f"Team role for {team['name']}"
                )
                async with pool.acquire() as conn:
                    await conn.execute(
                        "UPDATE teams SET role_id = $1 WHERE id = $2",
                        team_role.id, self.team_id
                    )
            except Exception as e:
                log.warning(f"Could not create team role: {e}")
            
            # Assign roles to all team members: team role + participant role
            participant_role = None
            if settings and settings['participant_role_id']:
                participant_role = self.guild.get_role(settings['participant_role_id'])
            
            for uid in member_ids:
                member = self.guild.get_member(uid)
                if not member:
                    continue
                try:
                    if team_role:
                        await member.add_roles(team_role, reason=f"Team member of {team['name']}")
                    if participant_role:
                        await member.add_roles(participant_role, reason=f"Participant of {tournament_data['name']}")
                except Exception as e:
                    log.warning(f"Could not assign roles to {uid}: {e}")
            
            # Create team channel
            team_channel = None
            if settings and settings['teams_category_id']:
                teams_category = self.bot.get_channel(settings['teams_category_id'])
                
                if teams_category:
                    # Create team channel: {team-name}-{initials} in bold serif
                    raw_name = f"{team['name'].replace(' ', '-')}-{tournament_data['initials']}"
                    team_channel_name = to_bold_serif(raw_name)
                    if len(team_channel_name) > 100:
                        team_channel_name = team_channel_name[:100]
                    
                    overwrites = {
                        self.guild.default_role: discord.PermissionOverwrite(view_channel=False),
                    }
                    if team_role:
                        overwrites[team_role] = discord.PermissionOverwrite(view_channel=True, send_messages=True)
                    
                    # Give tournament admins access to team channels
                    if settings.get('admin_role_id'):
                        admin_role = self.guild.get_role(settings['admin_role_id'])
                        if admin_role:
                            overwrites[admin_role] = discord.PermissionOverwrite(view_channel=True, send_messages=True, manage_messages=True)
                    
                    team_channel = await self.guild.create_text_channel(
                        name=team_channel_name,
                        category=teams_category,
                        overwrites=overwrites,
                        reason=f"Team channel for {team['name']}"
                    )
                    
                    # Store the team channel ID for announcements
                    async with pool.acquire() as conn:
                        await conn.execute(
                            "UPDATE teams SET channel_id = $1 WHERE id = $2",
                            team_channel.id, self.team_id
                        )
                        
                        # Get custom team channel message from settings
                        settings = await conn.fetchrow(
                            "SELECT team_channel_message FROM tournament_settings WHERE tournament_id = $1",
                            self.tournament_id
                        )
                    
                    formatted_team_name = to_sans_serif_bold(team['name'])
                    team_message = settings['team_channel_message'] if settings and settings['team_channel_message'] else "Welcome to the tournament!"
                    
                    # Replace {team_name} placeholder in message
                    team_message = team_message.replace("{team_name}", team['name'])
                    
                    embed = discord.Embed(
                        title=f"👋 Welcome {formatted_team_name}!",
                        description=team_message,
                        color=discord.Color.green()
                    )
                    
                    # Ping team role outside embed
                    ping_content = f"<@&{team_role.id}>" if team_role else ""
                    await team_channel.send(content=ping_content, embed=embed)
                    
                    log.info(f"✅ Approved team {team['name']} and created channel")
            
            await interaction.followup.send(f"✅ Team **{team['name']}** approved, channel and roles assigned!", ephemeral=True)
            
            # Update the original message to remove button
            if interaction.message:
                await interaction.message.edit(view=None)
        
        except Exception as e:
            log.error(f"❌ Error approving team: {e}")
            await interaction.followup.send(f"❌ Error: {str(e)}", ephemeral=True)


# ═════════════════════════════════════════════════════════════════════════════
# Team Announcement Helpers
# ═════════════════════════════════════════════════════════════════════════════

async def announce_team(bot, guild, tournament_id: int, team_id: int) -> bool:
    """
    Post the team announcement in the teams channel (updates category).
    Shows team name, roster, logo, and team channel link.
    Returns True on success.
    """
    from bot.utils.text_formatting import to_sans_serif_bold
    
    pool = get_pool()
    
    async with pool.acquire() as conn:
        team = await conn.fetchrow(
            "SELECT name, logo_url, channel_id FROM teams WHERE id = $1",
            team_id
        )
        tournament = await conn.fetchrow(
            "SELECT name FROM tournaments WHERE id = $1",
            tournament_id
        )
        settings = await conn.fetchrow(
            "SELECT teams_channel_id FROM tournament_settings WHERE tournament_id = $1",
            tournament_id
        )
        roster = await conn.fetch(
            """
            SELECT tm.user_id, tm.role
            FROM team_members tm
            WHERE tm.team_id = $1
            ORDER BY CASE tm.role
                WHEN 'leader' THEN 1
                WHEN 'sudo' THEN 2
                ELSE 3
            END, tm.user_id ASC
            """,
            team_id
        )
    
    if not team or not settings or not settings['teams_channel_id']:
        return False
    
    announce_channel = bot.get_channel(settings['teams_channel_id'])
    if not announce_channel:
        return False
    
    # Build roster with links (like admin log)
    roster_text = ""
    for r in roster:
        from bot.utils.discord_helpers import fetch_player_link
        player_link = await fetch_player_link(bot, r['user_id'], guild)
        role_icon = "👑" if r['role'] == 'leader' else "👤"
        roster_text += f"{role_icon} {player_link}\n"
    
    announce_embed = discord.Embed(
        title=f"📣 Team: {to_sans_serif_bold(team['name'])}",
        description=f"**{team['name']}** is competing in {tournament['name']}!",
        color=discord.Color.green()
    )
    announce_embed.add_field(name="Roster", value=roster_text or "No members", inline=False)
    if team['logo_url']:
        announce_embed.set_image(url=team['logo_url'])
    
    try:
        await announce_channel.send(embed=announce_embed)
        return True
    except Exception as e:
        log.error(f"❌ Failed to announce team {team['name']}: {e}")
        return False


class AnnounceTeamView(discord.ui.View):
    """Button on the logo embed (admin-images) to announce the team."""
    
    def __init__(self, bot: commands.Bot, tournament_id: int, team_id: int):
        super().__init__(timeout=None)
        self.bot = bot
        self.tournament_id = tournament_id
        self.team_id = team_id
    
    @discord.ui.button(label="📣 Announce Team", style=discord.ButtonStyle.green)
    async def announce_button(self, interaction: discord.Interaction, button: discord.ui.Button):
        await interaction.response.defer(ephemeral=True)
        
        # Permission check: tournament admin or super admin only
        is_admin = await is_tournament_admin(interaction.user.id, self.tournament_id) or await is_super_admin(interaction.user.id)
        if not is_admin:
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Permission Denied",
                    description="Only tournament admins can announce teams.",
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
            return
        
        success = await announce_team(self.bot, interaction.guild, self.tournament_id, self.team_id)
        
        if success:
            await interaction.followup.send("✅ Team announced in the teams channel!", ephemeral=True)
            if interaction.message:
                await interaction.message.edit(view=None)
        else:
            await interaction.followup.send(
                "❌ Could not announce — teams channel not found for this tournament.",
                ephemeral=True
            )


class TeamCog(commands.Cog):
    """Team management commands for tournament admins."""
    
    def __init__(self, bot: commands.Bot):
        self.bot = bot
    
    # ═════════════════════════════════════════════════════════════════════════
    # /team-update-announcement
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="team-update-announcement", description="Update team announcement in teams channel")
    @app_commands.describe(
        message_id="Message ID of the team announcement to update",
        team_name="Team name (to fetch latest details)",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    @app_commands.autocomplete(team_name=team_name_autocomplete)
    async def team_update_announcement(
        self,
        interaction: discord.Interaction,
        message_id: str,
        team_name: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        """Update a team announcement with latest details and logo."""
        
        await interaction.response.defer(ephemeral=empirical)
        
        try:
            # Get tournament
            if tournament:
                tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            else:
                tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            
            tournament_id = tournament_data['id']
            
            # Check permission: tournament admin only
            is_admin = await is_tournament_admin(interaction.user.id, tournament_id) or await is_super_admin(interaction.user.id)
            if not is_admin:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Permission Denied",
                        description="Only tournament admins can update announcements.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            pool = get_pool()
            
            async with pool.acquire() as conn:
                team = await conn.fetchrow(
                    "SELECT id, name, logo_url FROM teams WHERE name = $1 AND tournament_id = $2",
                    team_name, tournament_id
                )
                
                if not team:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Team Not Found",
                            description=f"Team '{team_name}' not found.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
                
                # Get team roster - sorted by role (leader first, then sudo, then member)
                roster = await conn.fetch(
                    """
                    SELECT tm.user_id, tm.role
                    FROM team_members tm
                    WHERE tm.team_id = $1
                    ORDER BY CASE tm.role
                        WHEN 'leader' THEN 1
                        WHEN 'sudo' THEN 2
                        ELSE 3
                    END, tm.user_id ASC
                    """,
                    team['id']
                )
                
                settings = await conn.fetchrow(
                    "SELECT teams_channel_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            
            if not settings or not settings['teams_channel_id']:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Error",
                        description="Teams channel not configured for this tournament.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            # Get the message
            teams_channel = self.bot.get_channel(settings['teams_channel_id'])
            if not teams_channel:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Error",
                        description="Teams channel not found.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            try:
                msg = await teams_channel.fetch_message(int(message_id))
            except (ValueError, discord.NotFound):
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Message Not Found",
                        description=f"Could not find message with ID `{message_id}` in teams channel.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            # Build updated roster with links (like admin log)
            roster_text = ""
            for r in roster:
                from bot.utils.discord_helpers import fetch_player_link
                player_link = await fetch_player_link(self.bot, r['user_id'], interaction.guild)
                role_icon = "👑" if r['role'] == 'leader' else "👤"
                roster_text += f"{role_icon} {player_link}\n"
            
            # Create updated embed
            from bot.utils.text_formatting import to_sans_serif_bold
            updated_embed = discord.Embed(
                title=f"📣 Team: {to_sans_serif_bold(team['name'])}",
                description=f"**{team['name']}** is competing in {tournament_data['name']}!",
                color=discord.Color.green()
            )
            updated_embed.add_field(name="Roster", value=roster_text or "No members", inline=False)
            if team['logo_url']:
                updated_embed.set_image(url=team['logo_url'])
            
            # Edit the message
            await msg.edit(embed=updated_embed)
            
            await interaction.followup.send(
                embed=discord.Embed(
                    title="✅ Announcement Updated",
                    description=f"Team announcement for **{team['name']}** has been updated with latest roster and logo!",
                    color=discord.Color.green()
                ),
                ephemeral=True
            )
            
        except Exception as e:
            log.error(f"❌ Error updating announcement: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /team-create
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="team-create", description="Create a new team for registration")
    @app_commands.describe(
        name="Team name",
        leader="Team leader (Discord user)",
        member1="Team member 1 (optional)",
        member2="Team member 2 (optional)",
        member3="Team member 3 (optional)",
        member4="Team member 4 (optional)",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    async def team_create(
        self,
        interaction: discord.Interaction,
        name: str,
        leader: discord.User,
        member1: Optional[discord.User] = None,
        member2: Optional[discord.User] = None,
        member3: Optional[discord.User] = None,
        member4: Optional[discord.User] = None,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        """Create a new team for a tournament."""
        
        await interaction.response.defer(ephemeral=empirical)
        
        try:
            # Get tournament
            if tournament:
                tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            else:
                tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            
            tournament_id = tournament_data['id']
            
        
            pool = get_pool()
            
            # Build member list from provided optional members
            optional_members = [m for m in [member1, member2, member3, member4] if m is not None]
            all_members = [leader] + optional_members
            member_ids = [m.id for m in all_members]
            team_size = len(all_members)
            
            # Check for duplicate members
            if len(member_ids) != len(set(member_ids)):
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Duplicate Members",
                        description="The same user cannot appear more than once in the roster.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            # Get tournament min/max settings
            async with pool.acquire() as conn:
                ts = await conn.fetchrow(
                    "SELECT min_team_members, max_team_members FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            
            min_req = ts['min_team_members'] if ts and ts['min_team_members'] is not None else 1
            max_req = ts['max_team_members'] if ts and ts['max_team_members'] is not None else 100
            
            # Validate team size against tournament config
            if team_size < min_req or team_size > max_req:
                if min_req == max_req:
                    size_msg = f"This tournament requires exactly **{min_req}** members per team. You provided **{team_size}**."
                else:
                    size_msg = f"This tournament requires between **{min_req}** and **{max_req}** members per team. You provided **{team_size}**."
                
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Invalid Team Size",
                        description=size_msg,
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            # Check if any member is already in another team in this tournament
            async with pool.acquire() as conn:
                for m in all_members:
                    existing_team = await conn.fetchval(
                        """
                        SELECT t.name FROM teams t
                        JOIN team_members tm ON t.id = tm.team_id
                        WHERE t.tournament_id = $1 AND tm.user_id = $2
                        """,
                        tournament_id, m.id
                    )
                    if existing_team:
                        await interaction.followup.send(
                            embed=discord.Embed(
                                title="❌ Member Already Registered",
                                description=f"{m.mention} is already in team **{existing_team}** in this tournament.",
                                color=discord.Color.red()
                            ),
                            ephemeral=True
                        )
                        return
            
            # Check if team name already exists in this tournament
            async with pool.acquire() as conn:
                existing = await conn.fetchval(
                    "SELECT id FROM teams WHERE name = $1 AND tournament_id = $2",
                    name, tournament_id
                )
                if existing:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Team Already Exists",
                            description=f"A team named **{name}** already exists in this tournament.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
                
                # Create team
                team_id = await conn.fetchval(
                    """
                    INSERT INTO teams (name, tournament_id, is_approved)
                    VALUES ($1, $2, FALSE)
                    RETURNING id
                    """,
                    name, tournament_id
                )
                log.info(f"✅ Created team: {name} (ID: {team_id}) for tournament {tournament_data['name']}")
            
            # Insert roster members
            async with pool.acquire() as conn:
                await conn.execute(
                    "INSERT INTO team_members (team_id, user_id, role) VALUES ($1, $2, 'leader')",
                    team_id, leader.id
                )
                for m in optional_members:
                    await conn.execute(
                        "INSERT INTO team_members (team_id, user_id, role) VALUES ($1, $2, 'member')",
                        team_id, m.id
                    )
            
            # Build roster text for embeds
            leader_link = await fetch_player_link(self.bot, leader.id, interaction.guild)
            roster_text = f"👑 Leader: {leader_link}\n"
            for i, m in enumerate(optional_members, 1):
                m_link = await fetch_player_link(self.bot, m.id, interaction.guild)
                roster_text += f"👤 Member {i}: {m_link}\n"
            
            # Post to admin-log with approve button
            async with pool.acquire() as conn:
                log_settings = await conn.fetchrow(
                    "SELECT admin_log_channel_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            
            if log_settings and log_settings['admin_log_channel_id']:
                channel = self.bot.get_channel(log_settings['admin_log_channel_id'])
                if channel:
                    log_embed = discord.Embed(
                        title=f"🆕 New Team: {to_sans_serif_bold(name)}",
                        color=discord.Color.blue()
                    )
                    log_embed.add_field(name="Team ID", value=str(team_id), inline=True)
                    log_embed.add_field(name="Size", value=str(team_size), inline=True)
                    log_embed.add_field(name="Roster", value=roster_text, inline=False)
                    log_embed.add_field(name="Status", value="⏳ Pending Approval", inline=False)
                    creator_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                    log_embed.add_field(name="Created By", value=creator_link, inline=False)
                    
                    view = ApproveTeamView(self.bot, team_id, tournament_id, interaction.guild)
                    try:
                        await channel.send(embed=log_embed, view=view)
                    except Exception as e:
                        log.warning(f"Could not post to admin-log: {e}")
            
            # Response embed
            embed = discord.Embed(
                title="✅ Team Created",
                description=f"Team **{to_sans_serif_bold(name)}** has been created and is pending approval.",
                color=discord.Color.green()
            )
            embed.add_field(name="Team Name", value=to_sans_serif_bold(name), inline=True)
            embed.add_field(name="Team ID", value=str(team_id), inline=True)
            embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
            embed.add_field(name="Members", value=str(team_size), inline=True)
            embed.add_field(name="Roster", value=roster_text, inline=False)
            
            if not empirical:
                creator_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Created By", value=creator_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error creating team: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /team-list
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="team-list", description="List all teams in tournament")
    @app_commands.describe(
        tournament="Tournament name or initials (defaults to active)",
        status="Filter by status (all/pending/approved)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    @app_commands.choices(status=[
        app_commands.Choice(name="all", value="all"),
        app_commands.Choice(name="pending", value="pending"),
        app_commands.Choice(name="approved", value="approved"),
    ])
    async def team_list(
        self,
        interaction: discord.Interaction,
        tournament: Optional[str] = None,
        status: Optional[str] = "all",
        empirical: Optional[bool] = True
    ):
        """List teams in a tournament."""
        
        await interaction.response.defer(ephemeral=empirical)
        
        try:
            # Get tournament
            if tournament:
                tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            else:
                tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            
            tournament_id = tournament_data['id']
            
            pool = get_pool()
            
            # Get teams
            if status == "all":
                async with pool.acquire() as conn:
                    teams = await conn.fetch(
                        "SELECT id, name, is_approved FROM teams WHERE tournament_id = $1 ORDER BY name",
                        tournament_id
                    )
            elif status == "pending":
                async with pool.acquire() as conn:
                    teams = await conn.fetch(
                        "SELECT id, name, is_approved FROM teams WHERE tournament_id = $1 AND is_approved = FALSE ORDER BY name",
                        tournament_id
                    )
            else:  # approved
                async with pool.acquire() as conn:
                    teams = await conn.fetch(
                        "SELECT id, name, is_approved FROM teams WHERE tournament_id = $1 AND is_approved = TRUE ORDER BY name",
                        tournament_id
                    )
            
            if not teams:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="📋 Teams",
                        description=f"No teams found in {tournament_data['name']}.",
                        color=discord.Color.blurple()
                    ),
                    ephemeral=True
                )
                return
            
            embed = discord.Embed(
                title=f"🏆 Teams in {tournament_data['name']}",
                description=f"Total: {len(teams)} team(s)",
                color=discord.Color.blurple()
            )
            
            for team in teams:
                status_emoji = "✅" if team['is_approved'] else "⏳"
                embed.add_field(
                    name=f"{status_emoji} {team['name']}",
                    value=f"ID: {team['id']}",
                    inline=False
                )
            
            if not empirical:
                requester_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Requested By", value=requester_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error listing teams: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /team-approve
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="team-approve", description="Approve a team (Tournament Admin only)")
    @app_commands.describe(
        team_name="Team name",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    @app_commands.autocomplete(team_name=team_name_autocomplete)
    async def team_approve(
        self,
        interaction: discord.Interaction,
        team_name: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        """Approve a team for participation."""
        
        await interaction.response.defer(ephemeral=empirical)
        
        try:
            # Get tournament
            if tournament:
                tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            else:
                tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            
            tournament_id = tournament_data['id']
            
            # Check if user is tournament admin or super admin
            is_admin = await is_tournament_admin(interaction.user.id, tournament_id) or await is_super_admin(interaction.user.id)
            if not is_admin:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Permission Denied",
                        description="Only tournament admins can approve teams.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            pool = get_pool()
            
            async with pool.acquire() as conn:
                team = await conn.fetchrow(
                    "SELECT id, name, is_approved FROM teams WHERE name = $1 AND tournament_id = $2",
                    team_name, tournament_id
                )
                
                if not team:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Team Not Found",
                            description=f"Team '{team_name}' not found in this tournament.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
                
                if team['is_approved']:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="⚠️ Already Approved",
                            description=f"Team '{team_name}' is already approved.",
                            color=discord.Color.orange()
                        ),
                        ephemeral=True
                    )
                    return
                
                # Approve team
                await conn.execute(
                    "UPDATE teams SET is_approved = TRUE WHERE id = $1",
                    team['id']
                )
                
                log.info(f"✅ Approved team: {team_name} (ID: {team['id']})")
            
            # Get tournament info
            tournament_info = await pool.fetchrow(
                "SELECT initials FROM tournaments WHERE id = $1",
                tournament_id
            )
            
            # Get teams category
            settings = await pool.fetchrow(
                "SELECT teams_category_id FROM tournament_settings WHERE tournament_id = $1",
                tournament_id
            )
            
            if settings and settings['teams_category_id']:
                teams_category = interaction.guild.get_channel(settings['teams_category_id'])
                
                if teams_category:
                    # Create team channel with format: team-{team_name}
                    # Keep original casing, replace spaces with hyphens
                    team_channel_name = f"team-{team['name'].replace(' ', '-')}"
                    
                    # Limit to Discord's 100 char limit
                    if len(team_channel_name) > 100:
                        team_channel_name = team_channel_name[:100]
                    
                    team_channel = await interaction.guild.create_text_channel(
                        name=team_channel_name,
                        category=teams_category,
                        reason=f"Team channel for {team_name}"
                    )
                    
                    # Send welcome message
                    welcome_embed = discord.Embed(
                        title=f"👋 Welcome {team_name}!",
                        description="hi",
                        color=discord.Color.green()
                    )
                    
                    await team_channel.send(embed=welcome_embed)
                    
                    log.info(f"✅ Created team channel: {team_channel_name}")
            
            embed = discord.Embed(
                title="✅ Team Approved",
                description=f"Team **{team_name}** has been approved!",
                color=discord.Color.green()
            )
            embed.add_field(name="Team Name", value=team_name, inline=True)
            embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
            embed.add_field(name="Status", value="Approved ✅", inline=True)
            
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Approved By", value=admin_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error approving team: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /team-info
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="team-info", description="Get team details")
    @app_commands.describe(
        team_name="Team name",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    @app_commands.autocomplete(team_name=team_name_autocomplete)
    async def team_info(
        self,
        interaction: discord.Interaction,
        team_name: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        """Get detailed information about a team with player names and recent matches."""
        
        await interaction.response.defer(ephemeral=empirical)
        
        try:
            # Get tournament
            if tournament:
                tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            else:
                tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            
            tournament_id = tournament_data['id']
            
            pool = get_pool()
            
            async with pool.acquire() as conn:
                team = await conn.fetchrow(
                    "SELECT id, name, logo_url FROM teams WHERE name = $1 AND tournament_id = $2",
                    team_name, tournament_id
                )
                
                if not team:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Team Not Found",
                            description=f"Team '{team_name}' not found.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
                
                team_id = team['id']
                
                # Get all team members
                members = await conn.fetch(
                    "SELECT user_id FROM team_members WHERE team_id = $1 ORDER BY user_id",
                    team_id
                )
                
                # Get recent matches (up to 3, any status)
                matches = await conn.fetch(
                    """SELECT id, team1_id, team2_id, status, scheduled_time 
                       FROM matches 
                       WHERE tournament_id = $1 
                       AND (team1_id = $2 OR team2_id = $2)
                       AND status IN ('pending', 'scheduled', 'active', 'completed')
                       ORDER BY id DESC 
                       LIMIT 3""",
                    tournament_id, team_id
                )
            
            # Build embed with top-left info
            embed = discord.Embed(
                title=f"{tournament_data['name']} • {team['name']}",
                color=discord.Color.gold()
            )
            
            # Add team logo if available
            if team['logo_url']:
                embed.set_thumbnail(url=team['logo_url'])
            
            # Add player names as main content
            if members:
                player_names = []
                for m in members:
                    try:
                        user = await self.bot.fetch_user(m['user_id'])
                        player_names.append(f"{user.name}#{user.discriminator}")
                    except:
                        player_names.append(f"<@{m['user_id']}>")
                
                embed.add_field(
                    name="🎮 Players",
                    value="\n".join(player_names),
                    inline=False
                )
            else:
                embed.add_field(name="🎮 Players", value="No members yet", inline=False)
            
            # Add recent matches if any exist
            if matches:
                match_info = []
                for m in matches:
                    opponent_id = m['team2_id'] if m['team1_id'] == team_id else m['team1_id']
                    async with pool.acquire() as conn:
                        opponent = await conn.fetchval(
                            "SELECT name FROM teams WHERE id = $1",
                            opponent_id
                        )
                    
                    status_emoji = {
                        'pending': '⏳',
                        'scheduled': '📅',
                        'active': '🔥',
                        'completed': '✅'
                    }.get(m['status'], '❓')
                    
                    match_info.append(f"{status_emoji} #{m['id']} vs {opponent}")
                
                embed.add_field(
                    name="⚔️ Recent Matches",
                    value="\n".join(match_info),
                    inline=False
                )
            
            if not empirical:
                requester_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Requested By", value=requester_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error getting team info: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /team-roster-add
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="team-roster-add", description="Add member to team roster")
    @app_commands.describe(
        team_name="Team name",
        user="User to add",
        role="Member role (leader/sudo/member)",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    @app_commands.autocomplete(team_name=team_name_autocomplete)
    @app_commands.choices(role=[
        app_commands.Choice(name="leader", value="leader"),
        app_commands.Choice(name="sudo", value="sudo"),
        app_commands.Choice(name="member", value="member"),
    ])
    async def team_roster_add(
        self,
        interaction: discord.Interaction,
        team_name: str,
        user: discord.User,
        role: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        """Add a member to a team roster. Only team leader or tournament admin can add."""
        
        await interaction.response.defer(ephemeral=empirical)
        
        try:
            # Get tournament
            if tournament:
                tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            else:
                tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            
            tournament_id = tournament_data['id']
            
            pool = get_pool()
            
            async with pool.acquire() as conn:
                team = await conn.fetchrow(
                    "SELECT id FROM teams WHERE name = $1 AND tournament_id = $2",
                    team_name, tournament_id
                )
                
                if not team:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Team Not Found",
                            description=f"Team '{team_name}' not found.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
                
                team_id = team['id']
                
                # Check permissions: only team leader or tournament admin
                is_team_leader = await conn.fetchval(
                    "SELECT EXISTS(SELECT 1 FROM team_members WHERE team_id = $1 AND user_id = $2 AND role IN ('leader', 'sudo'))",
                    team_id, interaction.user.id
                )
                is_admin = await is_tournament_admin(interaction.user.id, tournament_id) or await is_super_admin(interaction.user.id)
                
                if not (is_team_leader or is_admin):
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Permission Denied",
                            description=f"Only the team leader or tournament admin can add members to **{team_name}**.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
                
                # Check if member already exists
                existing = await conn.fetchval(
                    "SELECT id FROM team_members WHERE team_id = $1 AND user_id = $2",
                    team_id, user.id
                )
                
                if existing:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="⚠️ Already Member",
                            description=f"{user.mention} is already a member of this team.",
                            color=discord.Color.orange()
                        ),
                        ephemeral=True
                    )
                    return
                
                # Add member
                await conn.execute(
                    """
                    INSERT INTO team_members (team_id, user_id, role)
                    VALUES ($1, $2, $3)
                    """,
                    team_id, user.id, role
                )
                
                log.info(f"✅ Added {user.name} to team {team_name} as {role}")
                
                # Get team role and participant role
                team_data = await conn.fetchrow(
                    "SELECT role_id, is_approved FROM teams WHERE id = $1",
                    team_id
                )
                
                settings = await conn.fetchrow(
                    "SELECT participant_role_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            
            # Assign Discord roles if team is approved
            if team_data and team_data['is_approved']:
                member = interaction.guild.get_member(user.id)
                if member:
                    try:
                        # Add team role
                        if team_data['role_id']:
                            team_role = interaction.guild.get_role(team_data['role_id'])
                            if team_role:
                                await member.add_roles(team_role, reason=f"Added to team {team_name}")
                        
                        # Add participant role
                        if settings and settings['participant_role_id']:
                            participant_role = interaction.guild.get_role(settings['participant_role_id'])
                            if participant_role:
                                await member.add_roles(participant_role, reason=f"Participant in {tournament_data['name']}")
                    except Exception as e:
                        log.warning(f"Could not assign roles to {user.name}: {e}")
            
            embed = discord.Embed(
                title="✅ Member Added",
                description=f"{user.mention} has been added to **{team_name}**!",
                color=discord.Color.green()
            )
            embed.add_field(name="Team", value=team_name, inline=True)
            embed.add_field(name="Member", value=user.mention, inline=True)
            embed.add_field(name="Role", value=role.capitalize(), inline=True)
            
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Added By", value=admin_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
            # Admin log
            async with pool.acquire() as conn:
                log_settings = await conn.fetchrow(
                    "SELECT admin_log_channel_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            
            if log_settings and log_settings['admin_log_channel_id']:
                log_channel = self.bot.get_channel(log_settings['admin_log_channel_id'])
                if log_channel:
                    action_by_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                    log_embed = discord.Embed(
                        title=f"👤 Member Added: {team_name}",
                        color=discord.Color.blue()
                    )
                    log_embed.add_field(name="Team", value=team_name, inline=True)
                    log_embed.add_field(name="Member", value=f"{user.name}#{user.discriminator}", inline=True)
                    log_embed.add_field(name="Role", value=role.capitalize(), inline=True)
                    log_embed.add_field(name="Added By", value=action_by_link, inline=False)
                    try:
                        await log_channel.send(embed=log_embed)
                    except Exception as e:
                        log.warning(f"Could not post to admin-log: {e}")
            
        except Exception as e:
            log.error(f"❌ Error adding roster member: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /team-roster-remove
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="team-roster-remove", description="Remove member from team roster")
    @app_commands.describe(
        team_name="Team name",
        user="User to remove",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    @app_commands.autocomplete(team_name=team_name_autocomplete)
    async def team_roster_remove(
        self,
        interaction: discord.Interaction,
        team_name: str,
        user: discord.User,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        """Remove a member from a team roster. Only team leader or tournament admin can remove."""
        
        await interaction.response.defer(ephemeral=empirical)
        
        try:
            # Get tournament
            if tournament:
                tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            else:
                tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            
            tournament_id = tournament_data['id']
            
            pool = get_pool()
            
            async with pool.acquire() as conn:
                team = await conn.fetchrow(
                    "SELECT id FROM teams WHERE name = $1 AND tournament_id = $2",
                    team_name, tournament_id
                )
                
                if not team:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Team Not Found",
                            description=f"Team '{team_name}' not found.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
                
                team_id = team['id']
                
                # Check permissions: only team leader or tournament admin
                is_team_leader = await conn.fetchval(
                    "SELECT EXISTS(SELECT 1 FROM team_members WHERE team_id = $1 AND user_id = $2 AND role IN ('leader', 'sudo'))",
                    team_id, interaction.user.id
                )
                is_admin = await is_tournament_admin(interaction.user.id, tournament_id) or await is_super_admin(interaction.user.id)
                
                if not (is_team_leader or is_admin):
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Permission Denied",
                            description=f"Only the team leader or tournament admin can remove members from **{team_name}**.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
                
                # Remove member
                result = await conn.execute(
                    "DELETE FROM team_members WHERE team_id = $1 AND user_id = $2",
                    team_id, user.id
                )
                
                log.info(f"✅ Removed {user.name} from team {team_name}")
            
            embed = discord.Embed(
                title="✅ Member Removed",
                description=f"{user.mention} has been removed from **{team_name}**!",
                color=discord.Color.green()
            )
            embed.add_field(name="Team", value=team_name, inline=True)
            embed.add_field(name="Removed Member", value=user.mention, inline=True)
            
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Removed By", value=admin_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
            # Admin log
            async with pool.acquire() as conn:
                log_settings = await conn.fetchrow(
                    "SELECT admin_log_channel_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            
            if log_settings and log_settings['admin_log_channel_id']:
                log_channel = self.bot.get_channel(log_settings['admin_log_channel_id'])
                if log_channel:
                    action_by_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                    log_embed = discord.Embed(
                        title=f"🗑️ Member Removed: {team_name}",
                        color=discord.Color.orange()
                    )
                    log_embed.add_field(name="Team", value=team_name, inline=True)
                    log_embed.add_field(name="Member", value=f"{user.name}#{user.discriminator}", inline=True)
                    log_embed.add_field(name="Removed By", value=action_by_link, inline=False)
                    try:
                        await log_channel.send(embed=log_embed)
                    except Exception as e:
                        log.warning(f"Could not post to admin-log: {e}")
            
        except Exception as e:
            log.error(f"❌ Error removing roster member: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /team-roster
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="team-roster", description="View team roster")
    @app_commands.describe(
        team_name="Team name",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    @app_commands.autocomplete(team_name=team_name_autocomplete)
    async def team_roster(
        self,
        interaction: discord.Interaction,
        team_name: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        """View all members of a team."""
        
        await interaction.response.defer(ephemeral=empirical)
        
        try:
            # Get tournament
            if tournament:
                tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            else:
                tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            
            tournament_id = tournament_data['id']
            
            pool = get_pool()
            
            async with pool.acquire() as conn:
                team = await conn.fetchrow(
                    "SELECT id FROM teams WHERE name = $1 AND tournament_id = $2",
                    team_name, tournament_id
                )
                
                if not team:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Team Not Found",
                            description=f"Team '{team_name}' not found.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
                
                team_id = team['id']
                
                # Get roster
                members = await conn.fetch(
                    "SELECT user_id, role FROM team_members WHERE team_id = $1 ORDER BY role DESC, user_id",
                    team_id
                )
            
            if not members:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="👥 Team Roster",
                        description=f"{team_name} has no members yet.",
                        color=discord.Color.blurple()
                    ),
                    ephemeral=True
                )
                return
            
            embed = discord.Embed(
                title=f"👥 Roster for {team_name}",
                description=f"Total: {len(members)} member(s)",
                color=discord.Color.blurple()
            )
            
            for member in members:
                member_link = await fetch_player_link(self.bot, member['user_id'], interaction.guild)
                role_emoji = {
                    "leader": "👑",
                    "sudo": "⚡",
                    "member": "👤",
                }.get(member['role'], "❓")
                
                embed.add_field(
                    name=f"{role_emoji} {member_link}",
                    value=f"Role: {member['role'].capitalize()}",
                    inline=False
                )
            
            if not empirical:
                requester_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Requested By", value=requester_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error getting team roster: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /team-logo
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="team-logo", description="Set or update a team logo (Tournament Admin only)")
    @app_commands.describe(
        team_name="Team name",
        logo="Logo image file (PNG, JPG, GIF)",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    @app_commands.autocomplete(team_name=team_name_autocomplete)
    async def team_logo(
        self,
        interaction: discord.Interaction,
        team_name: str,
        logo: discord.Attachment,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        """Set or update a team's logo. Overwrites any existing logo."""
        
        await interaction.response.defer(ephemeral=empirical)
        
        temp_path = None
        try:
            # Validate image type
            if not logo.content_type or not logo.content_type.startswith('image/'):
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Invalid File Type",
                        description="Please upload an image file (PNG, JPG, GIF).",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            # Get tournament
            if tournament:
                tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            else:
                tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            
            tournament_id = tournament_data['id']
            
            pool = get_pool()
            
            async with pool.acquire() as conn:
                team = await conn.fetchrow(
                    "SELECT id, logo_url FROM teams WHERE name = $1 AND tournament_id = $2",
                    team_name, tournament_id
                )
                
                if not team:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Team Not Found",
                            description=f"Team '{team_name}' not found.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
                
                # Check permission: team leader/sudo OR tournament admin
                member_role = await conn.fetchval(
                    "SELECT role FROM team_members WHERE team_id = $1 AND user_id = $2",
                    team['id'], interaction.user.id
                )
                is_team_lead = member_role in ('leader', 'sudo')
                is_admin = await is_tournament_admin(interaction.user.id, tournament_id) or await is_super_admin(interaction.user.id)
                
                if not is_team_lead and not is_admin:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Permission Denied",
                            description="Only the team leader/co-leader can set this team's logo, or a tournament admin can set it for them.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
            
            # Download image to temp file
            async with aiohttp.ClientSession() as session:
                async with session.get(logo.url) as resp:
                    if resp.status != 200:
                        raise Exception("Failed to download image")
                    
                    with tempfile.NamedTemporaryFile(delete=False, suffix=".png") as tmp:
                        tmp.write(await resp.read())
                        temp_path = tmp.name
            
            # Upload to Cloudinary (same public_id overwrites previous logo)
            public_id = f"team-{team['id']}-logo"
            logo_url = await upload_image_to_cloudinary(
                temp_path,
                public_id,
                folder=f"tournament-{tournament_id}"
            )
            
            # Update team in database
            async with pool.acquire() as conn:
                await conn.execute(
                    "UPDATE teams SET logo_url = $1 WHERE id = $2",
                    logo_url, team['id']
                )
            
            is_update = team['logo_url'] is not None
            action = "Updated" if is_update else "Uploaded"
            
            # Post to admin images channel
            async with pool.acquire() as conn:
                settings = await conn.fetchrow(
                    "SELECT admin_image_channel_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            
            if settings and settings['admin_image_channel_id']:
                channel = self.bot.get_channel(settings['admin_image_channel_id'])
                if channel:
                    admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                    img_embed = discord.Embed(
                        title=f"🖼️ {team_name} Logo {action}",
                        color=discord.Color.blue()
                    )
                    img_embed.add_field(name="Team", value=team_name, inline=True)
                    img_embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
                    img_embed.add_field(name="By", value=admin_link, inline=True)
                    img_embed.set_image(url=logo_url)
                    
                    announce_view = AnnounceTeamView(self.bot, tournament_id, team['id'])
                    
                    try:
                        await channel.send(embed=img_embed, view=announce_view)
                    except Exception as e:
                        log.warning(f"Could not post to admin images channel: {e}")
            
            log.info(f"✅ {action} logo for team {team_name}")
            
            embed = discord.Embed(
                title=f"✅ Logo {action}",
                description=f"Logo for **{team_name}** has been {action.lower()} to Cloudinary!",
                color=discord.Color.green()
            )
            embed.add_field(name="Team", value=team_name, inline=True)
            embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
            embed.set_image(url=logo_url)
            
            if not empirical:
                uploader_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name=f"{action} By", value=uploader_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
        
        except Exception as e:
            log.error(f"❌ Error setting logo: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
        finally:
            if temp_path and os.path.exists(temp_path):
                os.remove(temp_path)
    
    # ═════════════════════════════════════════════════════════════════════════
    # /team-announce
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="team-announce", description="Announce a team in the teams channel (Tournament Admin only)")
    @app_commands.describe(
        team_name="Team name",
        tournament="Tournament name or initials (defaults to active)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    @app_commands.autocomplete(team_name=team_name_autocomplete)
    async def team_announce(
        self,
        interaction: discord.Interaction,
        team_name: str,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        """Announce a team in the teams channel (updates category)."""
        
        await interaction.response.defer(ephemeral=empirical)
        
        try:
            if tournament:
                tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            else:
                tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            
            tournament_id = tournament_data['id']
            
            # Check admin
            is_admin = await is_tournament_admin(interaction.user.id, tournament_id) or await is_super_admin(interaction.user.id)
            if not is_admin:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Permission Denied",
                        description="Only tournament admins can announce teams.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            pool = get_pool()
            
            async with pool.acquire() as conn:
                team = await conn.fetchrow(
                    "SELECT id, is_approved FROM teams WHERE name = $1 AND tournament_id = $2",
                    team_name, tournament_id
                )
                
                if not team:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Team Not Found",
                            description=f"Team '{team_name}' not found.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
                
                if not team['is_approved']:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Team Not Approved",
                            description=f"Team '{team_name}' must be approved before announcing.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
            
            success = await announce_team(self.bot, interaction.guild, tournament_id, team['id'])
            
            if success:
                embed = discord.Embed(
                    title="✅ Team Announced",
                    description=f"**{team_name}** has been announced in the teams channel!",
                    color=discord.Color.green()
                )
                embed.add_field(name="Team", value=team_name, inline=True)
                embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
                
                if not empirical:
                    admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                    embed.add_field(name="Announced By", value=admin_link, inline=False)
                
                await interaction.followup.send(embed=embed, ephemeral=True)
            else:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Announcement Failed",
                        description="Teams channel not found for this tournament. Make sure the tournament was created with the latest setup.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
        
        except Exception as e:
            log.error(f"❌ Error announcing team: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /team-delete
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="team-delete", description="Delete a team (Tournament Admin only)")
    @app_commands.describe(
        team_name="Team name",
        tournament="Tournament name or initials (defaults to active)",
        confirm="Type 'yes' to confirm deletion",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    @app_commands.autocomplete(team_name=team_name_autocomplete)
    async def team_delete(
        self,
        interaction: discord.Interaction,
        team_name: str,
        tournament: Optional[str] = None,
        confirm: Optional[str] = "no",
        empirical: Optional[bool] = True
    ):
        """Delete a team (cascade deletes roster and matches)."""
        
        await interaction.response.defer(ephemeral=empirical)
        
        # Check if user is tournament admin or super admin
        try:
            # Get tournament
            if tournament:
                tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            else:
                tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            
            tournament_id = tournament_data['id']
            
            is_admin = await is_tournament_admin(interaction.user.id, tournament_id) or await is_super_admin(interaction.user.id)
            if not is_admin:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Permission Denied",
                        description="Only tournament admins can delete teams.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            if confirm.lower() != "yes":
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Deletion Cancelled",
                        description="To delete a team, type 'yes' as the confirm parameter.",
                        color=discord.Color.orange()
                    ),
                    ephemeral=True
                )
                return
            
            pool = get_pool()
            
            async with pool.acquire() as conn:
                team = await conn.fetchrow(
                    "SELECT id FROM teams WHERE name = $1 AND tournament_id = $2",
                    team_name, tournament_id
                )
                
                if not team:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Team Not Found",
                            description=f"Team '{team_name}' not found.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
                
                # Delete team (cascade deletes roster)
                await conn.execute(
                    "DELETE FROM teams WHERE id = $1",
                    team['id']
                )
                
                log.info(f"✅ Deleted team: {team_name}")
            
            embed = discord.Embed(
                title="✅ Team Deleted",
                description=f"Team **{team_name}** has been permanently deleted.",
                color=discord.Color.green()
            )
            embed.add_field(name="Team", value=team_name, inline=True)
            embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
            
            if not empirical:
                deleter_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Deleted By", value=deleter_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error deleting team: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )


async def setup(bot: commands.Bot):
    """Load the cog."""
    await bot.add_cog(TeamCog(bot))
    log.info("✅ TeamCog loaded")
