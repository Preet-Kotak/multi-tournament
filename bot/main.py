"""
Main Bot Entry Point

Initializes and runs the Tournament Manager Bot with multi-tournament support.
"""

import sys
import os
import asyncio
import logging
import aiohttp
import http.server
import threading

# Add parent directory to path for imports
sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

import discord
from discord.ext import commands
from discord import app_commands

from bot.config import DISCORD_TOKEN, DATABASE_URL, LOG_LEVEL, PORT, RENDER_URL, KEEPALIVE_INTERVAL
from bot.db import init_db, close_db, setup_schema
from bot.services.cloudinary_service import init_cloudinary
from bot.utils.cache import start_cleanup_task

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
    
    async def on_app_command_completion(self, interaction: discord.Interaction):
        """Log successful command executions."""
        from bot.utils.command_logger import log_command
        
        try:
            tournament_id = None
            # Try to extract tournament_id from namespace if available
            if hasattr(interaction, 'namespace') and hasattr(interaction.namespace, 'tournament'):
                tournament_id = interaction.namespace.tournament
            
            await log_command(
                user_id=interaction.user.id,
                username=f"{interaction.user.name}#{interaction.user.discriminator}",
                command_name=interaction.command.name if interaction.command else "unknown",
                tournament_id=tournament_id,
                guild_id=interaction.guild.id if interaction.guild else None,
                success=True
            )
        except Exception as e:
            log.warning(f"Failed to log successful command: {e}")
    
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
        from bot.utils.command_logger import log_command
        
        # Log the failed command
        await log_command(
            user_id=interaction.user.id,
            username=f"{interaction.user.name}#{interaction.user.discriminator}",
            command_name=interaction.command.name if interaction.command else "unknown",
            tournament_id=None,
            guild_id=interaction.guild.id if interaction.guild else None,
            success=False,
            error_message=str(error)[:500]  # Limit error message length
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


def start_http_server_sync(port: int):
    """Start a simple HTTP server for Render health checks."""
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"Bot is alive!")
        
        def log_message(self, *args):
            pass  # Suppress HTTP logs
    
    server = http.server.HTTPServer(("0.0.0.0", port), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    log.info(f"🌐 HTTP server started on port {port}")


async def self_ping():
    """Self-ping to keep Render service awake."""
    if not RENDER_URL:
        log.info("⏭️  RENDER_URL not set — self-ping disabled.")
        return
    
    # Wait 30 seconds before first ping
    await asyncio.sleep(30)
    
    async with aiohttp.ClientSession() as session:
        while True:
            try:
                async with session.get(
                    f"{RENDER_URL}/health",
                    timeout=aiohttp.ClientTimeout(total=10),
                ) as resp:
                    log.debug(f"🏓 Keepalive ping → {resp.status}")
            except Exception as exc:
                log.warning(f"⚠️  Keepalive ping failed: {exc}")
            
            await asyncio.sleep(KEEPALIVE_INTERVAL)


async def main():
    """Main async entry point."""
    log.info("🚀 Starting Tournament Manager Bot...")
    
    bot = TournamentManagerBot()
    
    # Start self-ping keepalive task
    asyncio.create_task(self_ping())
    
    # Start cache cleanup task
    asyncio.create_task(start_cleanup_task())
    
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
    # Start HTTP server for Render health checks
    if PORT:
        start_http_server_sync(PORT)
    
    try:
        asyncio.run(main())
    except KeyboardInterrupt:
        log.info("⏹️  Bot stopped by user")
    except Exception as e:
        log.error(f"❌ Fatal error: {e}")
        sys.exit(1)
