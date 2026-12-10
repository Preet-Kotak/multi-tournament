pub mod models;
pub mod queries;

use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tracing::{info, warn};

/// Initialize a Render/Supabase-friendly PostgreSQL connection pool.
///
/// Key optimizations:
/// - `statement_cache_capacity(0)`: compatible with Supabase PgBouncer transaction mode.
/// - Small bounded pool (`1..5` connections) to conserve Render RAM & Supabase slots.
/// - Pure-Rust `rustls` TLS (compiled in `sqlx` features).
pub async fn init_pool(database_url: &str) -> Result<PgPool> {
    let connect_options = PgConnectOptions::from_str(database_url)
        .context("Invalid DATABASE_URL format")?
        .statement_cache_capacity(0);

    let pool = PgPoolOptions::new()
        .min_connections(1)
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(10))
        .idle_timeout(Duration::from_secs(300))
        .connect_with(connect_options)
        .await
        .context("Failed to connect to PostgreSQL")?;

    info!("Connected to PostgreSQL pool (max_connections=5)");
    Ok(pool)
}

/// Run idempotent SQL migrations and synchronize super admins from configuration.
pub async fn setup_schema(pool: &PgPool, admin_ids: &[i64]) -> Result<()> {
    sqlx::migrate!("./migrations")
        .run(pool)
        .await
        .context("Failed to apply database migrations")?;

    if admin_ids.is_empty() {
        warn!("ADMIN_IDS is empty; no super admins seeded from environment");
    } else {
        for &user_id in admin_ids {
            sqlx::query(
                "INSERT INTO super_admins (user_id) VALUES ($1) ON CONFLICT (user_id) DO NOTHING",
            )
            .bind(user_id)
            .execute(pool)
            .await
            .context("Failed to seed super_admins")?;
        }
        info!(count = admin_ids.len(), "Super admins synced from config");
    }

    Ok(())
}
