"""Utilities package for multi-tournament system."""

from bot.utils.tournament_checks import (
    NotSuperAdmin,
    NotTournamentAdmin,
    NoActiveTournament,
    TournamentNotFound,
    super_admin_only,
    tournament_admin_only,
    tournament_participant_only,
    check_tournament_admin,
    check_super_admin,
    get_tournament_or_raise,
    get_active_tournament_or_raise,
    admin_check_or_raise,
    super_admin_check_or_raise,
    tournament_name_autocomplete,
    tournament_name_autocomplete_global,
    team_name_autocomplete,
)

__all__ = [
    "NotSuperAdmin",
    "NotTournamentAdmin",
    "NoActiveTournament",
    "TournamentNotFound",
    "super_admin_only",
    "tournament_admin_only",
    "tournament_participant_only",
    "check_tournament_admin",
    "check_super_admin",
    "get_tournament_or_raise",
    "get_active_tournament_or_raise",
    "admin_check_or_raise",
    "super_admin_check_or_raise",
    "tournament_name_autocomplete",
    "tournament_name_autocomplete_global",
    "team_name_autocomplete",
]
