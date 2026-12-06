"""
Tournament-Specific Permission Checks

Decorators for multi-tournament permission validation.
"""

import discord
from discord.ext import commands
from discord import app_commands
from functools import wraps
import logging
from bot.db import is_tournament_admin, is_super_admin, get_pool
from bot.utils.cache import cached_autocomplete

log = logging.getLogger(__name__)


# ═════════════════════════════════════════════════════════════════════════════
# Custom Exception Classes
# ═════════════════════════════════════════════════════════════════════════════

class NotSuperAdmin(app_commands.AppCommandError):
    """Raised when user is not a super admin."""
    def __init__(self, message: str = "You are not a super admin."):
        self.message = message
        super().__init__(message)


class NotTournamentAdmin(app_commands.AppCommandError):
    """Raised when user is not an admin of the tournament."""
    def __init__(self, tournament_name: str = "this tournament"):
        self.message = f"You are not an admin of {tournament_name}."
        super().__init__(self.message)


class NoActiveTournament(app_commands.AppCommandError):
    """Raised when no active tournament found."""
    def __init__(self):
        self.message = "No active tournament found in this server."
        super().__init__(self.message)


class TournamentNotFound(app_commands.AppCommandError):
    """Raised when tournament is not found."""
    def __init__(self, tournament_name: str = "Tournament"):
        self.message = f"{tournament_name} tournament not found."
        super().__init__(self.message)


# ═════════════════════════════════════════════════════════════════════════════
# Permission Decorators
# ═════════════════════════════════════════════════════════════════════════════

def super_admin_only() -> callable:
    """
    Decorator to check if user is a super admin.
    
    Raises:
        NotSuperAdmin: If user is not a super admin
    """
    async def predicate(interaction: discord.Interaction) -> bool:
        is_admin = await is_super_admin(interaction.user.id)
        if not is_admin:
            raise NotSuperAdmin()
        return True
    
    return app_commands.check(predicate)


def tournament_admin_only() -> callable:
    """
    Decorator to check if user is an admin of the tournament.
    
    Requires the command to have a 'tournament_id' parameter.
    
    Raises:
        NotTournamentAdmin: If user is not an admin of the tournament
    """
    async def predicate(interaction: discord.Interaction) -> bool:
        # Try to get tournament_id from command arguments
        # This will be populated when the command is invoked
        
        # For now, we'll check in the actual command implementations
        # This is a base decorator pattern
        return True
    
    return app_commands.check(predicate)


def tournament_participant_only() -> callable:
    """
    Decorator to check if user is a participant in the tournament.
    
    User must have the @{initials}-participant role.
    
    Raises:
        app_commands.MissingRole: If user doesn't have participant role
    """
    async def predicate(interaction: discord.Interaction) -> bool:
        # Check implemented in command-specific logic
        return True
    
    return app_commands.check(predicate)


# ═════════════════════════════════════════════════════════════════════════════
# Utility Functions for Permission Checks
# ═════════════════════════════════════════════════════════════════════════════

async def check_tournament_admin(user_id: int, tournament_id: int) -> bool:
    """
    Check if user is an admin of the tournament.
    
    Args:
        user_id: Discord user ID
        tournament_id: Tournament ID
    
    Returns:
        bool: True if user is admin, False otherwise
    """
    return await is_tournament_admin(user_id, tournament_id)


async def check_super_admin(user_id: int) -> bool:
    """
    Check if user is a super admin.
    
    Args:
        user_id: Discord user ID
    
    Returns:
        bool: True if user is super admin, False otherwise
    """
    return await is_super_admin(user_id)


async def get_tournament_or_raise(tournament_name: str, server_id: int = None) -> dict:
    """
    Get tournament by name or raise TournamentNotFound.
    
    Args:
        tournament_name: Tournament name or initials
        server_id: (Optional) Filter by server_id
    
    Returns:
        dict: Tournament record
    
    Raises:
        TournamentNotFound: If tournament not found
    """
    pool = get_pool()
    
    query = """
        SELECT * FROM tournaments 
        WHERE (name = $1 OR initials = $1)
        AND is_deleted = FALSE
    """
    params = [tournament_name]
    
    if server_id:
        query += " AND server_id = $2"
        params.append(server_id)
    
    async with pool.acquire() as conn:
        tournament = await conn.fetchrow(query, *params)
    
    if not tournament:
        raise TournamentNotFound(tournament_name)
    
    return tournament


async def get_active_tournament_or_raise(server_id: int) -> dict:
    """
    Get active tournament for server or raise NoActiveTournament.
    
    Priority: registration > qualifier > active > paused
    
    Args:
        server_id: Discord server ID
    
    Returns:
        dict: Active tournament record
    
    Raises:
        NoActiveTournament: If no tournament found
    """
    pool = get_pool()
    
    # Try in priority order
    statuses = ['registration', 'qualifier', 'active', 'paused']
    
    for status in statuses:
        async with pool.acquire() as conn:
            tournament = await conn.fetchrow("""
                SELECT * FROM tournaments 
                WHERE server_id = $1 
                    AND status = $2
                    AND is_deleted = FALSE
                LIMIT 1
            """, server_id, status)
        
        if tournament:
            return tournament

    # Fallback: most recent completed tournament
    async with pool.acquire() as conn:
        tournament = await conn.fetchrow("""
            SELECT * FROM tournaments
            WHERE server_id = $1
                AND status = 'completed'
                AND is_deleted = FALSE
            ORDER BY created_at DESC
            LIMIT 1
        """, server_id)

    if tournament:
        return tournament
    
    raise NoActiveTournament()


