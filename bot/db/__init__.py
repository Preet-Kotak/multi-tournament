"""Database package for multi-tournament system."""

from bot.db.connection import init_db, close_db, get_pool
from bot.db.models import (
    setup_schema,
    get_active_tournament_in_server,
    get_latest_tournament_in_server,
    is_tournament_admin,
    is_super_admin,
    can_view_qualifier_scores,
)

__all__ = [
    "init_db",
    "close_db",
    "get_pool",
    "setup_schema",
    "get_active_tournament_in_server",
    "get_latest_tournament_in_server",
    "is_tournament_admin",
    "is_super_admin",
    "can_view_qualifier_scores",
]
