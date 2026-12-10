use std::env;

use anyhow::{Context, Result};
use tracing::info;

/// Application configuration loaded from environment variables / `.env`.
#[derive(Debug, Clone)]
pub struct Config {
    pub discord_token: String,
    pub database_url: String,
    pub admin_ids: Vec<i64>,
    pub guild_ids: Vec<u64>,
    pub port: u16,
    pub render_url: Option<String>,
    pub keepalive_interval_secs: u64,
    pub cloudinary_cloud_name: Option<String>,
    pub cloudinary_api_key: Option<String>,
    pub cloudinary_api_secret: Option<String>,
}

impl Config {
    /// Load configuration from `.env` (if present) and environment variables.
    pub fn from_env() -> Result<Self> {
        let _ = dotenvy::dotenv();

        let discord_token = env::var("DISCORD_TOKEN")
            .context("DISCORD_TOKEN must be set in environment or .env")?;
        if discord_token.trim().is_empty() {
            anyhow::bail!("DISCORD_TOKEN cannot be empty");
        }

        let database_url =
            env::var("DATABASE_URL").context("DATABASE_URL must be set in environment or .env")?;
        if database_url.trim().is_empty() {
            anyhow::bail!("DATABASE_URL cannot be empty");
        }

        let admin_ids = parse_id_list::<i64>(&env::var("ADMIN_IDS").unwrap_or_default());
        let guild_ids = parse_id_list::<u64>(&env::var("GUILD_ID").unwrap_or_default());

        let port = env::var("PORT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(8080);

        let render_url = env::var("RENDER_URL")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty() && !s.contains("example.onrender.com"));

        let keepalive_interval_secs = env::var("KEEPALIVE_INTERVAL")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(300)
            .max(30);

        let cloudinary_cloud_name = non_empty_env("CLOUDINARY_CLOUD_NAME");
        let cloudinary_api_key = non_empty_env("CLOUDINARY_API_KEY");
        let cloudinary_api_secret = non_empty_env("CLOUDINARY_API_SECRET");

        info!(
            super_admins = admin_ids.len(),
            guild_sync_targets = guild_ids.len(),
            port,
            render_keepalive = render_url.is_some(),
            cloudinary = cloudinary_cloud_name.is_some()
                && cloudinary_api_key.is_some()
                && cloudinary_api_secret.is_some(),
            "Configuration loaded"
        );

        Ok(Self {
            discord_token,
            database_url,
            admin_ids,
            guild_ids,
            port,
            render_url,
            keepalive_interval_secs,
            cloudinary_cloud_name,
            cloudinary_api_key,
            cloudinary_api_secret,
        })
    }

    pub fn cloudinary_creds(&self) -> Option<(&str, &str, &str)> {
        match (
            self.cloudinary_cloud_name.as_deref(),
            self.cloudinary_api_key.as_deref(),
            self.cloudinary_api_secret.as_deref(),
        ) {
            (Some(c), Some(k), Some(s)) => Some((c, k, s)),
            _ => None,
        }
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_id_list<T: std::str::FromStr>(raw: &str) -> Vec<T> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<T>().ok())
        .collect()
}