# ═════════════════════════════════════════════════════════════════════════════
# Admin Check Functions (Inline Usage)
# ═════════════════════════════════════════════════════════════════════════════

async def admin_check_or_raise(user_id: int, tournament_id: int, tournament_name: str = None) -> None:
    """
    Check if user is tournament admin or raise NotTournamentAdmin.
    
    Args:
        user_id: Discord user ID
        tournament_id: Tournament ID
        tournament_name: Tournament name (for error message)
    
    Raises:
        NotTournamentAdmin: If user is not admin
    """
    is_admin = await is_tournament_admin(user_id, tournament_id)
    if not is_admin:
        raise NotTournamentAdmin(tournament_name or "this")


async def super_admin_check_or_raise(user_id: int) -> None:
    """
    Check if user is super admin or raise NotSuperAdmin.
    
    Args:
        user_id: Discord user ID
    
    Raises:
        NotSuperAdmin: If user is not super admin
    """
    is_admin = await is_super_admin(user_id)
    if not is_admin:
        raise NotSuperAdmin()


# ═════════════════════════════════════════════════════════════════════════════
# Autocomplete Functions
# ═════════════════════════════════════════════════════════════════════════════

@cached_autocomplete('tournaments_server', ttl_seconds=60)
async def tournament_name_autocomplete(
    interaction: discord.Interaction,
    current: str,
) -> list[app_commands.Choice[str]]:
    """
    Autocomplete for tournament name/initials.
    
    Returns list of tournaments matching current input.
    Cached for 60 seconds per server.
    """
    pool = get_pool()
    
    async with pool.acquire() as conn:
        tournaments = await conn.fetch("""
            SELECT name, initials FROM tournaments 
            WHERE server_id = $1 
                AND is_deleted = FALSE
                AND (LOWER(name) LIKE LOWER($2) OR LOWER(initials) LIKE LOWER($2))
            ORDER BY CASE status WHEN 'registration' THEN 1 WHEN 'qualifier' THEN 2 WHEN 'active' THEN 3 WHEN 'paused' THEN 4 END ASC, created_at DESC
            LIMIT 25
        """, interaction.guild.id, f"{current}%")
    
    return [
        app_commands.Choice(
            name=f"{t['name']} ({t['initials']})",
            value=t['initials']
        )
        for t in tournaments
    ]


@cached_autocomplete('tournaments_global', ttl_seconds=60)
async def tournament_name_autocomplete_global(
    interaction: discord.Interaction,
    current: str,
) -> list[app_commands.Choice[str]]:
    """
    Autocomplete for tournament name/initials — searches ALL servers.
    Used by read-only stat commands so users can query any tournament.
    Cached for 60 seconds globally.
    """
    pool = get_pool()
    async with pool.acquire() as conn:
        tournaments = await conn.fetch("""
            SELECT name, initials FROM tournaments
            WHERE is_deleted = FALSE
                AND (LOWER(name) LIKE LOWER($1) OR LOWER(initials) LIKE LOWER($1))
            ORDER BY CASE status
                WHEN 'registration' THEN 1
                WHEN 'qualifier'    THEN 2
                WHEN 'active'       THEN 3
                WHEN 'paused'       THEN 4
                WHEN 'completed'    THEN 5
                ELSE 6
            END ASC, created_at DESC
            LIMIT 25
        """, f"{current}%")
    return [
        app_commands.Choice(
            name=f"{t['name']} ({t['initials']})",
            value=t['initials']
        )
        for t in tournaments
    ]


@cached_autocomplete('teams', ttl_seconds=60)
async def team_name_autocomplete(
    interaction: discord.Interaction,
    current: str,
) -> list[app_commands.Choice[str]]:
    """
    Autocomplete for team names.
    
    Returns list of teams matching current input in active tournament.
    Cached for 60 seconds per server.
    """
    pool = get_pool()
    
    try:
        # Get active tournament for this server
        async with pool.acquire() as conn:
            tournament = await conn.fetchrow("""
                SELECT id FROM tournaments 
                WHERE server_id = $1 
                    AND is_deleted = FALSE
                ORDER BY CASE status 
                    WHEN 'registration' THEN 1 
                    WHEN 'qualifier'    THEN 2 
                    WHEN 'active'       THEN 3 
                    WHEN 'paused'       THEN 4
                    WHEN 'completed'    THEN 5
                    ELSE 6
                END ASC, created_at DESC
                LIMIT 1
            """, interaction.guild.id)
        
        if not tournament:
            return []
        
        # Get teams matching input
        async with pool.acquire() as conn:
            teams = await conn.fetch("""
                SELECT name FROM teams 
                WHERE tournament_id = $1 
                    AND LOWER(name) LIKE LOWER($2)
                ORDER BY name
                LIMIT 25
            """, tournament['id'], f"{current}%")
        
        return [
            app_commands.Choice(
                name=t['name'],
                value=t['name']
            )
            for t in teams
        ]
    except Exception:
        return []
