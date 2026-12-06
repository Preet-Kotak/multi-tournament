"""
Shared Discord API helpers with caching to prevent rate limiting.
"""
import discord
import logging
from typing import Optional
import asyncio
from datetime import datetime, timedelta

log = logging.getLogger(__name__)


# User cache: {user_id: (display_name, expires_at)}
_user_cache: dict[int, tuple[str, datetime]] = {}
_cache_lock = asyncio.Lock()
_USER_CACHE_TTL_SECONDS = 300  # 5 minutes


async def get_username(bot: discord.Client, user_id: int, guild: Optional[discord.Guild] = None) -> str:
    """
    Return the best available display name for a user.
    If a guild is provided, tries the server nickname first (guild.get_member),
    then falls back to fetching the global user. Falls back to raw ID on failure.
    
    Cached for 5 minutes to prevent Discord API spam.
    """
    # Always prefer guild member if available (not cached, but get_member is local)
    if guild:
        member = guild.get_member(user_id)
        if member:
            return member.display_name
    
    # Check cache
    async with _cache_lock:
        if user_id in _user_cache:
            cached_name, expires_at = _user_cache[user_id]
            if datetime.now() < expires_at:
                return cached_name
            else:
                # Expired, remove
                del _user_cache[user_id]
    
    # Cache miss - fetch from API
    try:
        user = await bot.fetch_user(user_id)
        display_name = user.display_name or user.name
        
        # Store in cache
        async with _cache_lock:
            expires_at = datetime.now() + timedelta(seconds=_USER_CACHE_TTL_SECONDS)
            _user_cache[user_id] = (display_name, expires_at)
        
        return display_name
    except Exception as e:
        log.warning(f"Could not fetch user {user_id}: {e}")
        return str(user_id)


def player_link(user_id: int, display_name: str) -> str:
    """Format a player as a clickable hyperlink."""
    return f"[{display_name}](<https://discord.com/users/{user_id}>)"


async def fetch_player_link(bot: discord.Client, user_id: int, guild: Optional[discord.Guild] = None) -> str:
    """Fetch display name and return a formatted hyperlink in one call.
    Pass guild to prefer the server nickname over the global username.
    
    Cached for 5 minutes to prevent Discord API rate limiting."""
    name = await get_username(bot, user_id, guild=guild)
    return player_link(user_id, name)


async def clear_user_cache():
    """Clear the user cache (useful for testing or manual refresh)."""
    async with _cache_lock:
        _user_cache.clear()
        log.info("🗑️  Cleared user display name cache")
