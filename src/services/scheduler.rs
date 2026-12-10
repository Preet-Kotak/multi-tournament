use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serenity::all::{
    ButtonStyle, ChannelId, Colour, CreateActionRow, CreateButton, CreateEmbed, CreateMessage, Http,
};
use sqlx::PgPool;
use tokio::sync::watch;
use tracing::{error, info, warn};

use crate::db::models::{MatchRow, MatchTimerRow, Tournament};
use crate::db::queries::{bases, matches, teams, tournaments};
use crate::domain::districts::district_name;
use crate::domain::schedule::{
    compute_base_deadline, compute_base_reminder_time, determine_first_attacker,
};
use crate::services::infrastructure::{deliver_team_bases_screenshots, send_admin_log};

pub async fn run_scheduler(
    http: Arc<Http>,
    pool: PgPool,
    http_client: reqwest::Client,
    mut shutdown: watch::Receiver<bool>,
) {
    info!("DB-backed background scheduler started (30s tick)");
    // Initial short delay so Discord shard is ready before posting messages.
    tokio::time::sleep(Duration::from_secs(10)).await;

    let mut interval = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
            _ = interval.tick() => {
                if let Err(e) = tick(&http, &pool, &http_client).await {
                    error!(error = %e, "Scheduler tick error");
                }
            }
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    info!("Background scheduler stopping gracefully");
                    break;
                }
            }
        }
    }
}

const SCHEDULER_ADVISORY_LOCK_ID: i64 = 88_420_911;

async fn tick(http: &Http, pool: &PgPool, client: &reqwest::Client) -> anyhow::Result<()> {
    // Distributed lock so horizontal replicas or rolling deploys never double-dispatch.
    let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(SCHEDULER_ADVISORY_LOCK_ID)
        .fetch_one(pool)
        .await
        .unwrap_or(false);
    if !acquired {
        return Ok(());
    }

    let res = async {
        process_ban_windows(http, pool).await?;
        process_base_reminders(http, pool).await?;
        process_pre_match_dispatches(http, pool, client).await?;
        process_active_timers(http, pool).await?;
        prune_completed_timers(pool).await?;
        anyhow::Ok(())
    }
    .await;

    let _ = sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(SCHEDULER_ADVISORY_LOCK_ID)
        .execute(pool)
        .await;

    res
}

