"""
Main Bot Entry Point

Initializes and runs the Tournament Manager Bot with multi-tournament support.
"""

import sys
import os
import asyncio
import logging

# Add parent directory to path for imports
sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

import discord
from discord.ext import commands
from discord import app_commands

from bot.config import DISCORD_TOKEN, DATABASE_URL, LOG_LEVEL
from bot.db import init_db, close_db, setup_schema
from bot.services.cloudinary_service import init_cloudinary

# Configure logging
logging.basicConfig(
    level=getattr(logging, LOG_LEVEL, logging.INFO),
    format='%(asctime)s - %(name)s - %(levelname)s - %(message)s'
)
log = logging.getLogger(__name__)


class TournamentManagerBot(commands.Bot):
    """
    Main bot class with Discord intents and multi-tournament configuration.
    
    Intents:
    - default(): Standard intents (messages, guilds, etc.)
    - members: For member-based operations
    - message_content: For reading message text
    """
    
    def __init__(self):
        intents = discord.Intents.default()
        intents.members = True
        intents.message_content = True
        
        super().__init__(
            command_prefix=commands.when_mentioned_or("!"),
            intents=intents,
            help_command=None  # Using custom /help command
        )
    
    async def setup_hook(self):
        """
        Called when bot is about to login.
        Initialize database and load all cogs.
        """
        log.info("🔧 Setting up bot...")
        
        try:
            # Initialize Database
            log.info("📊 Initializing database connection...")
            await init_db(DATABASE_URL)
            
            # Setup Schema
            log.info("🗂️ Setting up database schema...")
            await setup_schema()
            
            # Initialize Cloudinary
            log.info("📸 Initializing Cloudinary...")
            init_cloudinary()
            
            log.info("✅ Database setup complete!")
            
        except Exception as e:
            log.error(f"❌ Failed to initialize database: {e}")
            raise
        
        # Load Cogs (feature modules)
        cogs_path = os.path.join(os.path.dirname(__file__), "cogs")
        for filename in os.listdir(cogs_path):
            if filename.endswith(".py") and filename != "__init__.py":
                try:
                    await self.load_extension(f"bot.cogs.{filename[:-3]}")
                    log.info(f"✅ Loaded cog: {filename[:-3]}")
                except Exception as e:
                    log.error(f"❌ Failed to load cog {filename}: {e}")
        
        log.info("✅ Setup hook complete!")
    
    async def close(self):
        """Clean shutdown: close database before closing bot."""
        log.info("🛑 Shutting down bot...")
        await close_db()
        await super().close()
        log.info("✅ Bot shut down complete!")
    
    async def on_ready(self):
        """
        Called when bot is ready and connected.
        Update bot status and sync commands.
        """
        log.info(f"✅ Logged in as {self.user} (ID: {self.user.id})")
        log.info("🟢 Bot is ready!")
        
        # Sync commands
        try:
            from bot.config import GUILD_IDS
            if GUILD_IDS:
                # Sync to each specified guild instantly
                for gid in GUILD_IDS:
                    guild = discord.Object(id=gid)
                    self.tree.copy_global_to(guild=guild)
                    await self.tree.sync(guild=guild)
                    log.info(f"✅ Slash commands synced to guild {gid}")
            else:
                # No guilds specified — sync globally (takes ~1 hour)
                await self.tree.sync()
                log.info("✅ Slash commands synced globally")
        except Exception as e:
            log.error(f"❌ Failed to sync commands: {e}")
        
        activity = discord.Activity(
            type=discord.ActivityType.watching,
            name="Multi-Tournament System | /help"
        )
        await self.change_presence(activity=activity)
    
    async def on_app_command_error(self, interaction: discord.Interaction, error: Exception):
        """
        Global error handler for slash commands.
        Catches permission errors, validation errors, and unexpected exceptions.
        """
        from bot.utils import (
            NotSuperAdmin,
            NotTournamentAdmin,
            NoActiveTournament,
            TournamentNotFound,
        )
        
        error_title = "Error"
        error_description = "An unexpected error occurred."
        
        if isinstance(error, NotSuperAdmin):
            error_title = "Permission Denied"
            error_description = error.message
        elif isinstance(error, NotTournamentAdmin):
            error_title = "Permission Denied"
            error_description = error.message
        elif isinstance(error, NoActiveTournament):
            error_title = "No Active Tournament"
            error_description = error.message
        elif isinstance(error, TournamentNotFound):
            error_title = "Tournament Not Found"
            error_description = error.message
        elif isinstance(error, app_commands.CommandNotFound):
            return  # Ignore silently
        elif isinstance(error, app_commands.MissingPermissions):
            error_title = "Permission Denied"
            error_description = "You don't have permission to use this command."
        else:
            log.error(f"❌ Unhandled app command error: {error}", exc_info=error)
            error_title = "Unexpected Error"
            error_description = "Something went wrong. Please try again."
        
        embed = discord.Embed(
            title=f"❌ {error_title}",
            description=error_description,
            color=discord.Color.red()
        )
        
        try:
            if interaction.response.is_done():
                await interaction.followup.send(embed=embed, ephemeral=True)
            else:
                await interaction.response.send_message(embed=embed, ephemeral=True)
        except Exception as e:
            log.error(f"Failed to send error response: {e}")


async def main():
    """Main async entry point."""
    log.info("🚀 Starting Tournament Manager Bot...")
    
    bot = TournamentManagerBot()
    
    try:
        async with bot:
            await bot.start(DISCORD_TOKEN)
    except discord.LoginFailure as exc:
        log.error("❌ Discord login failed. Check that DISCORD_TOKEN is set and valid.")
        raise
    except Exception as exc:
        log.error(f"❌ Bot start failed: {exc}")
        raise


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except KeyboardInterrupt:
        log.info("⏹️  Bot stopped by user")
    except Exception as e:
        log.error(f"❌ Fatal error: {e}")
        sys.exit(1)
