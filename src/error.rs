use thiserror::Error;

/// Unified application error type mapped to clean Discord error embeds.
#[derive(Debug, Error)]
pub enum BotError {
    #[error("Permission denied: {0}")]
    PermissionDenied(String),

    #[error("No active tournament found in this server.")]
    NoActiveTournament,

    #[error("Tournament `{0}` was not found.")]
    TournamentNotFound(String),

    #[error("Team `{0}` was not found.")]
    TeamNotFound(String),

    #[error("Match #{0} was not found in this tournament.")]
    MatchNotFound(i32),

    #[error("{0}")]
    Validation(String),

    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Discord API error: {0}")]
    Discord(#[from] serenity::Error),

    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("{0}")]
    Internal(#[from] anyhow::Error),
}

impl BotError {
    /// Short title suitable for a Discord embed header.
    pub fn title(&self) -> &'static str {
        match self {
            BotError::PermissionDenied(_) => "Permission Denied",
            BotError::NoActiveTournament => "No Active Tournament",
            BotError::TournamentNotFound(_) => "Tournament Not Found",
            BotError::TeamNotFound(_) => "Team Not Found",
            BotError::MatchNotFound(_) => "Match Not Found",
            BotError::Validation(_) => "Invalid Action",
            BotError::Database(_) => "Database Error",
            BotError::Discord(_) => "Discord Error",
            BotError::Http(_) => "Network Error",
            BotError::Internal(_) => "Unexpected Error",
        }
    }

    /// Concise user-facing message (hides raw internal DB/API stack details).
    pub fn user_message(&self) -> String {
        match self {
            BotError::Database(e) => {
                tracing::error!(error = %e, "Database error");
                "A database operation failed. Please try again in a moment.".to_string()
            }
            BotError::Discord(e) => {
                tracing::error!(error = %e, "Discord API error");
                "Discord rejected the request. Check bot permissions and try again.".to_string()
            }
            BotError::Http(e) => {
                tracing::error!(error = %e, "HTTP client error");
                "An external request failed. Please retry shortly.".to_string()
            }
            BotError::Internal(e) => {
                tracing::error!(error = %e, "Internal error");
                "Something went wrong. Please try again.".to_string()
            }
            other => other.to_string(),
        }
    }
}

pub type BotResult<T> = std::result::Result<T, BotError>;