async fn prune_completed_timers(pool: &PgPool) -> anyhow::Result<()> {
    sqlx::query(
        "DELETE FROM match_timers WHERE completed = TRUE AND expires_at < NOW() - INTERVAL '30 days'",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "DELETE FROM settings WHERE key LIKE 'pending_base_replace:%' AND updated_at < NOW() - INTERVAL '1 hour'",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "DELETE FROM settings WHERE key LIKE 'mt_page:%' AND updated_at < NOW() - INTERVAL '1 day'",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn process_ban_windows(http: &Http, pool: &PgPool) -> anyhow::Result<()> {
    let candidates = sqlx::query_as::<_, MatchRow>(
        "SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
         FROM matches m
         JOIN teams t1 ON m.team1_id = t1.id
         JOIN teams t2 ON m.team2_id = t2.id
         WHERE m.status IN ('pending', 'scheduled')
           AND m.bans_allowed = TRUE
           AND m.ban_locked_at IS NULL
           AND m.ban_deadline IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;

    let now = Utc::now();
    for m in candidates {
        let Some(deadline) = m.ban_deadline else {
            continue;
        };
        let Ok(settings) = tournaments::get_settings(pool, m.tournament_id).await else {
            continue;
        };

        // 1. Lock window if expired
        if now >= deadline {
            sqlx::query("UPDATE matches SET ban_locked_at = NOW() WHERE id = $1")
                .bind(m.id)
                .execute(pool)
                .await?;

            if let Ok((active, banned)) =
                matches::get_active_districts_for_match(pool, m.id, &settings).await
                && let Some(ch_id) = m.match_channel_id
            {
                let banned_str = if banned.is_empty() {
                    "None (all enabled districts active)".to_string()
                } else {
                    banned
                        .iter()
                        .map(|&d| district_name(d))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                let embed = CreateEmbed::new()
                    .title(format!("🔒 Ban Window Closed — Match #{}", m.id))
                    .description(format!(
                        "**Banned:** {banned_str}\n**Active Districts:** {}/{}",
                        active.len(),
                        settings.enabled_districts.len()
                    ))
                    .color(Colour::BLURPLE);
                let _ = ChannelId::new(ch_id as u64)
                    .send_message(http, CreateMessage::new().embed(embed))
                    .await;
            }
            continue;
        }

        // 2. Remind 2 hours before ban deadline if either team has not submitted
        if !m.ban_reminder_sent && now >= deadline - chrono::Duration::hours(2) {
            sqlx::query("UPDATE matches SET ban_reminder_sent = TRUE WHERE id = $1")
                .bind(m.id)
                .execute(pool)
                .await?;

            let bans = matches::get_match_bans(pool, m.id)
                .await
                .unwrap_or_default();
            let submitted_teams: HashSet<i32> = bans.into_iter().map(|b| b.team_id).collect();

            for tid in [m.team1_id, m.team2_id] {
                if submitted_teams.contains(&tid) {
                    continue;
                }
                if let Ok(team) = teams::get_team_by_id(pool, tid).await
                    && let Some(ch_id) = team.channel_id
                {
                    let ping = team.role_id.map(|r| format!("<@&{r}>")).unwrap_or_default();
                    let embed = CreateEmbed::new()
                            .title(format!("⏳ District Ban Reminder — Match #{}", m.id))
                            .description(format!(
                                "Your 24h ban window closes <t:{}:R> (<t:{}:F>).\nRun `/match ban` now to ban a district or select **No Ban**.",
                                deadline.timestamp(),
                                deadline.timestamp()
                            ))
                            .color(Colour::ORANGE);
                    let _ = ChannelId::new(ch_id as u64)
                        .send_message(http, CreateMessage::new().content(ping).embed(embed))
                        .await;
                }
            }
        }
    }

    Ok(())
}

async fn process_base_reminders(http: &Http, pool: &PgPool) -> anyhow::Result<()> {
    let matches_list = sqlx::query_as::<_, MatchRow>(
        "SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
         FROM matches m
         JOIN teams t1 ON m.team1_id = t1.id
         JOIN teams t2 ON m.team2_id = t2.id
         WHERE m.status IN ('pending', 'scheduled')
           AND m.scheduled_time IS NOT NULL
           AND m.base_reminder_sent = FALSE",
    )
    .fetch_all(pool)
    .await?;

    if matches_list.is_empty() {
        return Ok(());
    }

    let match_ids: Vec<i32> = matches_list.iter().map(|m| m.id).collect();
    let submitted_map = bases::get_submitted_districts_for_matches(pool, &match_ids).await?;
    let now = Utc::now();

    for m in matches_list {
        let Some(sched) = m.scheduled_time else {
            continue;
        };
        if now >= sched {
            continue;
        }
        let Ok(settings) = tournaments::get_settings(pool, m.tournament_id).await else {
            continue;
        };

        let (remind_at, kind) = compute_base_reminder_time(sched, &settings);
        if now < remind_at {
            continue;
        }

        let (deadline, _) = compute_base_deadline(sched, &settings);
        let Ok((active_districts, _)) =
            matches::get_active_districts_for_match(pool, m.id, &settings).await
        else {
            continue;
        };

        let mut summary_lines = Vec::new();
        for tid in [m.team1_id, m.team2_id] {
            let Ok(team) = teams::get_team_by_id(pool, tid).await else {
                continue;
            };
            let submitted = submitted_map.get(&(m.id, tid));
            let missing: Vec<i32> = active_districts
                .iter()
                .copied()
                .filter(|d| !submitted.is_some_and(|s| s.contains(d)))
                .collect();

            if missing.is_empty() {
                summary_lines.push(format!("**{}**: ✅ Complete", team.name));
                continue;
            }

            if let Some(ch_id) = team.channel_id {
                let ping = team
                    .role_id
                    .map(|r| format!("<@&{r}>"))
                    .unwrap_or_else(|| team.name.clone());
                let missing_list = missing
                    .iter()
                    .map(|&d| format!("❌ {}", district_name(d)))
                    .collect::<Vec<_>>()
                    .join("\n");
                let embed = CreateEmbed::new()
                    .title(format!("🔔 Base Submission Reminder — Match #{}", m.id))
                    .description(format!(
                        "**Match Time:** <t:{}:F> (<t:{}:R>)\n\
                         **Deadline ({}):** <t:{}:F> (<t:{}:R>)\n\n\
                         Submit remaining bases with `/base submit`.",
                        sched.timestamp(),
                        sched.timestamp(),
                        kind.label(),
                        deadline.timestamp(),
                        deadline.timestamp(),
                    ))
                    .field(
                        format!(
                            "Missing Districts ({}/{})",
                            missing.len(),
                            active_districts.len()
                        ),
                        missing_list,
                        false,
                    )
                    .color(Colour::ORANGE);

                match ChannelId::new(ch_id as u64)
                    .send_message(http, CreateMessage::new().content(ping).embed(embed))
                    .await
                {
                    Ok(_) => summary_lines.push(format!(
                        "**{}**: 🔔 Reminded ({} missing)",
                        team.name,
                        missing.len()
                    )),
                    Err(e) => {
                        warn!(error = %e, team = %team.name, "Failed sending base reminder");
                        summary_lines.push(format!("**{}**: ❌ Send failed", team.name));
                    }
                }
            } else {
                summary_lines.push(format!(
                    "**{}**: ⚠️ No team channel ({} missing)",
                    team.name,
                    missing.len()
                ));
            }
        }

        sqlx::query("UPDATE matches SET base_reminder_sent = TRUE WHERE id = $1")
            .bind(m.id)
            .execute(pool)
            .await?;

        let log_embed = CreateEmbed::new()
            .title(format!("🔔 Auto Base Reminders — Match #{}", m.id))
            .description(format!("{} vs {}", m.team1_name, m.team2_name))
            .field("Type", kind.label(), true)
            .field("Status", summary_lines.join("\n"), false)
            .color(Colour::BLUE);
        send_admin_log(http, &settings, log_embed).await;
    }

    Ok(())
}

async fn process_pre_match_dispatches(
    http: &Http,
    pool: &PgPool,
    client: &reqwest::Client,
) -> anyhow::Result<()> {
    let matches_list = sqlx::query_as::<_, MatchRow>(
        "SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
         FROM matches m
         JOIN teams t1 ON m.team1_id = t1.id
         JOIN teams t2 ON m.team2_id = t2.id
         WHERE m.status IN ('pending', 'scheduled')
           AND m.scheduled_time IS NOT NULL
           AND m.bases_dispatched_at IS NULL",
    )
    .fetch_all(pool)
    .await?;

    let now = Utc::now();
    for mut m in matches_list {
        let Some(sched) = m.scheduled_time else {
            continue;
        };
        let Ok(settings) = tournaments::get_settings(pool, m.tournament_id).await else {
            continue;
        };
        let dispatch_at =
            sched - chrono::Duration::minutes(settings.pre_match_dispatch_minutes.max(1) as i64);

        // Dispatch if within T-N minutes; alert admins once if match was missed by > 2h.
        if now < dispatch_at {
            continue;
        }
        if now > sched + chrono::Duration::hours(2) {
            if !m.missed_dispatch_notified {
                sqlx::query("UPDATE matches SET missed_dispatch_notified = TRUE WHERE id = $1")
                    .bind(m.id)
                    .execute(pool)
                    .await?;
                let warn_embed = CreateEmbed::new()
                    .title(format!("⚠️ Missed Pre-Match Dispatch — Match #{}", m.id))
                    .description(format!(
                        "**{} vs {}** was scheduled for <t:{}:F> (<t:{}:R>) and is >2h past start without base dispatch.\n\
                         Run `/base dispatch` if screenshots should still be sent manually.",
                        m.team1_name,
                        m.team2_name,
                        sched.timestamp(),
                        sched.timestamp(),
                    ))
                    .color(Colour::RED);
                send_admin_log(http, &settings, warn_embed).await;
            }
            continue;
        }

        let Ok(tournament) =
            sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
                .bind(m.tournament_id)
                .fetch_one(pool)
                .await
        else {
            continue;
        };

        // Ensure first attacker is computed if one or both completed bases.
        if m.first_attacker_team_id.is_none()
            && settings.first_attacker_rule == "late_base_submitter"
            && let Some(first_id) = determine_first_attacker(
                m.team1_id,
                m.team1_bases_completed_at,
                m.team2_id,
                m.team2_bases_completed_at,
            )
        {
            let _ = sqlx::query("UPDATE matches SET first_attacker_team_id = $1 WHERE id = $2")
                .bind(first_id)
                .bind(m.id)
                .execute(pool)
                .await;
            m.first_attacker_team_id = Some(first_id);
        }

        let (Ok(team1), Ok(team2)) = (
            teams::get_team_by_id(pool, m.team1_id).await,
            teams::get_team_by_id(pool, m.team2_id).await,
        ) else {
            continue;
        };

        let mut dispatch_notes = Vec::new();
        for (attacking, defending) in [(&team1, &team2), (&team2, &team1)] {
            let mut targets = Vec::new();
            match settings.screenshot_delivery_target.as_str() {
                "match_channel" => {
                    if let Some(mc) = m.match_channel_id {
                        targets.push(ChannelId::new(mc as u64));
                    }
                }
                "both" => {
                    if let Some(tc) = attacking.channel_id {
                        targets.push(ChannelId::new(tc as u64));
                    }
                    if let Some(mc) = m.match_channel_id {
                        targets.push(ChannelId::new(mc as u64));
                    }
                }
                _ => {
                    if let Some(tc) = attacking.channel_id {
                        targets.push(ChannelId::new(tc as u64));
                    } else if let Some(mc) = m.match_channel_id {
                        targets.push(ChannelId::new(mc as u64));
                    }
                }
            }

            for ch in targets {
                match deliver_team_bases_screenshots(
                    http,
                    pool,
                    client,
                    &tournament,
                    &settings,
                    &m,
                    defending,
                    attacking,
                    ch,
                )
                .await
                {
                    Ok((sent, total, _)) => dispatch_notes.push(format!(
                        "• **{}** targets → **{}** ({sent}/{total} screenshots)",
                        defending.name, attacking.name
                    )),
                    Err(e) => {
                        warn!(error = %e, match_id = m.id, "Failed pre-match screenshot dispatch")
                    }
                }
            }
        }

        sqlx::query("UPDATE matches SET bases_dispatched_at = NOW() WHERE id = $1")
            .bind(m.id)
            .execute(pool)
            .await?;

        if let Some(mc) = m.match_channel_id {
            let first_str = match m.first_attacker_team_id {
                Some(fid) if fid == m.team1_id => {
                    format!("**{}** attacks first (later base submission)", m.team1_name)
                }
                Some(fid) if fid == m.team2_id => {
                    format!("**{}** attacks first (later base submission)", m.team2_name)
                }
                _ => "First attacker: TBD by admin".to_string(),
            };
            let note = if dispatch_notes.is_empty() {
                "No submitted bases found to dispatch.".to_string()
            } else {
                dispatch_notes.join("\n")
            };
            let embed = CreateEmbed::new()
                .title(format!("📦 Pre-Match Bases Dispatched — Match #{}", m.id))
                .description(format!(
                    "Match starts <t:{}:R> (<t:{}:F>).\n{first_str}\n\n{note}",
                    sched.timestamp(),
                    sched.timestamp()
                ))
                .color(Colour::DARK_GREEN);
            let buttons = vec![CreateActionRow::Buttons(vec![
                CreateButton::new(format!("mt:timer:{}:fc", m.id))
                    .label(format!(
                        "⏱ Start FC Prep ({}m)",
                        settings.fc_prep_minutes.max(1)
                    ))
                    .style(ButtonStyle::Primary),
                CreateButton::new(format!("mt:timer:{}:next", m.id))
                    .label(format!(
                        "⏱ Next-Hit ({}m)",
                        settings.next_hit_prep_minutes.max(1)
                    ))
                    .style(ButtonStyle::Secondary),
                CreateButton::new(format!("mt:rep_btn:{}", m.id))
                    .label("🚩 Report Violation / DC")
                    .style(ButtonStyle::Danger),
            ])];
            let _ = ChannelId::new(mc as u64)
                .send_message(http, CreateMessage::new().embed(embed).components(buttons))
                .await;
        }
    }

    Ok(())
}

async fn process_active_timers(http: &Http, pool: &PgPool) -> anyhow::Result<()> {
    let timers = sqlx::query_as::<_, MatchTimerRow>(
        "SELECT * FROM match_timers WHERE completed = FALSE ORDER BY expires_at ASC",
    )
    .fetch_all(pool)
    .await?;

    let now = Utc::now();
    for t in timers {
        let ch = ChannelId::new(t.channel_id as u64);
        let remaining = (t.expires_at - now).num_seconds();
        let ping = t.ping_target.clone().unwrap_or_default();

        if remaining <= 0 {
            sqlx::query("UPDATE match_timers SET completed = TRUE WHERE id = $1")
                .bind(t.id)
                .execute(pool)
                .await?;

            match t.timer_kind.as_str() {
                "qual_phase1" => {
                    let mut msg = CreateMessage::new().content(ping).embed(
                        CreateEmbed::new()
                            .title("⏱️ Qualifier Phase 1 Complete (15:00)")
                            .description(
                                "Phase 1 (CH9 **Wizard Valley + Capital Peak**) time is up!\n\n\
                                 **Next:** Send friendly challenges for **BL, GQ, SP, GM** together and click below to start **Phase 2 (25:00)**.",
                            )
                            .color(Colour::GOLD),
                    );
                    if let Some(sid) = t.qualifier_session_id {
                        msg = msg.components(vec![CreateActionRow::Buttons(vec![
                            CreateButton::new(format!("mt:qphase2:{sid}"))
                                .label("▶ Start Phase 2 (25m)")
                                .style(ButtonStyle::Success),
                        ])]);
                    }
                    let _ = ch.send_message(http, msg).await;
                }
                "qual_phase2" => {
                    if let Some(sid) = t.qualifier_session_id {
                        let _ = sqlx::query(
                            "UPDATE qualifier_sessions SET status = 'completed', completed_at = NOW() WHERE id = $1",
                        )
                        .bind(sid)
                        .execute(pool)
                        .await;
                    }
                    let _ = ch
                        .send_message(
                            http,
                            CreateMessage::new().content(ping).embed(
                                CreateEmbed::new()
                                    .title("🏁 Qualifier Phase 2 Complete (25:00)")
                                    .description(
                                        "Phase 2 (**BL, GQ, SP, GM**) time is up!\nAdmins can now log results via `/qualifier submit`.",
                                    )
                                    .color(Colour::DARK_GREEN),
                            ),
                        )
                        .await;
                }
                "fc_prep" => {
                    let _ = ch
                        .send_message(
                            http,
                            CreateMessage::new().content(ping).embed(
                                CreateEmbed::new()
                                    .title("⏰ Initial FC Prep Window Expired")
                                    .description("The 2-minute initial FC start window has elapsed. Opposing team may report a `0.025` prep penalty if attack has not started.")
                                    .color(Colour::RED),
                            ),
                        )
                        .await;
                }
                _ => {
                    let _ = ch
                        .send_message(
                            http,
                            CreateMessage::new().content(ping).embed(
                                CreateEmbed::new()
                                    .title("⏰ Next-Hit Prep Window Expired")
                                    .description("The 3-minute next-hit prep window has elapsed. Opposing team may report a `0.025` prep penalty if attack has not started.")
                                    .color(Colour::RED),
                            ),
                        )
                        .await;
                }
            }
            continue;
        }

        if !t.warn_5m_sent && t.duration_seconds >= 600 && remaining <= 300 {
            sqlx::query("UPDATE match_timers SET warn_5m_sent = TRUE WHERE id = $1")
                .bind(t.id)
                .execute(pool)
                .await?;
            let _ = ch
                .send_message(
                    http,
                    CreateMessage::new().content(format!(
                        "{ping} ⏳ **5 minutes remaining** (<t:{}:R>)",
                        t.expires_at.timestamp()
                    )),
                )
                .await;
        } else if !t.warn_1m_sent && t.duration_seconds >= 180 && remaining <= 60 {
            sqlx::query("UPDATE match_timers SET warn_1m_sent = TRUE WHERE id = $1")
                .bind(t.id)
                .execute(pool)
                .await?;
            let _ = ch
                .send_message(
                    http,
                    CreateMessage::new().content(format!(
                        "{ping} ⚠️ **1 minute remaining!** (<t:{}:R>)",
                        t.expires_at.timestamp()
                    )),
                )
                .await;
        }
    }

    Ok(())
}
