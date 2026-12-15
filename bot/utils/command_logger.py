"""
Command logging utilities for auditing command usage.
"""

from bot.db import get_pool
import logging

log = logging.getLogger(__name__)


async def log_command(
    user_id: int,
    username: str,
    command_name: str,
    tournament_id: int = None,
    guild_id: int = None,
    success: bool = True,
    error_message: str = None
) -> None:
    """Log a command execution to the database for auditing."""
    
    try:
        pool = get_pool()
        async with pool.acquire() as conn:
            await conn.execute("""
                INSERT INTO command_logs (user_id, username, command_name, tournament_id, guild_id, success, error_message)
                VALUES ($1, $2, $3, $4, $5, $6, $7)
            """, user_id, username, command_name, tournament_id, guild_id, success, error_message)
    except Exception as e:
        log.warning(f"Failed to log command {command_name}: {e}")


async def get_command_logs(
    user_id: int = None,
    command_name: str = None,
    tournament_id: int = None,
    limit: int = 100
) -> list:
    """Retrieve command logs with optional filtering."""
    
    try:
        pool = get_pool()
        async with pool.acquire() as conn:
            query = "SELECT * FROM command_logs WHERE 1=1"
            params = []
            
            if user_id:
                query += " AND user_id = $" + str(len(params) + 1)
                params.append(user_id)
            
            if command_name:
                query += " AND command_name = $" + str(len(params) + 1)
                params.append(command_name)
            
            if tournament_id:
                query += " AND tournament_id = $" + str(len(params) + 1)
                params.append(tournament_id)
            
            query += " ORDER BY used_at DESC LIMIT $" + str(len(params) + 1)
            params.append(limit)
            
            return await conn.fetch(query, *params)
    except Exception as e:
        log.error(f"Failed to retrieve command logs: {e}")
        return []
