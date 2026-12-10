use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::watch;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use tourney_bot::config::Config;
use tourney_bot::db;
use tourney_bot::discord::{self, BotData};
use tourney_bot::http::{HealthState, run_keepalive_loop, start_http_server};
use tourney_bot::services::cache::BotCaches;
use tourney_bot::services::scheduler::run_scheduler;

#[tokio::main]
async fn main() -> Result<()> {
    let filter = std::env::var("LOG_LEVEL")
        .ok()
        .and_then(|s| EnvFilter::try_new(s).ok())
        .unwrap_or_else(|| EnvFilter::new("info,sqlx=warn,serenity=warn,hyper=warn"));

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .init();

    info!(
        version = env!("CARGO_PKG_VERSION"),
        "Starting Multi-Tournament Bot (Rust)"
    );

    let config = Config::from_env()?;
    let pool = db::init_pool(&config.database_url).await?;
    db::setup_schema(&pool, &config.admin_ids).await?;

    let discord_ready = Arc::new(AtomicBool::new(false));
    let http_client = reqwest::Client::builder()
        .pool_max_idle_per_host(2)
        .timeout(Duration::from_secs(30))
        .build()?;

    let started_at = std::time::Instant::now();
    // Bind Render health HTTP server immediately so Render port scan passes fast.
    let health_state = HealthState {
        pool: pool.clone(),
        discord_ready: discord_ready.clone(),
        started_at,
    };
    let port = config.port;
    tokio::spawn(async move {
        if let Err(e) = start_http_server(port, health_state).await {
            error!(error = %e, "HTTP health server exited unexpectedly");
        }
    });

    if let Some(render_url) = config.render_url.clone() {
        let interval = config.keepalive_interval_secs;
        let client = http_client.clone();
        tokio::spawn(async move {
            run_keepalive_loop(render_url, interval, client).await;
        });
    }

    let bot_data = BotData {
        pool: pool.clone(),
        config: config.clone(),
        caches: BotCaches::new(),
        http_client: http_client.clone(),
        discord_ready: discord_ready.clone(),
        started_at,
    };

    let (discord_http, mut client) = discord::register_and_run_bot(bot_data).await?;
    let shard_manager = client.shard_manager.clone();

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let sched_pool = pool.clone();
    let sched_handle = tokio::spawn(async move {
        run_scheduler(discord_http, sched_pool, http_client, shutdown_rx).await;
    });

    // Graceful shutdown handler for SIGTERM (Render redeploy/spin-down) & SIGINT (Ctrl+C).
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        info!("Shutdown signal received — closing Discord shards & scheduler");
        let _ = shutdown_tx.send(true);
        shard_manager.shutdown_all().await;
    });

    if let Err(e) = client.start().await {
        error!(error = %e, "Discord client terminated with error");
    }

    let _ = sched_handle.await;
    pool.close().await;
    info!("Clean shutdown complete");
    Ok(())
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
