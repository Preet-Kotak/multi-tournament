pub mod commands;
pub mod components;
pub mod messages;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use poise::CreateReply;
use serenity::all::{
    ActivityData, AutocompleteChoice, CommandDataOption, CommandDataOptionValue, FullEvent,
    GatewayIntents, GuildId, Http,
};
use sha1::{Digest, Sha1};
use sqlx::PgPool;
use tracing::{error, info};

use crate::config::Config;
use crate::db::queries::{matches, teams, tournaments};
use crate::domain::districts::{DISTRICT_COUNT, DISTRICT_NAMES};
use crate::domain::schedule::autocomplete_timezones;
use crate::error::{BotError, BotResult};
use crate::services::cache::BotCaches;

pub struct BotData {
    pub pool: PgPool,
    pub config: Config,
    pub caches: BotCaches,
    pub http_client: reqwest::Client,
    pub discord_ready: Arc<AtomicBool>,
    pub started_at: Instant,
}

pub type Context<'a> = poise::Context<'a, BotData, BotError>;

/// Send a reply embed honoring `ephemeral`.
pub async fn send_embed(
    ctx: Context<'_>,
    embed: serenity::all::CreateEmbed,
    ephemeral: bool,
) -> BotResult<()> {
    ctx.send(CreateReply::default().embed(embed).ephemeral(ephemeral))
        .await?;
    Ok(())
}

/// Extract Discord guild ID or return a clear validation error.
pub fn require_guild(ctx: Context<'_>) -> BotResult<GuildId> {
    ctx.guild_id().ok_or_else(|| {
        BotError::Validation("This command can only be used inside a Discord server.".into())
    })
}

/// Verify caller is a super admin.
pub async fn require_super_admin(ctx: Context<'_>) -> BotResult<()> {
    let uid = ctx.author().id.get() as i64;
    if !tournaments::is_super_admin(&ctx.data().pool, uid).await? {
        return Err(BotError::PermissionDenied(
            "Only super admins can run this command.".into(),
        ));
    }
    Ok(())
}

