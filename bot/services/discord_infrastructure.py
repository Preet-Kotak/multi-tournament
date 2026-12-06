"""
Discord Infrastructure Service

Creates tournament categories, channels, and roles.
"""

import discord
import logging
from typing import Optional
from bot.db import get_pool
from bot.utils.text_formatting import to_bold_serif

log = logging.getLogger(__name__)


async def create_tournament_infrastructure(
    bot: discord.Client,
    guild: discord.Guild,
    tournament_id: int,
    tournament_name: str,
    tournament_initials: str
) -> dict:
    """
    Create tournament infrastructure: 4 categories, 10 channels, and 2 roles.
    
    Categories:
    1. {initials}-admin (admin logs, images, chat)
    2. {initials}-matches (match channels)
    3. {initials}-teams (team channels)
    4. {initials}-updates (announcements, results)
    
    Returns:
        dict: IDs of created infrastructure
    """
    
    try:
        pool = get_pool()
        kebab_name = f"{tournament_initials.lower()}"
        bold_initials = to_bold_serif(tournament_initials)
        
        # ═════════════════════════════════════════════════════════════════════
        # Create Roles
        # ═════════════════════════════════════════════════════════════════════
        
        log.info(f"→ Creating roles for {tournament_name}...")
        
        admin_role = await guild.create_role(
            name=f"{bold_initials}-admin",
            color=discord.Color.red(),
            reason=f"Tournament admin role for {tournament_name}"
        )
        
        participant_role = await guild.create_role(
            name=f"{bold_initials}-participant",
            color=discord.Color.blue(),
            reason=f"Tournament participant role for {tournament_name}"
        )
        
        log.info(f"  ✓ Created roles: {admin_role.name}, {participant_role.name}")
        
        # ═════════════════════════════════════════════════════════════════════
        # Create Categories & Channels
        # ═════════════════════════════════════════════════════════════════════
        
        # Category 1: Admin
        log.info(f"→ Creating admin category...")
        admin_category = await guild.create_category(
            name=f"{bold_initials}-admin",
            reason=f"Admin infrastructure for {tournament_name}"
        )
        
        # Set permissions: only admins can see
        await admin_category.set_permissions(
            guild.default_role,
            view_channel=False
        )
        await admin_category.set_permissions(
            admin_role,
            view_channel=True,
            send_messages=True,
            manage_messages=True
        )
        
        admin_log_channel = await guild.create_text_channel(
            name="admin-log",
            category=admin_category,
            reason="Admin log channel"
        )
        
        admin_images_channel = await guild.create_text_channel(
            name="admin-images",
            category=admin_category,
            reason="Admin image storage"
        )
        
        admin_chat_channel = await guild.create_text_channel(
            name="admin-chat",
            category=admin_category,
            reason="Admin chat"
        )
        
        log.info(f"  ✓ Created admin category with 3 channels")
        
        # Category 2: Matches
        log.info(f"→ Creating matches category...")
        matches_category = await guild.create_category(
            name=f"{bold_initials}-matches",
            reason=f"Match infrastructure for {tournament_name}"
        )
        
        # Set permissions: participants can see, admins have full access
        await matches_category.set_permissions(
            guild.default_role,
            view_channel=False
        )
        await matches_category.set_permissions(
            participant_role,
            view_channel=True,
            send_messages=True
        )
        await matches_category.set_permissions(
            admin_role,
            view_channel=True,
            send_messages=True,
            manage_messages=True,
            manage_channels=True
        )
        
        log.info(f"  ✓ Created matches category (no channels - managed by bot)")
        
        # Category 3: Teams
        log.info(f"→ Creating teams category...")
        teams_category = await guild.create_category(
            name=f"{bold_initials}-teams",
            reason=f"Team infrastructure for {tournament_name}"
        )
        
        # Set permissions: participants can see, admins have full access
        await teams_category.set_permissions(
            guild.default_role,
            view_channel=False
        )
        await teams_category.set_permissions(
            participant_role,
            view_channel=True,
            send_messages=True
        )
        await teams_category.set_permissions(
            admin_role,
            view_channel=True,
            send_messages=True,
            manage_messages=True,
            manage_channels=True
        )
        
        log.info(f"  ✓ Created teams category (no channels - managed by bot)")
        
        # Category 4: Updates
        log.info(f"→ Creating updates category...")
        updates_category = await guild.create_category(
            name=f"{bold_initials}-updates",
            reason=f"Updates infrastructure for {tournament_name}"
        )
        
        # Set permissions: everyone can see, only admins can post
        await updates_category.set_permissions(
            guild.default_role,
            view_channel=True,
            send_messages=False
        )
        await updates_category.set_permissions(
            admin_role,
            view_channel=True,
            send_messages=True,
            manage_messages=True
        )
        
        matches_channel = await guild.create_text_channel(
            name="matches",
            category=updates_category,
            reason="Tournament matches"
        )
        
        results_channel = await guild.create_text_channel(
            name="results",
            category=updates_category,
            reason="Tournament results"
        )
        
        teams_channel = await guild.create_text_channel(
            name="teams",
            category=updates_category,
            reason="Team announcements"
        )
        
        log.info(f"  ✓ Created updates category with 3 channels")
        
        # ═════════════════════════════════════════════════════════════════════
        # Store Infrastructure IDs in Database
        # ═════════════════════════════════════════════════════════════════════
        
        log.info(f"→ Storing infrastructure IDs in database...")
        
        async with pool.acquire() as conn:
            await conn.execute("""
                UPDATE tournament_settings 
                SET 
                    admin_category_id = $1,
                    admin_log_channel_id = $2,
                    admin_image_channel_id = $3,
                    admin_chat_channel_id = $4,
                    matches_category_id = $5,
                    teams_category_id = $6,
                    updates_category_id = $7,
                    admin_role_id = $8,
                    participant_role_id = $9,
                    teams_channel_id = $10,
                    announcements_channel_id = $11,
                    results_channel_id = $12
                WHERE tournament_id = $13
            """,
                admin_category.id,
                admin_log_channel.id,
                admin_images_channel.id,
                admin_chat_channel.id,
                matches_category.id,
                teams_category.id,
                updates_category.id,
                admin_role.id,
                participant_role.id,
                teams_channel.id,
                matches_channel.id,
                results_channel.id,
                tournament_id
            )
        
        log.info(f"  ✓ Stored infrastructure IDs")
        
        return {
            "admin_category_id": admin_category.id,
            "matches_category_id": matches_category.id,
            "teams_category_id": teams_category.id,
            "admin_role_id": admin_role.id,
            "participant_role_id": participant_role.id,
            "admin_log_channel_id": admin_log_channel.id,
            "admin_images_channel_id": admin_images_channel.id,
            "teams_channel_id": teams_channel.id,
        }
    
    except Exception as e:
        log.error(f"❌ Failed to create tournament infrastructure: {e}")
        raise
