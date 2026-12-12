"""
Configuration Module

Loads environment variables and validates configuration.
"""

import os
from dotenv import load_dotenv
import logging

log = logging.getLogger(__name__)

# Load .env file
load_dotenv()

# ═════════════════════════════════════════════════════════════════════════════
# REQUIRED: Discord Bot
# ═════════════════════════════════════════════════════════════════════════════

DISCORD_TOKEN = os.getenv("DISCORD_TOKEN")
if not DISCORD_TOKEN:
    raise RuntimeError(
        "❌ DISCORD_TOKEN is not set. Add it to your .env file or environment variables."
    )

# ═════════════════════════════════════════════════════════════════════════════
# REQUIRED: Database
# ═════════════════════════════════════════════════════════════════════════════

DATABASE_URL = os.getenv("DATABASE_URL")
if not DATABASE_URL:
    raise RuntimeError(
        "❌ DATABASE_URL is not set. Add your PostgreSQL URL to .env"
    )

# ═════════════════════════════════════════════════════════════════════════════
# Admin IDs (comma-separated, converted to list of integers)
# THESE ARE LOADED AS SUPER ADMINS
# ═════════════════════════════════════════════════════════════════════════════

_admin_ids_str = os.getenv("ADMIN_IDS", "")
ADMIN_IDS = [int(x.strip()) for x in _admin_ids_str.split(",") if x.strip().isdigit()]

log.info(f"📋 Super Admin IDs from config: {ADMIN_IDS}")

# ═════════════════════════════════════════════════════════════════════════════
# Guild & Role IDs (Discord Server)
# ═════════════════════════════════════════════════════════════════════════════

_guild_ids_str = os.getenv("GUILD_ID", "")
GUILD_IDS = [int(x.strip()) for x in _guild_ids_str.split(",") if x.strip().isdigit()]
# Keep GUILD_ID as the first entry for any legacy references
GUILD_ID = GUILD_IDS[0] if GUILD_IDS else 0
PARTICIPANT_ROLE_ID = int(os.getenv("PARTICIPANT_ROLE_ID") or 0)

# ═════════════════════════════════════════════════════════════════════════════
# Channel & Category IDs (Fallback - Tournament-specific overrides this)
# ═════════════════════════════════════════════════════════════════════════════

ADMIN_LOG_CHANNEL_ID = int(os.getenv("ADMIN_LOG_CHANNEL_ID") or 0)
APPROVE_ANNOUNCE_CHANNEL_ID = int(os.getenv("APPROVE_ANNOUNCE_CHANNEL_ID") or 0)
TEAM_CHANNEL_CATEGORY_ID = int(os.getenv("TEAM_CHANNEL_CATEGORY_ID") or 0)
MATCH_CATEGORY_ID = int(os.getenv("MATCH_CATEGORY_ID") or 0)
ARCHIVE_CATEGORY_ID = int(os.getenv("ARCHIVE_CATEGORY_ID") or 0)
MATCH_EMBED_CHANNEL_ID = int(os.getenv("MATCH_EMBED_CHANNEL_ID") or 0)
LOGO_STORAGE_CHANNEL_ID = int(os.getenv("LOGO_STORAGE_CHANNEL_ID") or 0)
WELCOME_CHANNEL_ID = int(os.getenv("WELCOME_CHANNEL_ID") or 0)
ANNOUNCEMENT_CHANNEL_ID = int(os.getenv("ANNOUNCEMENT_CHANNEL_ID") or 0)
SELF_ROLES_CHANNEL_ID = int(os.getenv("SELF_ROLES_CHANNEL_ID") or 0)

# ═════════════════════════════════════════════════════════════════════════════
# Render Deployment & Keepalive
# ═════════════════════════════════════════════════════════════════════════════

RENDER_URL = os.getenv("RENDER_URL", "")
PORT = int(os.getenv("PORT", "8080"))
KEEPALIVE_INTERVAL = int(os.getenv("KEEPALIVE_INTERVAL", "300"))

# ═════════════════════════════════════════════════════════════════════════════
# Cloudinary (Optional - falls back to Discord if not set)
# ═════════════════════════════════════════════════════════════════════════════

CLOUDINARY_CLOUD_NAME = os.getenv("CLOUDINARY_CLOUD_NAME")
CLOUDINARY_API_KEY = os.getenv("CLOUDINARY_API_KEY")
CLOUDINARY_API_SECRET = os.getenv("CLOUDINARY_API_SECRET")

# ═════════════════════════════════════════════════════════════════════════════
# Helper Partner API (optional automatic base screenshots)
# ═════════════════════════════════════════════════════════════════════════════

HELPER_API_ENABLED = os.getenv("HELPER_API_ENABLED", "false").strip().lower() in ("true", "1", "yes")
HELPER_API_BASE_URL = os.getenv("HELPER_API_BASE_URL", "").strip().rstrip("/")
HELPER_API_KEY = os.getenv("HELPER_API_KEY", "").strip()
HELPER_API_CONFIGURED = all((HELPER_API_ENABLED, HELPER_API_BASE_URL, HELPER_API_KEY))
if HELPER_API_ENABLED and not HELPER_API_CONFIGURED:
    log.warning("Helper credentials missing. Manual screenshots remain available.")

try:
    HELPER_API_POLL_INTERVAL = max(5, int(os.getenv("HELPER_API_POLL_INTERVAL", "5")))
except ValueError:
    HELPER_API_POLL_INTERVAL = 5

# ═════════════════════════════════════════════════════════════════════════════
# Logging
# ═════════════════════════════════════════════════════════════════════════════

LOG_LEVEL = os.getenv("LOG_LEVEL", "INFO")


def validate_config() -> bool:
    """Validate that all required configurations are set."""
    if not DISCORD_TOKEN:
        log.error("❌ DISCORD_TOKEN not set")
        return False
    
    if not DATABASE_URL:
        log.error("❌ DATABASE_URL not set")
        return False
    
    if not ADMIN_IDS:
        log.warning("⚠️  No ADMIN_IDS set - no one can create tournaments!")
    
    log.info("✅ Configuration validated successfully")
    return True

