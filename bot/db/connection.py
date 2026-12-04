"""
Database Connection Management

Handles PostgreSQL connection pool setup and teardown for multi-tournament system.
"""

import asyncpg
import ssl
import logging
from typing import Optional

log = logging.getLogger(__name__)

# Global connection pool
pool: Optional[asyncpg.Pool] = None


async def init_db(database_url: str) -> None:
    """
    Initialize database connection pool.
    
    Args:
        database_url: PostgreSQL connection string (e.g., from Supabase)
    
    Raises:
        RuntimeError: If connection fails
    """
    global pool
    
    if not database_url:
        raise RuntimeError("DATABASE_URL is not set in environment variables.")
    
    try:
        log.info("Attempting to connect to database...")
        
        # Supabase requires SSL
        ssl_context = ssl.create_default_context()
        ssl_context.check_hostname = False
        ssl_context.verify_mode = ssl.CERT_NONE
        
        pool = await asyncpg.create_pool(
            database_url,
            statement_cache_size=0,  # Disable caching for compatibility
            min_size=1,
            max_size=10,
            ssl=ssl_context
        )
        
        log.info("✅ Successfully connected to PostgreSQL (Supabase).")
        
    except asyncpg.InvalidPasswordError as e:
        log.error("❌ Database authentication failed. Check DATABASE_URL credentials.")
        raise RuntimeError(f"Database authentication failed: {e}") from e
    except asyncpg.CannotConnectNowError as e:
        log.error("❌ Database connection failed. Check network and server status.")
        raise RuntimeError(f"Database connection failed: {e}") from e
    except Exception as e:
        log.error(f"❌ Database initialization failed: {e}")
        raise RuntimeError(f"Database connection failed: {e}") from e


async def close_db() -> None:
    """Close database connection pool on shutdown."""
    global pool
    
    if pool:
        await pool.close()
        log.info("✅ Database connection closed.")
        pool = None


def get_pool() -> asyncpg.Pool:
    """
    Get the global connection pool.
    
    Returns:
        asyncpg.Pool: Active connection pool
    
    Raises:
        RuntimeError: If pool not initialized
    """
    if not pool:
        raise RuntimeError("Database pool not initialized. Call init_db() first.")
    return pool
