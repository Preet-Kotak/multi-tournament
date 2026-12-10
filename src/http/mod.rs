use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::{Json, Router, routing::get};
use serde_json::json;
use sqlx::PgPool;
use tokio::net::TcpListener;
use tracing::{info, warn};

#[derive(Clone)]
pub struct HealthState {
    pub pool: PgPool,
    pub discord_ready: Arc<AtomicBool>,
    pub started_at: Instant,
}

async fn root_handler() -> &'static str {
    "Multi-Tournament Bot v2 (Rust) is online."
}

async fn health_handler() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "service": "tourney-bot",
            "version": env!("CARGO_PKG_VERSION"),
        })),
    )
}

async fn ready_handler(State(state): State<HealthState>) -> impl IntoResponse {
    let t0 = Instant::now();
    let db_ok = sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.pool)
        .await
        .is_ok();
    let db_latency_ms = t0.elapsed().as_millis() as u64;
    let active_timers: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM match_timers WHERE completed = FALSE")
            .fetch_one(&state.pool)
            .await
            .unwrap_or(0);
    let discord_ok = state.discord_ready.load(Ordering::Relaxed);
    let code = if db_ok && discord_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        code,
        Json(json!({
            "database": db_ok,
            "db_latency_ms": db_latency_ms,
            "discord_ready": discord_ok,
            "active_timers": active_timers,
            "uptime_seconds": state.started_at.elapsed().as_secs(),
        })),
    )
}

async fn metrics_handler(State(state): State<HealthState>) -> impl IntoResponse {
    let t0 = Instant::now();
    let db_ok = sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.pool)
        .await
        .is_ok();
    let db_latency_ms = t0.elapsed().as_millis() as u64;
    let active_timers: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM match_timers WHERE completed = FALSE")
            .fetch_one(&state.pool)
            .await
            .unwrap_or(0);
    let active_tournaments: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tournaments WHERE is_deleted = FALSE AND status IN ('active', 'qualifier', 'registration')")
        .fetch_one(&state.pool)
        .await
        .unwrap_or(0);
    let active_matches: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM matches WHERE status IN ('pending', 'scheduled', 'active')",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or(0);

    (
        StatusCode::OK,
        Json(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "uptime_seconds": state.started_at.elapsed().as_secs(),
            "database_ok": db_ok,
            "db_latency_ms": db_latency_ms,
            "gateway_ready": state.discord_ready.load(Ordering::Relaxed),
            "active_timers": active_timers,
            "active_tournaments": active_tournaments,
            "active_matches": active_matches,
        })),
    )
}

pub async fn start_http_server(port: u16, state: HealthState) -> anyhow::Result<()> {
    let app = Router::new()
        .route("/", get(root_handler))
        .route("/health", get(health_handler))
        .route("/ready", get(ready_handler))
        .route("/metrics", get(metrics_handler))
        .with_state(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = TcpListener::bind(addr).await?;
    info!(%addr, "HTTP health server listening");

    axum::serve(listener, app).await?;
    Ok(())
}

/// Optional Render keepalive self-pinger (useful alongside an external monitor).
pub async fn run_keepalive_loop(render_url: String, interval_secs: u64, http: reqwest::Client) {
    tokio::time::sleep(Duration::from_secs(30)).await;
    let url = format!("{render_url}/health");
    info!(%url, interval_secs, "Render keepalive loop started");

    loop {
        match http.get(&url).timeout(Duration::from_secs(10)).send().await {
            Ok(resp) => tracing::debug!(status = %resp.status(), "Keepalive ping"),
            Err(e) => warn!(error = %e, "Keepalive ping failed"),
        }
        tokio::time::sleep(Duration::from_secs(interval_secs)).await;
    }
}
