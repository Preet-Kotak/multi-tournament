"""
Tournament Management Cog

Handles tournament creation, configuration, and management.
Super admin only commands.
"""

import discord
from discord.ext import commands
from discord import app_commands
import logging
from typing import Optional

from bot.db import get_pool, is_super_admin
from bot.utils import (
    super_admin_only,
    get_tournament_or_raise,
    get_active_tournament_or_raise,
    admin_check_or_raise,
    tournament_name_autocomplete,
)
from bot.utils.discord_helpers import fetch_player_link
from bot.services.discord_infrastructure import create_tournament_infrastructure

log = logging.getLogger(__name__)


class TournamentCog(commands.Cog):
    """Tournament management commands for super admins."""
    
    def __init__(self, bot: commands.Bot):
        self.bot = bot
    
    # ═════════════════════════════════════════════════════════════════════════
    # /tournament-create
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="tournament-create", description="Create a new tournament (Super Admin only)")
    @app_commands.describe(
        name="Tournament name (e.g., 'Capital Clash 2024')",
        initials="Tournament initials (e.g., 'CC1')",
        description="Tournament description (optional)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    async def tournament_create(
        self,
        interaction: discord.Interaction,
        name: str,
        initials: str,
        description: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        """Create a new tournament with auto-generated infrastructure."""
        
        await interaction.response.defer(ephemeral=True)
        
        # Check if user is super admin
        is_admin = await is_super_admin(interaction.user.id)
        if not is_admin:
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Permission Denied",
                    description="Only super admins can create tournaments.",
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
            return
        
        try:
            pool = get_pool()
            
            # Validate inputs
            if len(name) < 3 or len(name) > 50:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Invalid Name",
                        description="Tournament name must be 3-50 characters.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            if len(initials) < 2 or len(initials) > 4:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Invalid Initials",
                        description="Initials must be 2-4 characters.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            # Insert tournament into database
            async with pool.acquire() as conn:
                # Check if name or initials already exist
                existing = await conn.fetchval(
                    "SELECT id FROM tournaments WHERE name = $1 OR initials = $2",
                    name, initials.upper()
                )
                
                if existing:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="❌ Tournament Exists",
                            description=f"A tournament with name '{name}' or initials '{initials}' already exists.",
                            color=discord.Color.red()
                        ),
                        ephemeral=True
                    )
                    return
                
                # Create tournament (empirical=True means hidden, so default status is "setup")
                default_status = "setup" if empirical else "registration"
                tournament_id = await conn.fetchval(
                    """
                    INSERT INTO tournaments (name, initials, status, server_id, created_by, description)
                    VALUES ($1, $2, $3, $4, $5, $6)
                    RETURNING id
                    """,
                    name, initials.upper(), default_status, interaction.guild.id, interaction.user.id, description
                )
                
                log.info(f"✅ Created tournament: {name} ({initials}) - ID: {tournament_id} in server {interaction.guild.name}")
            
            # Create tournament settings record
            async with pool.acquire() as conn:
                await conn.execute(
                    """
                    INSERT INTO tournament_settings (tournament_id)
                    VALUES ($1)
                    """,
                    tournament_id
                )
            
            # Auto-create Discord infrastructure (categories, roles, channels)
            try:
                log.info(f"🔨 Creating Discord infrastructure for {name}...")
                infra = await create_tournament_infrastructure(
                    self.bot,
                    interaction.guild,
                    tournament_id,
                    name,
                    initials.upper()
                )
                log.info(f"✅ Discord infrastructure created successfully")
            except Exception as e:
                log.error(f"⚠️ Failed to create Discord infrastructure: {e}")
                # Don't fail tournament creation if infrastructure fails
                infra = {}
            
            # Send success message
            embed = discord.Embed(
                title="✅ Tournament Created",
                description=f"Tournament '{name}' has been created successfully in **{interaction.guild.name}**!",
                color=discord.Color.green()
            )
            embed.add_field(name="Name", value=name, inline=True)
            embed.add_field(name="Initials", value=initials.upper(), inline=True)
            embed.add_field(name="ID", value=str(tournament_id), inline=True)
            embed.add_field(name="Status", value=default_status, inline=True)
            embed.add_field(name="Server", value=interaction.guild.name, inline=True)
            embed.add_field(name="Server ID", value=str(interaction.guild.id), inline=True)
            
            if description:
                embed.add_field(name="Description", value=description, inline=False)
            
            if not empirical:
                creator_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Created By", value=creator_link, inline=False)
            
            embed.set_footer(text="Use /tournament-configure to set up districts and qualifiers")
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error creating tournament: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=f"Failed to create tournament: {str(e)}",
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /tournament-configure
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="tournament-configure", description="Configure tournament settings (Super Admin only)")
    @app_commands.describe(
        tournament="Tournament name or initials",
        has_qualifiers="Enable qualifier round? (true/false)",
        has_defensive_qualifier="Enable defensive qualifier leaderboard? (true/false)",
        min_members="Minimum members per team (optional)",
        max_members="Maximum members per team (optional)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    async def tournament_configure(
        self,
        interaction: discord.Interaction,
        tournament: str,
        has_qualifiers: bool = True,
        has_defensive_qualifier: Optional[bool] = False,
        min_members: Optional[int] = None,
        max_members: Optional[int] = None,
        empirical: Optional[bool] = True
    ):
        """Configure tournament districts and qualifier settings."""
        
        await interaction.response.defer(ephemeral=True)
        
        # Check if user is super admin
        is_admin = await is_super_admin(interaction.user.id)
        if not is_admin:
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Permission Denied",
                    description="Only super admins can configure tournaments.",
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
            return
        
        try:
            # Get tournament
            tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            tournament_id = tournament_data['id']
            
            pool = get_pool()
            
            # Update settings
            async with pool.acquire() as conn:
                await conn.execute(
                    """
                    UPDATE tournament_settings 
                    SET has_qualifiers = $1, has_defensive_qualifier = $2, min_team_members = $3, max_team_members = $4, updated_at = NOW()
                    WHERE tournament_id = $5
                    """,
                    has_qualifiers, has_defensive_qualifier, min_members, max_members, tournament_id
                )
                
                # Get the qualifier districts
                settings = await conn.fetchrow(
                    "SELECT qualifier_districts FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            
            log.info(f"✅ Configured tournament {tournament_data['name']}: qualifiers={has_qualifiers}, defensive_qualifier={has_defensive_qualifier}, min={min_members}, max={max_members}")
            
            embed = discord.Embed(
                title="✅ Tournament Configured",
                description=f"Tournament '{tournament_data['name']}' has been configured!",
                color=discord.Color.green()
            )
            embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
            embed.add_field(name="Initials", value=tournament_data['initials'], inline=True)
            embed.add_field(name="Qualifiers", value="✅ Enabled" if has_qualifiers else "❌ Disabled", inline=True)
            embed.add_field(name="Defensive Leaderboard", value="✅ Enabled" if has_defensive_qualifier else "❌ Disabled", inline=True)
            
            # Show districts involved in qualifiers if enabled
            if has_qualifiers and settings and settings['qualifier_districts']:
                districts_list = [f"District {d}" for d in sorted(settings['qualifier_districts'])]
                districts_text = ", ".join(districts_list)
                embed.add_field(name="Qualifier Districts", value=districts_text, inline=False)
            
            # Add team member limits if provided
            if min_members is not None or max_members is not None:
                min_str = str(min_members) if min_members is not None else "No limit"
                max_str = str(max_members) if max_members is not None else "No limit"
                embed.add_field(name="Team Member Limits", value=f"Min: {min_str} | Max: {max_str}", inline=False)
            
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Configured By", value=admin_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error configuring tournament: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /tournament-set-districts
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="tournament-set-districts", description="Set districts for tournament (Super Admin only)")
    @app_commands.describe(
        tournament="Tournament name or initials",
        districts="Districts as comma-separated numbers (e.g., '0,1,2,3,4,5')",
        type="District type: 'matches' (enabled), 'qualifier', or 'defensive_qualifier'",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    @app_commands.choices(type=[
        app_commands.Choice(name="Matches (Enabled Districts)", value="matches"),
        app_commands.Choice(name="Qualifier", value="qualifier"),
        app_commands.Choice(name="Defensive Qualifier", value="defensive_qualifier"),
    ])
    async def tournament_set_districts(
        self,
        interaction: discord.Interaction,
        tournament: str,
        districts: str,
        type: str = "matches",
        empirical: Optional[bool] = True
    ):
        """Set districts for a tournament (matches, qualifier, or defensive_qualifier)."""
        
        await interaction.response.defer(ephemeral=True)
        
        # Check if user is super admin
        is_admin = await is_super_admin(interaction.user.id)
        if not is_admin:
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Permission Denied",
                    description="Only super admins can set tournament districts.",
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
            return
        
        try:
            # Get tournament
            tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            tournament_id = tournament_data['id']
            
            # Parse districts
            try:
                district_list = [int(d.strip()) for d in districts.split(',') if d.strip()]
                if not district_list:
                    raise ValueError("No valid districts provided")
            except ValueError:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Invalid Districts",
                        description="Please provide districts as comma-separated numbers (e.g., '0,1,2,3,4,5')",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            # Map type to column name
            type_mapping = {
                "matches": ("enabled_districts", "Matches (Enabled)"),
                "qualifier": ("qualifier_districts", "Qualifier"),
                "defensive_qualifier": ("defensive_qualifier_districts", "Defensive Qualifier"),
            }
            
            if type not in type_mapping:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Invalid Type",
                        description="Type must be 'matches', 'qualifier', or 'defensive_qualifier'",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            column, district_type_label = type_mapping[type]
            
            pool = get_pool()
            
            # Update database (districts as array)
            async with pool.acquire() as conn:
                await conn.execute(
                    f"""
                    UPDATE tournament_settings 
                    SET {column} = $1, updated_at = NOW()
                    WHERE tournament_id = $2
                    """,
                    district_list, tournament_id
                )
            
            log.info(f"✅ Set {district_type_label} districts for {tournament_data['name']}: {district_list}")
            
            # Format districts for display
            districts_text = ", ".join([f"District {d}" for d in sorted(district_list)])
            
            embed = discord.Embed(
                title="✅ Districts Set",
                description=f"{district_type_label} districts for tournament '{tournament_data['name']}' have been configured!",
                color=discord.Color.green()
            )
            embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
            embed.add_field(name="Type", value=district_type_label, inline=True)
            embed.add_field(name="Districts", value=districts_text, inline=False)
            
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Set By", value=admin_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error setting districts: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /tournament-set-status
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="tournament-set-status", description="Change tournament status (Super Admin only)")
    @app_commands.describe(
        tournament="Tournament name or initials",
        status="New status",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    @app_commands.choices(status=[
        app_commands.Choice(name="setup", value="setup"),
        app_commands.Choice(name="registration", value="registration"),
        app_commands.Choice(name="qualifier", value="qualifier"),
        app_commands.Choice(name="active", value="active"),
        app_commands.Choice(name="paused", value="paused"),
        app_commands.Choice(name="completed", value="completed"),
    ])
    async def tournament_set_status(
        self,
        interaction: discord.Interaction,
        tournament: str,
        status: str,
        empirical: Optional[bool] = True
    ):
        """Change tournament status."""
        
        await interaction.response.defer(ephemeral=True)
        
        # Check if user is super admin
        is_admin = await is_super_admin(interaction.user.id)
        if not is_admin:
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Permission Denied",
                    description="Only super admins can change tournament status.",
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
            return
        
        try:
            # Get tournament
            tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            tournament_id = tournament_data['id']
            old_status = tournament_data['status']
            
            pool = get_pool()
            
            # Update status
            async with pool.acquire() as conn:
                await conn.execute(
                    "UPDATE tournaments SET status = $1 WHERE id = $2",
                    status, tournament_id
                )
            
            log.info(f"✅ Tournament {tournament_data['name']} status: {old_status} → {status}")
            
            embed = discord.Embed(
                title="✅ Status Changed",
                description=f"Tournament '{tournament_data['name']}' status updated!",
                color=discord.Color.green()
            )
            embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
            embed.add_field(name="Old Status", value=old_status.capitalize(), inline=True)
            embed.add_field(name="New Status", value=status.capitalize(), inline=True)
            
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Changed By", value=admin_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error changing status: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /tournament-add-admin
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="tournament-add-admin", description="Assign tournament admin (Super Admin only)")
    @app_commands.describe(
        tournament="Tournament name or initials",
        user="User to make admin",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    async def tournament_add_admin(
        self,
        interaction: discord.Interaction,
        tournament: str,
        user: discord.User,
        empirical: Optional[bool] = True
    ):
        """Assign a user as tournament admin."""
        
        await interaction.response.defer(ephemeral=True)
        
        # Check if user is super admin
        is_admin = await is_super_admin(interaction.user.id)
        if not is_admin:
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Permission Denied",
                    description="Only super admins can assign tournament admins.",
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
            return
        
        try:
            # Get tournament
            tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            tournament_id = tournament_data['id']
            
            pool = get_pool()
            
            # Check if already admin
            async with pool.acquire() as conn:
                existing = await conn.fetchval(
                    "SELECT id FROM tournament_admins WHERE tournament_id = $1 AND user_id = $2",
                    tournament_id, user.id
                )
                
                if existing:
                    await interaction.followup.send(
                        embed=discord.Embed(
                            title="⚠️ Already Admin",
                            description=f"{user.mention} is already an admin of this tournament.",
                            color=discord.Color.orange()
                        ),
                        ephemeral=True
                    )
                    return
                
                # Add admin
                await conn.execute(
                    """
                    INSERT INTO tournament_admins (tournament_id, user_id, assigned_by)
                    VALUES ($1, $2, $3)
                    """,
                    tournament_id, user.id, interaction.user.id
                )
                
                # Get admin role ID
                admin_role_id = await conn.fetchval(
                    "SELECT admin_role_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            
            # Assign the tournament admin role in Discord
            role_assigned = False
            if admin_role_id:
                admin_role = interaction.guild.get_role(admin_role_id)
                member = interaction.guild.get_member(user.id)
                if admin_role and member:
                    try:
                        await member.add_roles(admin_role, reason=f"Tournament admin for {tournament_data['name']}")
                        role_assigned = True
                    except Exception as e:
                        log.warning(f"Could not assign admin role: {e}")
            
            log.info(f"✅ Added {user.name} as admin for tournament {tournament_data['name']}")
            
            embed = discord.Embed(
                title="✅ Admin Assigned",
                description=f"{user.mention} is now an admin of **{tournament_data['name']}**!",
                color=discord.Color.green()
            )
            embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
            embed.add_field(name="Admin", value=user.mention, inline=True)
            embed.add_field(name="Role", value="✅ Assigned" if role_assigned else "⚠️ Not assigned", inline=True)
            
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Assigned By", value=admin_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error adding admin: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /tournament-remove-admin
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="tournament-remove-admin", description="Remove tournament admin (Super Admin only)")
    @app_commands.describe(
        tournament="Tournament name or initials",
        user="User to remove as admin",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    async def tournament_remove_admin(
        self,
        interaction: discord.Interaction,
        tournament: str,
        user: discord.User,
        empirical: Optional[bool] = True
    ):
        """Remove a user as tournament admin."""
        
        await interaction.response.defer(ephemeral=True)
        
        # Check if user is super admin
        is_admin = await is_super_admin(interaction.user.id)
        if not is_admin:
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Permission Denied",
                    description="Only super admins can remove tournament admins.",
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
            return
        
        try:
            # Get tournament
            tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            tournament_id = tournament_data['id']
            
            pool = get_pool()
            
            # Remove admin
            async with pool.acquire() as conn:
                result = await conn.execute(
                    "DELETE FROM tournament_admins WHERE tournament_id = $1 AND user_id = $2",
                    tournament_id, user.id
                )
                
                # Get admin role ID
                admin_role_id = await conn.fetchval(
                    "SELECT admin_role_id FROM tournament_settings WHERE tournament_id = $1",
                    tournament_id
                )
            
            # Remove the tournament admin role in Discord
            role_removed = False
            if admin_role_id:
                admin_role = interaction.guild.get_role(admin_role_id)
                member = interaction.guild.get_member(user.id)
                if admin_role and member:
                    try:
                        await member.remove_roles(admin_role, reason=f"Removed as tournament admin for {tournament_data['name']}")
                        role_removed = True
                    except Exception as e:
                        log.warning(f"Could not remove admin role: {e}")
            
            log.info(f"✅ Removed {user.name} as admin for tournament {tournament_data['name']}")
            
            embed = discord.Embed(
                title="✅ Admin Removed",
                description=f"{user.mention} is no longer an admin of **{tournament_data['name']}**!",
                color=discord.Color.green()
            )
            embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
            embed.add_field(name="Removed Admin", value=user.mention, inline=True)
            embed.add_field(name="Role", value="✅ Removed" if role_removed else "⚠️ Not held", inline=True)
            
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Removed By", value=admin_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error removing admin: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /tournament-list
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="tournament-list", description="List all tournaments")
    @app_commands.describe(
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    async def tournament_list(self, interaction: discord.Interaction, empirical: Optional[bool] = True):
        """List all tournaments in this server."""
        
        await interaction.response.defer(ephemeral=True)
        
        try:
            pool = get_pool()
            
            async with pool.acquire() as conn:
                tournaments = await conn.fetch(
                    """
                    SELECT id, name, initials, status, created_at 
                    FROM tournaments 
                    WHERE server_id = $1 AND is_deleted = FALSE
                    ORDER BY created_at DESC
                    """,
                    interaction.guild.id
                )
            
            if not tournaments:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="📋 Tournaments",
                        description="No tournaments found in this server.",
                        color=discord.Color.blurple()
                    ),
                    ephemeral=True
                )
                return
            
            embed = discord.Embed(
                title="🏆 Tournaments in " + interaction.guild.name,
                description=f"Total: {len(tournaments)} tournament(s)",
                color=discord.Color.blurple()
            )
            
            for tournament in tournaments:
                status_emoji = {
                    "setup": "⚙️",
                    "registration": "📝",
                    "qualifier": "🎯",
                    "active": "🟢",
                    "paused": "⏸️",
                    "completed": "✅"
                }.get(tournament['status'], "❓")
                
                embed.add_field(
                    name=f"{status_emoji} {tournament['name']} ({tournament['initials']})",
                    value=f"Status: **{tournament['status'].capitalize()}**",
                    inline=False
                )
            
            if not empirical:
                requester_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Requested By", value=requester_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error listing tournaments: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /tournament-info
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="tournament-info", description="Get tournament details")
    @app_commands.describe(
        tournament="Tournament name or initials (defaults to active)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    async def tournament_info(
        self,
        interaction: discord.Interaction,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        """Get detailed information about a tournament."""
        
        await interaction.response.defer(ephemeral=True)
        
        try:
            pool = get_pool()
            
            # Get tournament
            if tournament:
                tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            else:
                tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            
            tournament_id = tournament_data['id']
            
            # Get team count
            async with pool.acquire() as conn:
                team_count = await conn.fetchval(
                    "SELECT COUNT(*) FROM teams WHERE tournament_id = $1",
                    tournament_id
                )
                
                admin_count = await conn.fetchval(
                    "SELECT COUNT(*) FROM tournament_admins WHERE tournament_id = $1",
                    tournament_id
                )
                
                match_count = await conn.fetchval(
                    "SELECT COUNT(*) FROM matches WHERE tournament_id = $1",
                    tournament_id
                )
            
            embed = discord.Embed(
                title=f"🏆 {tournament_data['name']}",
                description=tournament_data['description'] or "No description set",
                color=discord.Color.gold()
            )
            
            embed.add_field(name="Initials", value=tournament_data['initials'], inline=True)
            embed.add_field(name="Status", value=tournament_data['status'].capitalize(), inline=True)
            embed.add_field(name="Server", value=interaction.guild.name, inline=True)
            embed.add_field(name="Teams", value=str(team_count), inline=True)
            embed.add_field(name="Admins", value=str(admin_count), inline=True)
            embed.add_field(name="Matches", value=str(match_count), inline=True)
            
            if tournament_data['created_at']:
                embed.add_field(
                    name="Created",
                    value=tournament_data['created_at'].strftime("%Y-%m-%d %H:%M:%S"),
                    inline=True
                )
            
            if not empirical:
                requester_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Requested By", value=requester_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error getting tournament info: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /tournament-current
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="tournament-current", description="Show active tournament")
    @app_commands.describe(
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    async def tournament_current(self, interaction: discord.Interaction, empirical: Optional[bool] = True):
        """Show the active tournament in this server."""
        
        await interaction.response.defer(ephemeral=False)
        
        try:
            pool = get_pool()
            
            # Try to get active tournament in this server
            async with pool.acquire() as conn:
                tournament = await conn.fetchrow(
                    """
                    SELECT * FROM tournaments 
                    WHERE server_id = $1 AND status = 'active' AND is_deleted = FALSE
                    LIMIT 1
                    """,
                    interaction.guild.id
                )
            
            if not tournament:
                # Try to get latest tournament globally
                async with pool.acquire() as conn:
                    tournament = await conn.fetchrow(
                        """
                        SELECT * FROM tournaments 
                        WHERE is_deleted = FALSE
                        ORDER BY created_at DESC
                        LIMIT 1
                        """
                    )
            
            if not tournament:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="🏆 Active Tournament",
                        description="No active tournament found.",
                        color=discord.Color.blurple()
                    )
                )
                return
            
            # Get team count
            async with pool.acquire() as conn:
                team_count = await conn.fetchval(
                    "SELECT COUNT(*) FROM teams WHERE tournament_id = $1",
                    tournament['id']
                )
            
            embed = discord.Embed(
                title=f"🏆 {tournament['name']} ({tournament['initials']})",
                description=tournament['description'] or "No description set",
                color=discord.Color.gold()
            )
            
            embed.add_field(name="Status", value=tournament['status'].capitalize(), inline=True)
            embed.add_field(name="Teams", value=str(team_count), inline=True)
            embed.add_field(name="Server", value=tournament.get('server_id', 'N/A'), inline=True)
            
            if not empirical:
                requester_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Requested By", value=requester_link, inline=False)
            
            await interaction.followup.send(embed=embed)
            
        except Exception as e:
            log.error(f"❌ Error getting current tournament: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                )
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /tournament-admins
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="tournament-admins", description="List tournament admins")
    @app_commands.describe(
        tournament="Tournament name or initials (defaults to active)",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    async def tournament_admins(
        self,
        interaction: discord.Interaction,
        tournament: Optional[str] = None,
        empirical: Optional[bool] = True
    ):
        """List admins for a tournament."""
        
        await interaction.response.defer(ephemeral=True)
        
        try:
            pool = get_pool()
            
            # Get tournament
            if tournament:
                tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            else:
                tournament_data = await get_active_tournament_or_raise(interaction.guild.id)
            
            tournament_id = tournament_data['id']
            
            # Get admins
            async with pool.acquire() as conn:
                admins = await conn.fetch(
                    """
                    SELECT ta.user_id, ta.assigned_at, ta.assigned_by
                    FROM tournament_admins ta
                    WHERE ta.tournament_id = $1
                    ORDER BY ta.assigned_at DESC
                    """,
                    tournament_id
                )
            
            if not admins:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="👥 Tournament Admins",
                        description=f"No admins assigned to **{tournament_data['name']}** yet.",
                        color=discord.Color.blurple()
                    ),
                    ephemeral=True
                )
                return
            
            embed = discord.Embed(
                title=f"👥 Admins for {tournament_data['name']}",
                description=f"Total: {len(admins)} admin(s)",
                color=discord.Color.blurple()
            )
            
            for admin in admins:
                admin_link = await fetch_player_link(self.bot, admin['user_id'], interaction.guild)
                embed.add_field(
                    name=f"👤 {admin_link}",
                    value=f"Assigned: {admin['assigned_at'].strftime('%Y-%m-%d %H:%M:%S')}",
                    inline=False
                )
            
            if not empirical:
                requester_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Requested By", value=requester_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error getting tournament admins: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
    
    # ═════════════════════════════════════════════════════════════════════════
    # /tournament-delete
    # ═════════════════════════════════════════════════════════════════════════
    
    @app_commands.command(name="tournament-delete", description="Delete a tournament (Super Admin only)")
    @app_commands.describe(
        tournament="Tournament name or initials",
        confirm="Type 'yes' to confirm deletion",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    async def tournament_delete(
        self,
        interaction: discord.Interaction,
        tournament: str,
        confirm: str,
        empirical: Optional[bool] = True
    ):
        """Soft-delete a tournament (data is preserved)."""
        
        await interaction.response.defer(ephemeral=True)
        
        # Check if user is super admin
        is_admin = await is_super_admin(interaction.user.id)
        if not is_admin:
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Permission Denied",
                    description="Only super admins can delete tournaments.",
                    color=discord.Color.red()
                ),
                ephemeral=True
            )
            return
        
        if confirm.lower() != "yes":
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Deletion Cancelled",
                    description="To delete a tournament, type 'yes' as the confirm parameter.",
                    color=discord.Color.orange()
                ),
                ephemeral=True
            )
            return
        
        try:
            # Get tournament
            tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            tournament_id = tournament_data['id']
            
            pool = get_pool()
            
            # Soft-delete tournament
            async with pool.acquire() as conn:
                await conn.execute(
                    "UPDATE tournaments SET is_deleted = TRUE WHERE id = $1",
                    tournament_id
                )
            
            log.info(f"✅ Soft-deleted tournament: {tournament_data['name']}")
            
            embed = discord.Embed(
                title="✅ Tournament Deleted",
                description=f"Tournament **{tournament_data['name']}** has been deleted (soft-delete).\nData is preserved for recovery.",
                color=discord.Color.green()
            )
            embed.add_field(name="Tournament", value=tournament_data['name'], inline=True)
            embed.add_field(name="Initials", value=tournament_data['initials'], inline=True)
            
            if not empirical:
                deleter_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Deleted By", value=deleter_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error deleting tournament: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )

    # ═════════════════════════════════════════════════════════════════════════
    # /tournament-set-team-channel-message
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="tournament-set-team-channel-message", description="Customize team channel welcome message (Tournament Admin only)")
    @app_commands.describe(
        tournament="Tournament name or initials",
        message="Custom message to display when team channel is created",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    async def tournament_set_team_channel_message(
        self,
        interaction: discord.Interaction,
        tournament: str,
        message: str,
        empirical: Optional[bool] = True
    ):
        """Set custom welcome message for team channels."""
        
        await interaction.response.defer(ephemeral=True)
        
        try:
            # Get tournament
            tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            tournament_id = tournament_data['id']
            
            # Check if user is tournament admin or super admin
            is_admin = await is_tournament_admin(interaction.user.id, tournament_id) or await is_super_admin(interaction.user.id)
            if not is_admin:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Permission Denied",
                        description="Only tournament admins can customize tournament messages.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            pool = get_pool()
            
            # Update message
            async with pool.acquire() as conn:
                await conn.execute(
                    "UPDATE tournament_settings SET team_channel_message = $1 WHERE tournament_id = $2",
                    message, tournament_id
                )
            
            log.info(f"✅ Set team channel message for {tournament_data['name']}")
            
            embed = discord.Embed(
                title="✅ Message Updated",
                description=f"Team channel welcome message for **{tournament_data['name']}** has been updated!",
                color=discord.Color.green()
            )
            embed.add_field(name="New Message", value=message, inline=False)
            
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Set By", value=admin_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error setting team channel message: {e}")
            await interaction.followup.send(
                embed=discord.Embed(
                    title="❌ Error",
                    description=str(e),
                    color=discord.Color.red()
                ),
                ephemeral=True
            )

    # ═════════════════════════════════════════════════════════════════════════
    # /tournament-set-match-channel-message
    # ═════════════════════════════════════════════════════════════════════════

    @app_commands.command(name="tournament-set-match-channel-message", description="Customize match channel announcement (Tournament Admin only)")
    @app_commands.describe(
        tournament="Tournament name or initials",
        message="Custom message to display when match channel is created",
        empirical="Show user in response? (true=hidden, false=visible)"
    )
    @app_commands.autocomplete(tournament=tournament_name_autocomplete)
    async def tournament_set_match_channel_message(
        self,
        interaction: discord.Interaction,
        tournament: str,
        message: str,
        empirical: Optional[bool] = True
    ):
        """Set custom announcement message for match channels."""
        
        await interaction.response.defer(ephemeral=True)
        
        try:
            # Get tournament
            tournament_data = await get_tournament_or_raise(tournament, interaction.guild.id)
            tournament_id = tournament_data['id']
            
            # Check if user is tournament admin or super admin
            is_admin = await is_tournament_admin(interaction.user.id, tournament_id) or await is_super_admin(interaction.user.id)
            if not is_admin:
                await interaction.followup.send(
                    embed=discord.Embed(
                        title="❌ Permission Denied",
                        description="Only tournament admins can customize tournament messages.",
                        color=discord.Color.red()
                    ),
                    ephemeral=True
                )
                return
            
            pool = get_pool()
            
            # Update message
            async with pool.acquire() as conn:
                await conn.execute(
                    "UPDATE tournament_settings SET match_channel_message = $1 WHERE tournament_id = $2",
                    message, tournament_id
                )
            
            log.info(f"✅ Set match channel message for {tournament_data['name']}")
            
            embed = discord.Embed(
                title="✅ Message Updated",
                description=f"Match channel announcement for **{tournament_data['name']}** has been updated!",
                color=discord.Color.green()
            )
            embed.add_field(name="New Message", value=message, inline=False)
            
            if not empirical:
                admin_link = await fetch_player_link(self.bot, interaction.user.id, interaction.guild)
                embed.add_field(name="Set By", value=admin_link, inline=False)
            
            await interaction.followup.send(embed=embed, ephemeral=True)
            
        except Exception as e:
            log.error(f"❌ Error setting match channel message: {e}")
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
    await bot.add_cog(TournamentCog(bot))
    log.info("✅ TournamentCog loaded")