/// Verify caller is either a tournament admin of `tournament_id` or a super admin.
pub async fn require_tournament_admin(
    ctx: Context<'_>,
    tournament_id: i32,
    tournament_name: &str,
) -> BotResult<()> {
    let uid = ctx.author().id.get() as i64;
    if !tournaments::is_admin_or_super(&ctx.data().pool, uid, tournament_id).await? {
        return Err(BotError::PermissionDenied(format!(
            "Only tournament admins of **{tournament_name}** can run this command."
        )));
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// Cached Autocomplete Handlers
// ─────────────────────────────────────────────────────────────────────────────

async fn cached_autocomplete<F, Fut>(
    ctx: Context<'_>,
    kind: &str,
    guild_scope: u64,
    extra_scope: &str,
    partial: &str,
    fetcher: F,
) -> Vec<AutocompleteChoice>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Vec<(String, String)>>,
{
    let norm: String = partial.trim().to_lowercase().chars().take(24).collect();
    let scope_norm = extra_scope.trim().to_lowercase();
    let key = (format!("{kind}:{scope_norm}"), guild_scope, norm);

    if let Some(items) = ctx.data().caches.autocomplete.get(&key).await {
        return items
            .into_iter()
            .map(|(n, v)| AutocompleteChoice::new(n, v))
            .collect();
    }

    let items = fetcher().await;
    ctx.data()
        .caches
        .autocomplete
        .insert(key, items.clone())
        .await;
    items
        .into_iter()
        .map(|(n, v)| AutocompleteChoice::new(n, v))
        .collect()
}

fn find_option_str(opts: &[CommandDataOption], target: &str) -> Option<String> {
    for opt in opts {
        match &opt.value {
            CommandDataOptionValue::SubCommand(sub)
            | CommandDataOptionValue::SubCommandGroup(sub) => {
                if let Some(v) = find_option_str(sub, target) {
                    return Some(v);
                }
            }
            _ if opt.name == target => {
                if let Some(s) = opt.value.as_str() {
                    let t = s.trim();
                    if !t.is_empty() {
                        return Some(t.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn sibling_option(ctx: Context<'_>, name: &str) -> Option<String> {
    if let poise::Context::Application(app) = ctx {
        find_option_str(&app.interaction.data.options, name)
    } else {
        None
    }
}

pub async fn ac_tournament(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    let gid = ctx.guild_id().map(|g| g.get()).unwrap_or(0);
    cached_autocomplete(ctx, "tour_server", gid, "", partial, || async move {
        let rows =
            tournaments::autocomplete_tournaments(&ctx.data().pool, Some(gid as i64), partial)
                .await;
        rows.into_iter()
            .map(|(name, init)| (format!("{name} ({init})"), init))
            .collect()
    })
    .await
}

pub async fn ac_tournament_global(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    cached_autocomplete(ctx, "tour_global", 0, "", partial, || async move {
        let rows = tournaments::autocomplete_tournaments(&ctx.data().pool, None, partial).await;
        rows.into_iter()
            .map(|(name, init)| (format!("{name} ({init})"), init))
            .collect()
    })
    .await
}

pub async fn ac_team(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    let gid = ctx.guild_id().map(|g| g.get()).unwrap_or(0);
    let tour_filter = sibling_option(ctx, "tournament");
    let match_filter = sibling_option(ctx, "match_id").and_then(|s| s.parse::<i32>().ok());
    let scope = format!(
        "{}:{}",
        tour_filter.as_deref().unwrap_or(""),
        match_filter.map(|m| m.to_string()).unwrap_or_default()
    );
    cached_autocomplete(ctx, "teams_all", gid, &scope, partial, || async move {
        teams::autocomplete_teams_scoped(
            &ctx.data().pool,
            gid as i64,
            partial,
            false,
            tour_filter.as_deref(),
            match_filter,
        )
        .await
    })
    .await
}

pub async fn ac_team_approved(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    let gid = ctx.guild_id().map(|g| g.get()).unwrap_or(0);
    let tour_filter = sibling_option(ctx, "tournament");
    let match_filter = sibling_option(ctx, "match_id").and_then(|s| s.parse::<i32>().ok());
    let scope = format!(
        "{}:{}",
        tour_filter.as_deref().unwrap_or(""),
        match_filter.map(|m| m.to_string()).unwrap_or_default()
    );
    cached_autocomplete(ctx, "teams_app", gid, &scope, partial, || async move {
        teams::autocomplete_teams_scoped(
            &ctx.data().pool,
            gid as i64,
            partial,
            true,
            tour_filter.as_deref(),
            match_filter,
        )
        .await
    })
    .await
}

pub async fn ac_match_all(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    let gid = ctx.guild_id().map(|g| g.get()).unwrap_or(0);
    let tour_filter = sibling_option(ctx, "tournament");
    let scope = tour_filter.clone().unwrap_or_default();
    cached_autocomplete(ctx, "match_all", gid, &scope, partial, || async move {
        matches::autocomplete_matches(
            &ctx.data().pool,
            Some(gid as i64),
            None,
            tour_filter.as_deref(),
            partial,
        )
        .await
    })
    .await
}

pub async fn ac_match_pending(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    let gid = ctx.guild_id().map(|g| g.get()).unwrap_or(0);
    let tour_filter = sibling_option(ctx, "tournament");
    let scope = tour_filter.clone().unwrap_or_default();
    cached_autocomplete(ctx, "match_pend", gid, &scope, partial, || async move {
        matches::autocomplete_matches(
            &ctx.data().pool,
            Some(gid as i64),
            Some(&["pending", "scheduled"]),
            tour_filter.as_deref(),
            partial,
        )
        .await
    })
    .await
}

pub async fn ac_match_active(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    let gid = ctx.guild_id().map(|g| g.get()).unwrap_or(0);
    let tour_filter = sibling_option(ctx, "tournament");
    let scope = tour_filter.clone().unwrap_or_default();
    cached_autocomplete(ctx, "match_act", gid, &scope, partial, || async move {
        matches::autocomplete_matches(
            &ctx.data().pool,
            Some(gid as i64),
            Some(&["active"]),
            tour_filter.as_deref(),
            partial,
        )
        .await
    })
    .await
}

pub async fn ac_match_active_or_done(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    let gid = ctx.guild_id().map(|g| g.get()).unwrap_or(0);
    let tour_filter = sibling_option(ctx, "tournament");
    let scope = tour_filter.clone().unwrap_or_default();
    cached_autocomplete(ctx, "match_act_done", gid, &scope, partial, || async move {
        matches::autocomplete_matches(
            &ctx.data().pool,
            Some(gid as i64),
            Some(&["active", "completed"]),
            tour_filter.as_deref(),
            partial,
        )
        .await
    })
    .await
}

pub async fn ac_match_completed_global(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    let tour_filter = sibling_option(ctx, "tournament");
    let scope = tour_filter.clone().unwrap_or_default();
    cached_autocomplete(ctx, "match_done_gl", 0, &scope, partial, || async move {
        matches::autocomplete_matches(
            &ctx.data().pool,
            None,
            Some(&["completed"]),
            tour_filter.as_deref(),
            partial,
        )
        .await
    })
    .await
}

pub async fn ac_timezone(_ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    autocomplete_timezones(partial)
        .into_iter()
        .map(|(n, v)| AutocompleteChoice::new(n, v))
        .collect()
}

pub async fn ac_district(_ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    let q = partial.trim().to_lowercase();
    (0..DISTRICT_COUNT)
        .filter_map(|d| {
            let label = format!("{d} - {}", DISTRICT_NAMES[d]);
            if q.is_empty() || label.to_lowercase().contains(&q) {
                Some(AutocompleteChoice::new(label, d.to_string()))
            } else {
                None
            }
        })
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// Framework & Error Handling
// ─────────────────────────────────────────────────────────────────────────────

async fn on_error(error: poise::FrameworkError<'_, BotData, BotError>) {
    match error {
        poise::FrameworkError::Command { error, ctx, .. } => {
            let embed = messages::err_embed(error.title(), error.user_message());
            let _ = ctx
                .send(CreateReply::default().embed(embed).ephemeral(true))
                .await;
        }
        poise::FrameworkError::ArgumentParse {
            error, input, ctx, ..
        } => {
            let msg = format!(
                "Invalid argument{}: `{error}`",
                input.map(|s| format!(" (`{s}`)")).unwrap_or_default()
            );
            let _ = ctx
                .send(
                    CreateReply::default()
                        .embed(messages::err_embed("Invalid Input", msg))
                        .ephemeral(true),
                )
                .await;
        }
        other => {
            if let Err(e) = poise::builtins::on_error(other).await {
                error!(error = %e, "Unhandled poise framework error");
            }
        }
    }
}

pub fn discord_intents() -> GatewayIntents {
    // Lean gateway intents for Render Free Tier: no MESSAGE_CONTENT needed (100% slash & components).
    GatewayIntents::GUILDS | GatewayIntents::GUILD_MEMBERS
}

pub async fn register_and_run_bot(data: BotData) -> anyhow::Result<(Arc<Http>, serenity::Client)> {
    let token = data.config.discord_token.clone();
    let guild_ids = data.config.guild_ids.clone();
    let ready_flag = data.discord_ready.clone();

    let all_commands = vec![
        commands::tournament::tournament(),
        commands::team::team(),
        commands::match_cmd::match_cmd(),
        commands::base::base(),
        commands::attack::attack(),
        commands::qualifier::qualifier(),
        commands::stats::stats(),
        commands::timezone::timezone(),
        commands::help::help(),
    ];

    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: all_commands,
            on_error: |err| Box::pin(on_error(err)),
            event_handler: |ctx, event, _framework, data| {
                Box::pin(async move {
                    if let FullEvent::InteractionCreate { interaction } = event {
                        match interaction {
                            serenity::all::Interaction::Component(comp) => {
                                components::handle_component_interaction(ctx, comp, data).await;
                            }
                            serenity::all::Interaction::Modal(modal) => {
                                components::handle_modal_interaction(ctx, modal, data).await;
                            }
                            _ => {}
                        }
                    }
                    Ok(())
                })
            },
            ..Default::default()
        })
        .setup(move |ctx, ready, framework| {
            Box::pin(async move {
                info!(user = %ready.user.tag(), "Logged into Discord gateway");

                let cmd_hash = compute_command_tree_hash(&framework.options().commands);
                let scope_key = if guild_ids.is_empty() {
                    "discord_commands_hash:global".to_string()
                } else {
                    format!(
                        "discord_commands_hash:{}",
                        guild_ids
                            .iter()
                            .map(u64::to_string)
                            .collect::<Vec<_>>()
                            .join(",")
                    )
                };
                let prev_hash: Option<String> =
                    sqlx::query_scalar("SELECT value FROM settings WHERE key = $1")
                        .bind(&scope_key)
                        .fetch_optional(&data.pool)
                        .await
                        .unwrap_or(None);

                if prev_hash.as_deref() == Some(cmd_hash.as_str()) {
                    info!(hash = %cmd_hash, "Slash command tree unchanged; skipping Discord REST sync");
                } else {
                    if guild_ids.is_empty() {
                        poise::builtins::register_globally(ctx, &framework.options().commands).await?;
                        info!("Registered global slash commands");
                    } else {
                        for gid in &guild_ids {
                            poise::builtins::register_in_guild(
                                ctx,
                                &framework.options().commands,
                                GuildId::new(*gid),
                            )
                            .await?;
                            info!(guild_id = gid, "Registered guild slash commands");
                        }
                    }
                    let _ = sqlx::query(
                        "INSERT INTO settings (key, value) VALUES ($1, $2)
                         ON CONFLICT (key) DO UPDATE SET value = $2, updated_at = NOW()",
                    )
                    .bind(&scope_key)
                    .bind(&cmd_hash)
                    .execute(&data.pool)
                    .await;
                }
                ctx.set_activity(Some(ActivityData::watching(
                    "Clan Capital Tournaments | /help",
                )));
                ready_flag.store(true, Ordering::Relaxed);
                Ok(data)
            })
        })
        .build();

    let client = serenity::Client::builder(&token, discord_intents())
        .framework(framework)
        .await?;

    // Minimize Serenity in-memory message cache for Render 512 MB RAM budget.
    client.cache.set_max_messages(0);
    let http = client.http.clone();

    Ok((http, client))
}

fn compute_command_tree_hash(commands: &[poise::Command<BotData, BotError>]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
    for cmd in commands {
        hash_command(&mut hasher, cmd);
    }
    hex::encode(hasher.finalize())
}

fn hash_command(hasher: &mut Sha1, cmd: &poise::Command<BotData, BotError>) {
    hasher.update(cmd.name.as_bytes());
    hasher.update(cmd.description.as_deref().unwrap_or("").as_bytes());
    for p in &cmd.parameters {
        hasher.update(p.name.as_bytes());
        hasher.update(p.description.as_deref().unwrap_or("").as_bytes());
        hasher.update([u8::from(p.required)]);
        for ch in &p.choices {
            hasher.update(ch.name.as_bytes());
        }
    }
    for sub in &cmd.subcommands {
        hash_command(hasher, sub);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_params_ordered(cmd: &poise::Command<BotData, BotError>, path: &str) {
        let mut seen_optional = false;
        assert!(
            cmd.parameters.len() <= 25,
            "`{path}` has {} parameters (>25 Discord limit)",
            cmd.parameters.len()
        );
        for p in &cmd.parameters {
            if !p.required {
                seen_optional = true;
            } else {
                assert!(
                    !seen_optional,
                    "Discord slash error in `{path}`: required option `{}` appears after an optional option!",
                    p.name
                );
            }
        }
        assert!(
            cmd.subcommands.len() <= 25,
            "`{path}` has {} subcommands (>25 Discord limit)",
            cmd.subcommands.len()
        );
        for sub in &cmd.subcommands {
            assert_params_ordered(sub, &format!("{path} {}", sub.name));
        }
    }

    #[test]
    fn all_commands_stay_within_discord_limits() {
        let cmds = vec![
            commands::tournament::tournament(),
            commands::team::team(),
            commands::match_cmd::match_cmd(),
            commands::base::base(),
            commands::attack::attack(),
            commands::qualifier::qualifier(),
            commands::stats::stats(),
            commands::timezone::timezone(),
            commands::help::help(),
        ];
        assert!(cmds.len() <= 100);
        for cmd in &cmds {
            assert_params_ordered(cmd, &cmd.name);
        }
    }
}
