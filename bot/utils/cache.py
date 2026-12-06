"""
Autocomplete Cache Manager

Caches tournament, team, match, and district data to reduce database queries
and prevent Discord API rate limiting.

Cache invalidation strategy:
- Tournament/Team data: 60 seconds (rarely changes during active use)
- Match data: 30 seconds (changes during active matches)
- District data: 300 seconds (static per tournament)
"""

import asyncio
import logging
from typing import Optional, Any, Callable
from datetime import datetime, timedelta
from functools import wraps

log = logging.getLogger(__name__)


class CacheEntry:
    """Single cache entry with TTL."""
    
    def __init__(self, value: Any, ttl_seconds: int):
        self.value = value
        self.expires_at = datetime.now() + timedelta(seconds=ttl_seconds)
    
    def is_expired(self) -> bool:
        return datetime.now() >= self.expires_at


class AutocompleteCache:
    """
    Thread-safe cache for autocomplete data.
    
    Cache keys are tuples: (cache_type, guild_id, *additional_keys)
    """
    
    def __init__(self):
        self._cache: dict[tuple, CacheEntry] = {}
        self._lock = asyncio.Lock()
        self._stats = {
            'hits': 0,
            'misses': 0,
            'invalidations': 0,
        }
    
    async def get(self, key: tuple) -> Optional[Any]:
        """Get cached value if exists and not expired."""
        async with self._lock:
            entry = self._cache.get(key)
            if entry and not entry.is_expired():
                self._stats['hits'] += 1
                return entry.value
            
            # Clean up expired entry
            if entry:
                del self._cache[key]
            
            self._stats['misses'] += 1
            return None
    
    async def set(self, key: tuple, value: Any, ttl_seconds: int):
        """Store value in cache with TTL."""
        async with self._lock:
            self._cache[key] = CacheEntry(value, ttl_seconds)
    
    async def invalidate(self, pattern: Optional[tuple] = None):
        """
        Invalidate cache entries.
        
        If pattern is None, clears entire cache.
        If pattern is provided, only clears keys starting with that pattern.
        """
        async with self._lock:
            if pattern is None:
                count = len(self._cache)
                self._cache.clear()
                self._stats['invalidations'] += count
                log.info(f"🗑️  Cleared entire autocomplete cache ({count} entries)")
            else:
                to_delete = [k for k in self._cache.keys() if k[:len(pattern)] == pattern]
                for key in to_delete:
                    del self._cache[key]
                self._stats['invalidations'] += len(to_delete)
                if to_delete:
                    log.debug(f"🗑️  Invalidated {len(to_delete)} cache entries matching {pattern}")
    
    async def cleanup_expired(self):
        """Remove all expired entries (periodic cleanup task)."""
        async with self._lock:
            expired = [k for k, v in self._cache.items() if v.is_expired()]
            for key in expired:
                del self._cache[key]
            if expired:
                log.debug(f"🧹 Cleaned up {len(expired)} expired cache entries")
    
    def get_stats(self) -> dict:
        """Get cache statistics."""
        total = self._stats['hits'] + self._stats['misses']
        hit_rate = (self._stats['hits'] / total * 100) if total > 0 else 0
        return {
            **self._stats,
            'size': len(self._cache),
            'hit_rate': f"{hit_rate:.1f}%",
        }


# Global cache instance
_cache = AutocompleteCache()


def get_cache() -> AutocompleteCache:
    """Get the global autocomplete cache instance."""
    return _cache


async def start_cleanup_task():
    """Background task to clean up expired cache entries every 5 minutes."""
    cache = get_cache()
    while True:
        await asyncio.sleep(300)  # 5 minutes
        await cache.cleanup_expired()
        stats = cache.get_stats()
        log.info(f"📊 Cache stats: {stats}")


def cached_autocomplete(cache_type: str, ttl_seconds: int = 60):
    """
    Decorator for caching autocomplete functions.
    
    Usage:
        @cached_autocomplete('tournaments', ttl_seconds=60)
        async def tournament_autocomplete(interaction, current):
            # Your expensive DB query here
            pass
    
    Args:
        cache_type: Identifier for this cache type (e.g., 'tournaments', 'teams')
        ttl_seconds: Time-to-live in seconds
    """
    def decorator(func: Callable):
        @wraps(func)
        async def wrapper(interaction, current: str):
            # Build cache key: (type, guild_id, search_term)
            # Normalize search term to avoid cache fragmentation
            normalized_search = current.lower().strip()[:20]  # Limit to 20 chars
            cache_key = (cache_type, interaction.guild_id if interaction.guild else 0, normalized_search)
            
            cache = get_cache()
            
            # Try to get from cache
            cached_result = await cache.get(cache_key)
            if cached_result is not None:
                log.debug(f"✅ Cache hit: {cache_type} for '{normalized_search}'")
                return cached_result
            
            # Cache miss - call the actual function
            log.debug(f"❌ Cache miss: {cache_type} for '{normalized_search}'")
            result = await func(interaction, current)
            
            # Store in cache
            await cache.set(cache_key, result, ttl_seconds)
            
            return result
        
        return wrapper
    return decorator


async def invalidate_tournament_cache(guild_id: Optional[int] = None):
    """Invalidate tournament-related caches for a specific guild or all guilds."""
    cache = get_cache()
    if guild_id:
        await cache.invalidate(('tournaments', guild_id))
        await cache.invalidate(('teams', guild_id))
        await cache.invalidate(('matches', guild_id))
    else:
        await cache.invalidate(('tournaments',))
        await cache.invalidate(('teams',))
        await cache.invalidate(('matches',))


async def invalidate_match_cache(guild_id: Optional[int] = None):
    """Invalidate match-related caches."""
    cache = get_cache()
    if guild_id:
        await cache.invalidate(('matches', guild_id))
    else:
        await cache.invalidate(('matches',))


async def invalidate_team_cache(guild_id: Optional[int] = None):
    """Invalidate team-related caches."""
    cache = get_cache()
    if guild_id:
        await cache.invalidate(('teams', guild_id))
    else:
        await cache.invalidate(('teams',))
