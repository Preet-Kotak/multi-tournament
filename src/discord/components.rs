use std::collections::HashMap;

use chrono::{Duration, Utc};
use serenity::all::{
    ActionRowComponent, ButtonStyle, ChannelId, Colour, ComponentInteraction,
    ComponentInteractionDataKind, CreateActionRow, CreateButton, CreateEmbed, CreateInputText,
    CreateInteractionResponse, CreateInteractionResponseMessage, CreateMessage, CreateModal,
    EditMessage, InputTextStyle, ModalInteraction, UserId,
};
use serenity::prelude::Context;

use crate::db::models::Tournament;
use crate::db::queries::{attacks, bases, matches, qualifiers, teams, tournaments};
use crate::domain::districts::{
    compute_active_districts, district_name, get_district_from_link, resolve_district,
};
use crate::domain::qualifiers::QualifierTrack;
use crate::domain::scoring::format_thousandths;
use crate::services::infrastructure::{
    announce_team_in_updates, finalize_team_approval, send_admin_log,
};
use crate::services::scoreboard::refresh_scoreboard_message;

use super::BotData;
use super::commands::help::help_embed_for_key;
use super::commands::match_cmd::{advance_ready_bracket_matches, apply_match_schedule};
use super::commands::stats::{
    build_global_player_view, build_global_team_view, build_paginated_page,
};
use super::messages::{err_embed, info_embed, ok_embed};

/// Route all stateless persistent component interactions (`custom_id` prefixed with `mt:`).
pub async fn handle_component_interaction(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
) {
    let cid = comp.data.custom_id.as_str();
    if !cid.starts_with("mt:") {
        return;
    }
    let parts: Vec<&str> = cid.split(':').collect();
    if parts.len() < 3 {
        return;
    }

    match parts[1] {
        "team_approve" => handle_team_approve(ctx, comp, data, parts[2]).await,
        "team_reject" => handle_team_reject(ctx, comp, data, parts[2]).await,
        "team_announce" => handle_team_announce(ctx, comp, data, parts[2]).await,
        "ban" if parts.len() >= 4 => handle_ban_select(ctx, comp, data, parts[2], parts[3]).await,
        "qphase2" => handle_qual_phase2(ctx, comp, data, parts[2]).await,
        "qclaim" => handle_qual_claim(ctx, comp, data, parts[2]).await,
        "tie_keep" if parts.len() >= 5 => {
            handle_tie_keep(ctx, comp, data, parts[2], parts[3], parts[4]).await
        }
        "timer" if parts.len() >= 4 => {
            handle_match_timer(ctx, comp, data, parts[2], parts[3]).await
        }
        "help" => handle_help_select(ctx, comp).await,
        "base_rep" => handle_base_replace(ctx, comp, data, parts[2]).await,
        "base_rep_cancel" => handle_base_replace_cancel(ctx, comp, data, parts[2]).await,
        "prop_acc" => handle_proposal_decision(ctx, comp, data, parts[2], true).await,
        "prop_dec" => handle_proposal_decision(ctx, comp, data, parts[2], false).await,
        "prop_conf" => handle_proposal_confirm(ctx, comp, data, parts[2]).await,
        "next_dist" => handle_next_district_select(ctx, comp, data, parts[2]).await,
        "rep_btn" => handle_open_report_modal(ctx, comp, parts[2]).await,
        "rep_act" if parts.len() >= 4 => {
            handle_report_action(ctx, comp, data, parts[2], parts[3]).await
        }
        "score_pad" => handle_open_score_pad_modal(ctx, comp, parts[2]).await,
        "brk_next" => handle_spawn_bracket_next(ctx, comp, data, parts[2]).await,
        "pg" if parts.len() >= 4 => handle_pagination(ctx, comp, data, parts[2], parts[3]).await,
        "gs" if parts.len() >= 4 => {
            handle_global_stats_switch(ctx, comp, data, parts[2], parts[3]).await
        }
        _ => {}
    }
}

/// Route all Discord modal submissions (`mt:...`).
pub async fn handle_modal_interaction(ctx: &Context, modal: &ModalInteraction, data: &BotData) {
    let cid = modal.data.custom_id.as_str();
    if !cid.starts_with("mt:") {
        return;
    }
    let parts: Vec<&str> = cid.split(':').collect();
    if parts.len() < 3 {
        return;
    }

    let fields = extract_modal_fields(modal);
    match parts[1] {
        "rep_modal" => handle_report_modal_submit(ctx, modal, data, parts[2], &fields).await,
        "pad_modal" => handle_score_pad_submit(ctx, modal, data, parts[2], &fields).await,
        "bulk_bases" if parts.len() >= 4 => {
            handle_bulk_bases_modal(ctx, modal, data, parts[2], parts[3], &fields).await
        }
        _ => {}
    }
}

fn extract_modal_fields(modal: &ModalInteraction) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for row in &modal.data.components {
        for comp in &row.components {
            if let ActionRowComponent::InputText(it) = comp {
                map.insert(it.custom_id.clone(), it.value.clone().unwrap_or_default());
            }
        }
    }
    map
}

async fn followup_ephemeral(ctx: &Context, comp: &ComponentInteraction, embed: CreateEmbed) {
    let _ = comp
        .create_followup(
            &ctx.http,
            serenity::all::CreateInteractionResponseFollowup::new()
                .embed(embed)
                .ephemeral(true),
        )
        .await;
}

async fn modal_followup_ephemeral(ctx: &Context, modal: &ModalInteraction, embed: CreateEmbed) {
    let _ = modal
        .create_followup(
            &ctx.http,
            serenity::all::CreateInteractionResponseFollowup::new()
                .embed(embed)
                .ephemeral(true),
        )
        .await;
}

async fn handle_team_approve(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    raw_team_id: &str,
) {
    let Ok(team_id) = raw_team_id.parse::<i32>() else {
        return;
    };
    let Some(guild_id) = comp.guild_id else {
        return;
    };
    let _ = comp.defer_ephemeral(&ctx.http).await;

    let Ok(team) = teams::get_team_by_id(&data.pool, team_id).await else {
        return followup_ephemeral(ctx, comp, err_embed("Not Found", "Team no longer exists."))
            .await;
    };

    let caller = comp.user.id.get() as i64;
    if !tournaments::is_admin_or_super(&data.pool, caller, team.tournament_id)
        .await
        .unwrap_or(false)
    {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Permission Denied",
                "Only tournament admins can approve teams.",
            ),
        )
        .await;
    }

    let Ok(tournament) = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(team.tournament_id)
        .fetch_one(&data.pool)
        .await
    else {
        return;
    };
    let Ok(settings) = tournaments::get_settings(&data.pool, team.tournament_id).await else {
        return;
    };

    match finalize_team_approval(
        &ctx.http,
        &data.pool,
        guild_id,
        &tournament,
        &settings,
        &team,
        caller,
    )
    .await
    {
        Ok((ch_opt, _, warnings)) => {
            data.caches.invalidate_autocomplete().await;
            let _ = comp
                .message
                .clone()
                .edit(&ctx.http, EditMessage::new().components(vec![]))
                .await;
            let ch_note = ch_opt
                .map(|c| format!(" Channel: <#{}>", c.get()))
                .unwrap_or_default();
            let warn_note = if warnings.is_empty() {
                String::new()
            } else {
                format!("\n\n{}", warnings.join("\n"))
            };
            followup_ephemeral(
                ctx,
                comp,
                ok_embed(
                    "Team Approved",
                    format!(
                        "**{}** is approved with role & private channel.{ch_note}{warn_note}",
                        team.name
                    ),
                ),
            )
            .await;
        }
        Err(e) => {
            followup_ephemeral(ctx, comp, err_embed(e.title(), e.user_message())).await;
        }
    }
}

async fn handle_team_reject(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    raw_team_id: &str,
) {
    let Ok(team_id) = raw_team_id.parse::<i32>() else {
        return;
    };
    let _ = comp.defer_ephemeral(&ctx.http).await;

    let Ok(team) = teams::get_team_by_id(&data.pool, team_id).await else {
        return followup_ephemeral(ctx, comp, err_embed("Not Found", "Team no longer exists."))
            .await;
    };
    let caller = comp.user.id.get() as i64;
    if !tournaments::is_admin_or_super(&data.pool, caller, team.tournament_id)
        .await
        .unwrap_or(false)
    {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Permission Denied",
                "Only tournament admins can reject teams.",
            ),
        )
        .await;
    }

    if team.is_approved {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Already Approved",
                "Use `/team delete` to remove an approved team.",
            ),
        )
        .await;
    }

    let _ = sqlx::query("UPDATE teams SET approval_status = 'rejected' WHERE id = $1")
        .bind(team_id)
        .execute(&data.pool)
        .await;
    data.caches.invalidate_autocomplete().await;

    let _ = comp
        .message
        .clone()
        .edit(&ctx.http, EditMessage::new().components(vec![]))
        .await;
    followup_ephemeral(
        ctx,
        comp,
        ok_embed(
            "Team Rejected",
            format!("Registration for **{}** was rejected.", team.name),
        ),
    )
    .await;
}

async fn handle_team_announce(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    raw_team_id: &str,
) {
    let Ok(team_id) = raw_team_id.parse::<i32>() else {
        return;
    };
    let _ = comp.defer_ephemeral(&ctx.http).await;

    let Ok(team) = teams::get_team_by_id(&data.pool, team_id).await else {
        return followup_ephemeral(ctx, comp, err_embed("Not Found", "Team not found.")).await;
    };
    let caller = comp.user.id.get() as i64;
    if !tournaments::is_admin_or_super(&data.pool, caller, team.tournament_id)
        .await
        .unwrap_or(false)
    {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Permission Denied",
                "Only tournament admins can announce teams.",
            ),
        )
        .await;
    }

    let Ok(tournament) = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(team.tournament_id)
        .fetch_one(&data.pool)
        .await
    else {
        return;
    };
    let Ok(settings) = tournaments::get_settings(&data.pool, team.tournament_id).await else {
        return;
    };

    match announce_team_in_updates(&ctx.http, &data.pool, &tournament, &settings, &team).await {
        Ok(true) => {
            let _ = comp
                .message
                .clone()
                .edit(&ctx.http, EditMessage::new().components(vec![]))
                .await;
            followup_ephemeral(
                ctx,
                comp,
                ok_embed(
                    "Team Announced",
                    format!("**{}** posted to teams channel.", team.name),
                ),
            )
            .await;
        }
        Ok(false) => {
            followup_ephemeral(
                ctx,
                comp,
                err_embed(
                    "Missing Channel",
                    "Teams updates channel is not configured.",
                ),
            )
            .await;
        }
        Err(e) => followup_ephemeral(ctx, comp, err_embed(e.title(), e.user_message())).await,
    }
}

async fn handle_ban_select(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    raw_match_id: &str,
    raw_team_id: &str,
) {
    let (Ok(match_id), Ok(team_id)) = (raw_match_id.parse::<i32>(), raw_team_id.parse::<i32>())
    else {
        return;
    };
    let _ = comp.defer_ephemeral(&ctx.http).await;

    let caller = comp.user.id.get() as i64;
    let Ok(match_row) = matches::get_match(&data.pool, match_id, None).await else {
        return followup_ephemeral(ctx, comp, err_embed("Not Found", "Match not found.")).await;
    };
    let Ok(settings) = tournaments::get_settings(&data.pool, match_row.tournament_id).await else {
        return;
    };

    let is_admin = tournaments::is_admin_or_super(&data.pool, caller, match_row.tournament_id)
        .await
        .unwrap_or(false);
    let role = teams::get_member_role_in_team(&data.pool, team_id, caller)
        .await
        .unwrap_or(None);
    let is_leader = matches!(role.as_deref(), Some("leader") | Some("sudo"));

    if !is_admin && !is_leader {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Permission Denied",
                "Only your team's Leader / Co-Leader (or an admin) can submit a district ban.",
            ),
        )
        .await;
    }

    let selected_val = match &comp.data.kind {
        ComponentInteractionDataKind::StringSelect { values } => values.first().cloned(),
        _ => None,
    };
    let Some(val) = selected_val else {
        return;
    };
    let banned_district = if val == "none" {
        None
    } else {
        val.parse::<i32>().ok()
    };

    match matches::submit_match_ban(
        &data.pool,
        &match_row,
        &settings,
        team_id,
        banned_district,
        caller,
        is_admin,
    )
    .await
    {
        Ok(all_bans) => {
            let team = teams::get_team_by_id(&data.pool, team_id).await.ok();
            let tname = team.as_ref().map(|t| t.name.as_str()).unwrap_or("Team");
            let choice_label = banned_district.map(district_name).unwrap_or("No Ban");

            if let Some(mc) = match_row.match_channel_id {
                let banned_list: Vec<i32> =
                    all_bans.iter().filter_map(|b| b.banned_district).collect();
                let active = compute_active_districts(&settings.enabled_districts, &banned_list);

                let embed = if settings.blind_bans && all_bans.len() < 2 {
                    info_embed(
                        format!("🙈 Blind Ban Submitted — Match #{match_id}"),
                        format!(
                            "**{tname}** has locked in their district ban selection.\n⏳ Selections will be revealed once both teams submit (or when the ban window closes)."
                        ),
                    )
                } else if settings.blind_bans && all_bans.len() >= 2 {
                    let t1_ban = all_bans
                        .iter()
                        .find(|b| b.team_id == match_row.team1_id)
                        .and_then(|b| b.banned_district)
                        .map(district_name)
                        .unwrap_or("No Ban");
                    let t2_ban = all_bans
                        .iter()
                        .find(|b| b.team_id == match_row.team2_id)
                        .and_then(|b| b.banned_district)
                        .map(district_name)
                        .unwrap_or("No Ban");
                    ok_embed(
                        format!("🔓 Blind Bans Revealed — Match #{match_id}"),
                        format!(
                            "Both teams locked in!\n• **{}:** `{t1_ban}`\n• **{}:** `{t2_ban}`\n\n🔒 **{} active districts** locked.",
                            match_row.team1_name,
                            match_row.team2_name,
                            active.len()
                        ),
                    )
                } else {
                    let lock_note = if all_bans.len() >= 2 {
                        format!(
                            "\n🔒 Both teams submitted — **{} active districts** locked for this match.",
                            active.len()
                        )
                    } else {
                        "\n⏳ Waiting on opponent's ban selection.".to_string()
                    };
                    ok_embed(
                        format!("Ban Recorded — Match #{match_id}"),
                        format!("**{tname}** chose: **{choice_label}**{lock_note}"),
                    )
                };
                let _ = ChannelId::new(mc as u64)
                    .send_message(&ctx.http, CreateMessage::new().embed(embed))
                    .await;
            }

            send_admin_log(
                &ctx.http,
                &settings,
                CreateEmbed::new()
                    .title(format!("🚫 District Ban — Match #{match_id}"))
                    .field("Team", tname, true)
                    .field("Ban", choice_label, true)
                    .field("Submitted By", format!("<@{caller}>"), true)
                    .color(Colour::ORANGE),
            )
            .await;

            followup_ephemeral(
                ctx,
                comp,
                ok_embed(
                    "Ban Saved",
                    format!("Submitted **{choice_label}** for **{tname}** in Match #{match_id}."),
                ),
            )
            .await;
        }
        Err(e) => followup_ephemeral(ctx, comp, err_embed(e.title(), e.user_message())).await,
    }
}

async fn handle_qual_phase2(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    raw_sid: &str,
) {
    let Ok(session_id) = raw_sid.parse::<i32>() else {
        return;
    };
    let _ = comp.defer_ephemeral(&ctx.http).await;

    let Ok(session) = sqlx::query_as::<_, crate::db::models::QualifierSessionRow>(
        "SELECT * FROM qualifier_sessions WHERE id = $1",
    )
    .bind(session_id)
    .fetch_one(&data.pool)
    .await
    else {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed("Not Found", "Qualifier session not found."),
        )
        .await;
    };

    let caller = comp.user.id.get() as i64;
    if !tournaments::is_admin_or_super(&data.pool, caller, session.tournament_id)
        .await
        .unwrap_or(false)
    {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Permission Denied",
                "Only tournament admins can start Phase 2.",
            ),
        )
        .await;
    }

    let Ok(settings) = tournaments::get_settings(&data.pool, session.tournament_id).await else {
        return;
    };
    let mins = settings.attacking_phase2_minutes.max(1) as i64;
    let now = Utc::now();
    let expires = now + Duration::minutes(mins);

    let _ = sqlx::query(
        "UPDATE qualifier_sessions SET status = 'phase2', phase2_started_at = $1 WHERE id = $2",
    )
    .bind(now)
    .bind(session_id)
    .execute(&data.pool)
    .await;

    let p2_names = settings
        .attacking_phase2_districts
        .iter()
        .map(|&d| district_name(d))
        .collect::<Vec<_>>()
        .join(", ");

    let team = teams::get_team_by_id(&data.pool, session.team_id)
        .await
        .ok();
    let ping = team
        .as_ref()
        .and_then(|t| t.role_id)
        .map(|r| format!("<@&{r}>"))
        .unwrap_or_default();

    let _ = sqlx::query(
        "INSERT INTO match_timers
             (tournament_id, qualifier_session_id, timer_kind, channel_id, ping_target,
              duration_seconds, started_at, expires_at)
         VALUES ($1, $2, 'qual_phase2', $3, $4, $5, $6, $7)",
    )
    .bind(session.tournament_id)
    .bind(session_id)
    .bind(comp.channel_id.get() as i64)
    .bind(&ping)
    .bind((mins * 60) as i32)
    .bind(now)
    .bind(expires)
    .execute(&data.pool)
    .await;

    let _ = comp
        .message
        .clone()
        .edit(&ctx.http, EditMessage::new().components(vec![]))
        .await;

    let _ = comp
        .channel_id
        .send_message(
            &ctx.http,
            CreateMessage::new().content(ping).embed(
                CreateEmbed::new()
                    .title(format!("⏱️ Attacking Qualifier Phase 2 Started ({mins}m)"))
                    .description(format!(
                        "**Districts:** {p2_names}\n\
                         **Ends:** <t:{}:R> (<t:{}:T>)\n\n\
                         🔒 **DO NOT LEAK THE BASES TO OTHER TEAMS.**",
                        expires.timestamp(),
                        expires.timestamp()
                    ))
                    .color(Colour::RED),
            ),
        )
        .await;

    let secret_notes = settings
        .qualifier_base_notes_phase2
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|n| format!("\n\n🗝️ **Private Admin Base Notes (Phase 2):**\n{n}"))
        .unwrap_or_default();

    followup_ephemeral(
        ctx,
        comp,
        ok_embed(
            "Phase 2 Started",
            format!("{mins}-minute timer running.{secret_notes}"),
        ),
    )
    .await;
}

async fn handle_qual_claim(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    raw_sid: &str,
) {
    let Ok(session_id) = raw_sid.parse::<i32>() else {
        return;
    };
    let _ = comp.defer_ephemeral(&ctx.http).await;

    let Ok(session) = sqlx::query_as::<_, crate::db::models::QualifierSessionRow>(
        "SELECT * FROM qualifier_sessions WHERE id = $1",
    )
    .bind(session_id)
    .fetch_optional(&data.pool)
    .await
    else {
        return;
    };
    let Some(session) = session else {
        return followup_ephemeral(ctx, comp, err_embed("Not Found", "Session not found.")).await;
    };

    let caller = comp.user.id.get() as i64;
    if !tournaments::is_admin_or_super(&data.pool, caller, session.tournament_id)
        .await
        .unwrap_or(false)
    {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Permission Denied",
                "Only tournament admins can claim qualifier runs.",
            ),
        )
        .await;
    }

    if let Ok(Some(row)) = qualifiers::claim_qualifier_session(&data.pool, session_id, caller).await
    {
        if let Ok(tm) = teams::get_team_by_id(&data.pool, row.team_id).await
            && let Some(ch_id) = tm.channel_id
        {
            let _ = ChannelId::new(ch_id as u64)
                .send_message(
                    &ctx.http,
                    CreateMessage::new().embed(info_embed(
                        "🛡️ Organizer Assigned for Qualifier",
                        format!(
                            "<@{caller}> has claimed your **{}** session (#{})!",
                            QualifierTrack::parse(&row.qualifier_type).label(),
                            row.id
                        ),
                    )),
                )
                .await;
        }
        followup_ephemeral(
            ctx,
            comp,
            ok_embed(
                "Session Claimed",
                format!(
                    "Claimed qualifier session #{} for **{}** (`{}`).",
                    row.id, row.team_name, row.qualifier_type
                ),
            ),
        )
        .await;
    }
}

async fn handle_tie_keep(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    raw_tid: &str,
    raw_team_id: &str,
    track_str: &str,
) {
    let (Ok(tournament_id), Ok(team_id)) = (raw_tid.parse::<i32>(), raw_team_id.parse::<i32>())
    else {
        return;
    };
    let _ = comp.defer_ephemeral(&ctx.http).await;

    let caller = comp.user.id.get() as i64;
    if !tournaments::is_admin_or_super(&data.pool, caller, tournament_id)
        .await
        .unwrap_or(false)
    {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Permission Denied",
                "Only tournament admins can resolve tie discretion.",
            ),
        )
        .await;
    }

    let keep = QualifierTrack::parse(track_str);
    let _ = sqlx::query(
        "INSERT INTO qualifier_tie_resolutions (tournament_id, team_id, keep_track, resolved_by)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (tournament_id, team_id)
         DO UPDATE SET keep_track = $3, resolved_by = $4, resolved_at = NOW()",
    )
    .bind(tournament_id)
    .bind(team_id)
    .bind(keep.as_str())
    .bind(caller)
    .execute(&data.pool)
    .await;

    let team_name = teams::get_team_by_id(&data.pool, team_id)
        .await
        .map(|t| t.name)
        .unwrap_or_else(|_| format!("Team #{team_id}"));

    followup_ephemeral(
        ctx,
        comp,
        ok_embed(
            "Tie Discretion Saved",
            format!(
                "Kept **{}**'s **{}** score (other track disregarded). Re-run `/qualifier leaderboard` or `/qualifier finalize`.",
                team_name,
                keep.label()
            ),
        ),
    )
    .await;
}

async fn handle_match_timer(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    raw_match_id: &str,
    kind: &str,
) {
    let Ok(match_id) = raw_match_id.parse::<i32>() else {
        return;
    };
    let _ = comp.defer_ephemeral(&ctx.http).await;

    let Ok(match_row) = matches::get_match(&data.pool, match_id, None).await else {
        return followup_ephemeral(ctx, comp, err_embed("Not Found", "Match not found.")).await;
    };
    let Ok(settings) = tournaments::get_settings(&data.pool, match_row.tournament_id).await else {
        return;
    };

    let (timer_kind, mins, label) = if kind.starts_with("fc") {
        (
            "fc_prep",
            settings.fc_prep_minutes.max(1),
            "Initial FC Prep",
        )
    } else {
        (
            "next_hit_prep",
            settings.next_hit_prep_minutes.max(1),
            "Next-Hit Prep",
        )
    };

    let now = Utc::now();
    let expires = now + Duration::minutes(mins as i64);
    let _ = sqlx::query(
        "INSERT INTO match_timers
             (tournament_id, match_id, timer_kind, channel_id, duration_seconds, started_at, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(match_row.tournament_id)
    .bind(match_id)
    .bind(timer_kind)
    .bind(comp.channel_id.get() as i64)
    .bind(mins * 60)
    .bind(now)
    .bind(expires)
    .execute(&data.pool)
    .await;

    let _ = comp
        .channel_id
        .send_message(
            &ctx.http,
            CreateMessage::new().embed(
                CreateEmbed::new()
                    .title(format!("⏱️ {label} Timer — Match #{match_id} ({mins}m)"))
                    .description(format!(
                        "Started by <@{}> • Expires <t:{}:R> (<t:{}:T>)",
                        comp.user.id.get(),
                        expires.timestamp(),
                        expires.timestamp()
                    ))
                    .color(Colour::BLURPLE),
            ),
        )
        .await;

    followup_ephemeral(
        ctx,
        comp,
        ok_embed(
            "Timer Started",
            format!("{label} ({mins}m) timer posted in channel."),
        ),
    )
    .await;
}

async fn handle_help_select(ctx: &Context, comp: &ComponentInteraction) {
    let selected = match &comp.data.kind {
        ComponentInteractionDataKind::StringSelect { values } => values.first().map(String::as_str),
        _ => None,
    };
    let Some(key) = selected else {
        return;
    };
    let embed = help_embed_for_key(key);
    let _ = comp
        .create_response(
            &ctx.http,
            CreateInteractionResponse::UpdateMessage(
                CreateInteractionResponseMessage::new().embed(embed),
            ),
        )
        .await;
}

async fn handle_base_replace_cancel(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    token: &str,
) {
    let _ = comp.defer_ephemeral(&ctx.http).await;
    let key = format!("pending_base_replace:{token}");
    let _ = sqlx::query("DELETE FROM settings WHERE key = $1")
        .bind(&key)
        .execute(&data.pool)
        .await;
    let _ = comp
        .message
        .clone()
        .edit(&ctx.http, EditMessage::new().components(vec![]))
        .await;
    followup_ephemeral(
        ctx,
        comp,
        info_embed(
            "Replacement Cancelled",
            "Existing submitted base and screenshot were kept untouched.",
        ),
    )
    .await;
}

async fn handle_base_replace(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    token: &str,
) {
    let _ = comp.defer_ephemeral(&ctx.http).await;

    #[derive(serde::Deserialize)]
    struct PendingBaseReplace {
        match_id: i32,
        team_id: i32,
        district: i32,
        link: String,
        screenshot_url: String,
        submitter_id: i64,
    }

    let key = format!("pending_base_replace:{token}");
    let raw: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = $1")
        .bind(&key)
        .fetch_optional(&data.pool)
        .await
        .unwrap_or(None);

    let Some(json_str) = raw else {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Expired",
                "That base replacement request has expired. Run `/base submit` again.",
            ),
        )
        .await;
    };
    let Ok(req) = serde_json::from_str::<PendingBaseReplace>(&json_str) else {
        return;
    };
    let caller = comp.user.id.get() as i64;
    if caller != req.submitter_id {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Permission Denied",
                "Only the original submitter can confirm this replacement.",
            ),
        )
        .await;
    }

    let _ = sqlx::query("DELETE FROM settings WHERE key = $1")
        .bind(&key)
        .execute(&data.pool)
        .await;

    let Ok(match_row) = matches::get_match(&data.pool, req.match_id, None).await else {
        return;
    };
    let Ok(settings) = tournaments::get_settings(&data.pool, match_row.tournament_id).await else {
        return;
    };
    let Ok((active, _)) =
        matches::get_active_districts_for_match(&data.pool, match_row.id, &settings).await
    else {
        return;
    };

    match bases::save_base_and_recompute_order(
        &data.pool,
        &match_row,
        &settings,
        req.team_id,
        req.district,
        &req.link,
        &req.screenshot_url,
        caller,
        &active,
    )
    .await
    {
        Ok(res) => {
            let _ = comp
                .message
                .clone()
                .edit(&ctx.http, EditMessage::new().components(vec![]))
                .await;
            let extra = if res.team_completed_now {
                let first_note = res
                    .first_attacker_team_id
                    .map(|fid| {
                        let fname = if fid == match_row.team1_id {
                            &match_row.team1_name
                        } else {
                            &match_row.team2_name
                        };
                        format!("\n⚔️ **First Attacker:** {fname}")
                    })
                    .unwrap_or_default();
                format!("\n🎉 All active bases complete!{first_note}")
            } else {
                format!(
                    "\nRemaining: {}",
                    res.missing_districts
                        .iter()
                        .map(|&d| district_name(d))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };

            followup_ephemeral(
                ctx,
                comp,
                ok_embed(
                    "Base Replaced",
                    format!(
                        "Updated **{}** ({}/{} active districts).{extra}",
                        district_name(req.district),
                        res.submitted_active_count,
                        res.total_active_count
                    ),
                ),
            )
            .await;
        }
        Err(e) => followup_ephemeral(ctx, comp, err_embed(e.title(), e.user_message())).await,
    }
}

async fn handle_proposal_decision(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    raw_pid: &str,
    accepted: bool,
) {
    let Ok(pid) = raw_pid.parse::<i32>() else {
        return;
    };
    let _ = comp.defer_ephemeral(&ctx.http).await;

    let Ok(prop) = matches::get_match_proposal(&data.pool, pid).await else {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed("Not Found", "Proposal no longer exists."),
        )
        .await;
    };
    if prop.status != "pending" {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Already Handled",
                format!("Proposal is already `{}`.", prop.status),
            ),
        )
        .await;
    }

    let Ok(match_row) = matches::get_match(&data.pool, prop.match_id, None).await else {
        return;
    };
    let caller = comp.user.id.get() as i64;
    let is_admin = tournaments::is_admin_or_super(&data.pool, caller, prop.tournament_id)
        .await
        .unwrap_or(false);

    let opp_id = if prop.proposed_by_team_id == match_row.team1_id {
        match_row.team2_id
    } else {
        match_row.team1_id
    };
    let opp_role = teams::get_member_role_in_team(&data.pool, opp_id, caller)
        .await
        .unwrap_or(None);

    if accepted {
        if !is_admin && !matches!(opp_role.as_deref(), Some("leader") | Some("sudo")) {
            return followup_ephemeral(
                ctx,
                comp,
                err_embed(
                    "Permission Denied",
                    "Only the opposing team's Leader/Co-Leader (or an admin) can accept this proposal.",
                ),
            )
            .await;
        }

        let _ = sqlx::query(
            "UPDATE match_proposals SET status = 'accepted', opponent_accepted_by = $1, opponent_accepted_at = NOW() WHERE id = $2",
        )
        .bind(caller)
        .bind(pid)
        .execute(&data.pool)
        .await;

        let btns = vec![CreateActionRow::Buttons(vec![
            CreateButton::new(format!("mt:prop_conf:{pid}"))
                .label("🛡️ Admin Confirm & Schedule")
                .style(ButtonStyle::Primary),
            CreateButton::new(format!("mt:prop_dec:{pid}"))
                .label("❌ Cancel")
                .style(ButtonStyle::Secondary),
        ])];
        let _ = comp
            .message
            .clone()
            .edit(&ctx.http, EditMessage::new().components(btns))
            .await;
        let _ = comp
            .channel_id
            .send_message(
                &ctx.http,
                CreateMessage::new().embed(ok_embed(
                    format!("✅ Proposal Accepted — Match #{}", match_row.id),
                    format!(
                        "<@{caller}> accepted **<t:{}:F>**.\nAn admin can now click **Admin Confirm & Schedule**.",
                        prop.proposed_time.timestamp()
                    ),
                )),
            )
            .await;
        followup_ephemeral(
            ctx,
            comp,
            ok_embed("Accepted", "Awaiting admin confirmation."),
        )
        .await;
    } else {
        let own_role = teams::get_member_role_in_team(&data.pool, prop.proposed_by_team_id, caller)
            .await
            .unwrap_or(None);
        if !is_admin
            && !matches!(opp_role.as_deref(), Some("leader") | Some("sudo"))
            && !matches!(own_role.as_deref(), Some("leader") | Some("sudo"))
        {
            return followup_ephemeral(
                ctx,
                comp,
                err_embed(
                    "Permission Denied",
                    "Only participating team leaders or admins can decline/cancel a proposal.",
                ),
            )
            .await;
        }
        let _ = sqlx::query("UPDATE match_proposals SET status = 'declined' WHERE id = $1")
            .bind(pid)
            .execute(&data.pool)
            .await;
        let _ = comp
            .message
            .clone()
            .edit(&ctx.http, EditMessage::new().components(vec![]))
            .await;
        let _ = comp
            .channel_id
            .send_message(
                &ctx.http,
                CreateMessage::new().embed(info_embed(
                    format!("❌ Time Proposal Declined — Match #{}", match_row.id),
                    format!("Declined by <@{caller}>. Propose a new time with `/match propose`."),
                )),
            )
            .await;
        followup_ephemeral(ctx, comp, ok_embed("Declined", "Proposal closed.")).await;
    }
}

async fn handle_proposal_confirm(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    raw_pid: &str,
) {
    let Ok(pid) = raw_pid.parse::<i32>() else {
        return;
    };
    let _ = comp.defer_ephemeral(&ctx.http).await;

    let Ok(prop) = matches::get_match_proposal(&data.pool, pid).await else {
        return followup_ephemeral(ctx, comp, err_embed("Not Found", "Proposal not found.")).await;
    };
    let caller = comp.user.id.get() as i64;
    if !tournaments::is_admin_or_super(&data.pool, caller, prop.tournament_id)
        .await
        .unwrap_or(false)
    {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Permission Denied",
                "Only tournament admins can finalize schedules.",
            ),
        )
        .await;
    }
    let Ok(m) = matches::get_match(&data.pool, prop.match_id, None).await else {
        return;
    };
    let Ok(t) = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(prop.tournament_id)
        .fetch_one(&data.pool)
        .await
    else {
        return;
    };
    let Ok(s) = tournaments::get_settings(&data.pool, t.id).await else {
        return;
    };

    if let Err(e) = apply_match_schedule(
        &ctx.http,
        &data.pool,
        &data.caches,
        &t,
        &s,
        &m,
        prop.proposed_time,
    )
    .await
    {
        return followup_ephemeral(ctx, comp, err_embed(e.title(), e.user_message())).await;
    }

    let _ = sqlx::query("UPDATE match_proposals SET status = 'confirmed' WHERE id = $1")
        .bind(pid)
        .execute(&data.pool)
        .await;
    let _ = comp
        .message
        .clone()
        .edit(&ctx.http, EditMessage::new().components(vec![]))
        .await;

    followup_ephemeral(
        ctx,
        comp,
        ok_embed(
            "Match Scheduled",
            format!(
                "Confirmed Match #{} for **<t:{}:F>**.",
                m.id,
                prop.proposed_time.timestamp()
            ),
        ),
    )
    .await;
}

async fn handle_next_district_select(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    raw_mid: &str,
) {
    let Ok(mid) = raw_mid.parse::<i32>() else {
        return;
    };
    let _ = comp.defer_ephemeral(&ctx.http).await;

    let selected = match &comp.data.kind {
        ComponentInteractionDataKind::StringSelect { values } => values.first().cloned(),
        _ => None,
    };
    let Some(Ok(d_num)) = selected.map(|v| v.parse::<i32>()) else {
        return;
    };
    let Ok(mut m) = matches::get_match(&data.pool, mid, None).await else {
        return followup_ephemeral(ctx, comp, err_embed("Not Found", "Match not found.")).await;
    };
    let caller = comp.user.id.get() as i64;
    let Ok(Some(tm)) =
        matches::get_user_team_in_match(&data.pool, caller, &m, &["leader", "sudo", "member"])
            .await
    else {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Not on Match Roster",
                "Only roster members of either team in this match can pick Next Target.",
            ),
        )
        .await;
    };

    if let Err(e) = matches::set_next_district(&data.pool, &m, tm.id, d_num).await {
        return followup_ephemeral(ctx, comp, err_embed(e.title(), e.user_message())).await;
    }
    if tm.id == m.team1_id {
        m.team1_next_district = Some(d_num);
    } else {
        m.team2_next_district = Some(d_num);
    }

    if let Ok(t) = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(m.tournament_id)
        .fetch_one(&data.pool)
        .await
        && let Ok(s) = tournaments::get_settings(&data.pool, t.id).await
    {
        refresh_scoreboard_message(&ctx.http, &data.pool, &t, &s, &m, None).await;
    }

    let _ = comp
        .channel_id
        .send_message(
            &ctx.http,
            CreateMessage::new().embed(info_embed(
                format!("🎯 Next District Declared — Match #{mid}"),
                format!(
                    "**{}** selected **{}** as next target.",
                    tm.name,
                    district_name(d_num)
                ),
            )),
        )
        .await;

    followup_ephemeral(
        ctx,
        comp,
        ok_embed(
            "Next Target Set",
            format!(
                "Next target for **{}**: **{}**",
                tm.name,
                district_name(d_num)
            ),
        ),
    )
    .await;
}

async fn handle_open_report_modal(ctx: &Context, comp: &ComponentInteraction, raw_mid: &str) {
    let modal = CreateModal::new(
        format!("mt:rep_modal:{raw_mid}"),
        format!("Report Violation / DC — Match #{raw_mid}"),
    )
    .components(vec![
        CreateActionRow::InputText(
            CreateInputText::new(
                InputTextStyle::Short,
                "Category (prep_time / disconnect / force_quit / other)",
                "category",
            )
            .value("prep_time")
            .required(true),
        ),
        CreateActionRow::InputText(
            CreateInputText::new(
                InputTextStyle::Short,
                "District (e.g. Peak, WV, optional)",
                "district",
            )
            .required(false),
        ),
        CreateActionRow::InputText(
            CreateInputText::new(
                InputTextStyle::Paragraph,
                "Details (timestamps, undeployed troop/spell space, proof)",
                "details",
            )
            .required(true),
        ),
    ]);
    let _ = comp
        .create_response(&ctx.http, CreateInteractionResponse::Modal(modal))
        .await;
}

async fn handle_report_modal_submit(
    ctx: &Context,
    modal: &ModalInteraction,
    data: &BotData,
    raw_mid: &str,
    fields: &HashMap<String, String>,
) {
    let Ok(mid) = raw_mid.parse::<i32>() else {
        return;
    };
    let _ = modal.defer_ephemeral(&ctx.http).await;

    let Ok(m) = matches::get_match(&data.pool, mid, None).await else {
        return modal_followup_ephemeral(ctx, modal, err_embed("Not Found", "Match not found."))
            .await;
    };
    let Ok(t) = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(m.tournament_id)
        .fetch_one(&data.pool)
        .await
    else {
        return;
    };
    let Ok(s) = tournaments::get_settings(&data.pool, t.id).await else {
        return;
    };

    let caller = modal.user.id.get() as i64;
    let Ok(Some(reporting_team)) =
        matches::get_user_team_in_match(&data.pool, caller, &m, &["leader", "sudo", "member"])
            .await
    else {
        return modal_followup_ephemeral(
            ctx,
            modal,
            err_embed(
                "Permission Denied",
                "Only players in this match can file reports.",
            ),
        )
        .await;
    };

    let cat_raw = fields
        .get("category")
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_else(|| "other".into());
    let category = match cat_raw.as_str() {
        "prep_time" | "prep" | "late" => "prep_time",
        "disconnect" | "dc" => "disconnect",
        "force_quit" | "fq" => "force_quit",
        "chat_violation" | "chat" => "chat_violation",
        _ => "other",
    };

    let reported_team_id = if category == "disconnect" {
        reporting_team.id
    } else if reporting_team.id == m.team1_id {
        m.team2_id
    } else {
        m.team1_id
    };
    let d_num = fields.get("district").and_then(|s| resolve_district(s));
    let details = fields
        .get("details")
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty());

    match matches::create_match_report(
        &data.pool,
        m.id,
        t.id,
        reported_team_id,
        reporting_team.id,
        caller,
        category,
        d_num,
        details,
    )
    .await
    {
        Ok(rep) => {
            let rep_name = if reported_team_id == m.team1_id {
                &m.team1_name
            } else {
                &m.team2_name
            };
            let pen_amt = if category == "disconnect" {
                s.disconnect_penalty_thousandths
            } else {
                s.prep_penalty_thousandths
            };
            if let Some(log_ch) = s.admin_log_channel_id {
                let embed = CreateEmbed::new()
                    .title(format!("🚩 Match Report #{} — Match #{}", rep.id, m.id))
                    .description(format!(
                        "**Category:** `{category}`\n**Reported Team:** {rep_name}\n**District:** {}\n**By:** <@{caller}>\n{}",
                        d_num.map(district_name).unwrap_or("Match"),
                        details.map(|d| format!("**Details:** {d}")).unwrap_or_default()
                    ))
                    .color(Colour::RED);
                let btns = vec![CreateActionRow::Buttons(vec![
                    CreateButton::new(format!("mt:rep_act:{}:pen", rep.id))
                        .label(format!("💸 Apply -{} Penalty", format_thousandths(pen_amt)))
                        .style(ButtonStyle::Danger),
                    CreateButton::new(format!("mt:rep_act:{}:warn", rep.id))
                        .label("⚠️ Issue Warning")
                        .style(ButtonStyle::Primary),
                    CreateButton::new(format!("mt:rep_act:{}:dismiss", rep.id))
                        .label("🗑️ Dismiss")
                        .style(ButtonStyle::Secondary),
                ])];
                let _ = ChannelId::new(log_ch as u64)
                    .send_message(
                        &ctx.http,
                        CreateMessage::new().embed(embed).components(btns),
                    )
                    .await;
            }
            modal_followup_ephemeral(
                ctx,
                modal,
                ok_embed(
                    format!("Report #{} Sent", rep.id),
                    "Tournament admins received your report in `#admin-log`.",
                ),
            )
            .await;
        }
        Err(e) => {
            modal_followup_ephemeral(ctx, modal, err_embed(e.title(), e.user_message())).await
        }
    }
}

async fn handle_report_action(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    raw_rid: &str,
    action: &str,
) {
    let Ok(rid) = raw_rid.parse::<i32>() else {
        return;
    };
    let _ = comp.defer_ephemeral(&ctx.http).await;

    let Ok(rep) = matches::get_match_report(&data.pool, rid).await else {
        return followup_ephemeral(ctx, comp, err_embed("Not Found", "Report not found.")).await;
    };
    let caller = comp.user.id.get() as i64;
    if !tournaments::is_admin_or_super(&data.pool, caller, rep.tournament_id)
        .await
        .unwrap_or(false)
    {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Permission Denied",
                "Only tournament admins can resolve match reports.",
            ),
        )
        .await;
    }

    let Ok(m) = matches::get_match(&data.pool, rep.match_id, None).await else {
        return;
    };
    let Ok(t) = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(rep.tournament_id)
        .fetch_one(&data.pool)
        .await
    else {
        return;
    };
    let Ok(s) = tournaments::get_settings(&data.pool, t.id).await else {
        return;
    };
    let target_team = teams::get_team_by_id(&data.pool, rep.reported_team_id)
        .await
        .ok();
    let tname = target_team
        .as_ref()
        .map(|x| x.name.as_str())
        .unwrap_or("Team");

    match action {
        "pen" => {
            let pen_amt = if rep.category == "disconnect" {
                s.disconnect_penalty_thousandths
            } else {
                s.prep_penalty_thousandths
            };
            let _ = sqlx::query(
                "INSERT INTO match_penalties
                     (match_id, team_id, tournament_id, district, reason, penalty_thousandths, notes, reported_by, issued_by)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(m.id)
            .bind(rep.reported_team_id)
            .bind(t.id)
            .bind(rep.district)
            .bind(&rep.category)
            .bind(pen_amt)
            .bind(rep.details.as_deref().unwrap_or("Applied from report"))
            .bind(rep.reporter_id)
            .bind(caller)
            .execute(&data.pool)
            .await;

            let _ = sqlx::query(
                "UPDATE match_reports SET status = 'penalized', resolved_by = $1, resolved_at = NOW() WHERE id = $2",
            )
            .bind(caller)
            .bind(rid)
            .execute(&data.pool)
            .await;

            refresh_scoreboard_message(&ctx.http, &data.pool, &t, &s, &m, None).await;
            if let Some(mc) = m.match_channel_id {
                let _ = ChannelId::new(mc as u64)
                    .send_message(
                        &ctx.http,
                        CreateMessage::new().embed(err_embed(
                            format!("💸 Penalty Applied — Match #{}", m.id),
                            format!(
                                "**Team:** {tname}\n**Reason:** `{}`\n**Penalty:** `-{}`",
                                rep.category,
                                format_thousandths(pen_amt)
                            ),
                        )),
                    )
                    .await;
            }
            followup_ephemeral(
                ctx,
                comp,
                ok_embed(
                    "Penalty Applied",
                    format!("-{} applied to **{tname}**.", format_thousandths(pen_amt)),
                ),
            )
            .await;
        }
        "warn" => {
            let _ = sqlx::query(
                "INSERT INTO match_warnings (match_id, team_id, tournament_id, reason, notes, issued_by)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(m.id)
            .bind(rep.reported_team_id)
            .bind(t.id)
            .bind(&rep.category)
            .bind(rep.details.as_deref())
            .bind(caller)
            .execute(&data.pool)
            .await;

            let _ = sqlx::query(
                "UPDATE match_reports SET status = 'warned', resolved_by = $1, resolved_at = NOW() WHERE id = $2",
            )
            .bind(caller)
            .bind(rid)
            .execute(&data.pool)
            .await;

            if let Some(mc) = m.match_channel_id {
                let _ = ChannelId::new(mc as u64)
                    .send_message(
                        &ctx.http,
                        CreateMessage::new().embed(info_embed(
                            format!("⚠️ Official Warning — Match #{}", m.id),
                            format!("**Team:** {tname}\n**Reason:** `{}`", rep.category),
                        )),
                    )
                    .await;
            }
            followup_ephemeral(
                ctx,
                comp,
                ok_embed("Warning Issued", format!("Warning logged for **{tname}**.")),
            )
            .await;
        }
        _ => {
            let _ = sqlx::query(
                "UPDATE match_reports SET status = 'dismissed', resolved_by = $1, resolved_at = NOW() WHERE id = $2",
            )
            .bind(caller)
            .bind(rid)
            .execute(&data.pool)
            .await;
            followup_ephemeral(
                ctx,
                comp,
                info_embed("Dismissed", format!("Report #{rid} dismissed.")),
            )
            .await;
        }
    }

    let _ = comp
        .message
        .clone()
        .edit(&ctx.http, EditMessage::new().components(vec![]))
        .await;
}

async fn handle_open_score_pad_modal(ctx: &Context, comp: &ComponentInteraction, raw_mid: &str) {
    let modal = CreateModal::new(
        format!("mt:pad_modal:{raw_mid}"),
        format!("Quick Score Pad — Match #{raw_mid}"),
    )
    .components(vec![
        CreateActionRow::InputText(
            CreateInputText::new(
                InputTextStyle::Short,
                "District (Peak, WV, BC, BW, DC, GQ, SP, GM)",
                "district",
            )
            .required(true),
        ),
        CreateActionRow::InputText(
            CreateInputText::new(
                InputTextStyle::Short,
                "District Stars AFTER Hit (0-3)",
                "stars",
            )
            .required(true),
        ),
        CreateActionRow::InputText(
            CreateInputText::new(
                InputTextStyle::Short,
                "District Percent AFTER Hit (0-100)",
                "percent",
            )
            .required(true),
        ),
        CreateActionRow::InputText(
            CreateInputText::new(
                InputTextStyle::Short,
                "Disconnect Retry? (yes/no, optional)",
                "dc",
            )
            .required(false),
        ),
        CreateActionRow::InputText(
            CreateInputText::new(
                InputTextStyle::Short,
                "Admin Override: Attacker Discord ID (optional)",
                "attacker_id",
            )
            .required(false),
        ),
    ]);
    let _ = comp
        .create_response(&ctx.http, CreateInteractionResponse::Modal(modal))
        .await;
}

async fn handle_score_pad_submit(
    ctx: &Context,
    modal: &ModalInteraction,
    data: &BotData,
    raw_mid: &str,
    fields: &HashMap<String, String>,
) {
    let Ok(mid) = raw_mid.parse::<i32>() else {
        return;
    };
    let _ = modal.defer_ephemeral(&ctx.http).await;

    let Ok(m) = matches::get_match(&data.pool, mid, None).await else {
        return modal_followup_ephemeral(ctx, modal, err_embed("Not Found", "Match not found."))
            .await;
    };
    if m.status != "active" {
        return modal_followup_ephemeral(
            ctx,
            modal,
            err_embed(
                "Match Not Active",
                format!("Match #{mid} is `{}`.", m.status),
            ),
        )
        .await;
    }

    let Ok(t) = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(m.tournament_id)
        .fetch_one(&data.pool)
        .await
    else {
        return;
    };
    let Ok(s) = tournaments::get_settings(&data.pool, t.id).await else {
        return;
    };

    let caller = modal.user.id.get() as i64;
    let is_admin = tournaments::is_admin_or_super(&data.pool, caller, t.id)
        .await
        .unwrap_or(false);

    let attacker_id = fields
        .get("attacker_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(caller);

    if attacker_id != caller && !is_admin {
        return modal_followup_ephemeral(
            ctx,
            modal,
            err_embed(
                "Permission Denied",
                "Only admins can log hits for another player ID.",
            ),
        )
        .await;
    }

    let tm = match matches::get_user_team_in_match(
        &data.pool,
        attacker_id,
        &m,
        &["leader", "sudo", "member"],
    )
    .await
    {
        Ok(Some(team)) => team,
        _ => {
            return modal_followup_ephemeral(
                ctx,
                modal,
                err_embed(
                    "Attacker Not on Roster",
                    format!("<@{attacker_id}> is not on either team's roster in Match #{mid}."),
                ),
            )
            .await;
        }
    };

    if !is_admin && tm.id != m.team1_id && tm.id != m.team2_id {
        return;
    }
    if !is_admin {
        let caller_team =
            matches::get_user_team_in_match(&data.pool, caller, &m, &["leader", "sudo", "member"])
                .await
                .unwrap_or(None);
        if caller_team.is_none() {
            return modal_followup_ephemeral(
                ctx,
                modal,
                err_embed(
                    "Permission Denied",
                    "Only tournament admins or roster members in this match can use Quick Score Pad.",
                ),
            )
            .await;
        }
    }

    let dist_str = fields.get("district").map(String::as_str).unwrap_or("");
    let Some(d_num) = resolve_district(dist_str) else {
        return modal_followup_ephemeral(
            ctx,
            modal,
            err_embed(
                "Invalid District",
                format!("Unknown district `{dist_str}`."),
            ),
        )
        .await;
    };
    let (active, _) = matches::get_active_districts_for_match(&data.pool, mid, &s)
        .await
        .unwrap_or_default();
    if !active.contains(&d_num) {
        return modal_followup_ephemeral(
            ctx,
            modal,
            err_embed(
                "District Unavailable",
                format!(
                    "**{}** is banned or disabled in Match #{mid}.",
                    district_name(d_num)
                ),
            ),
        )
        .await;
    }

    let Ok(stars) = fields
        .get("stars")
        .map(|x| x.trim())
        .unwrap_or("")
        .parse::<i32>()
    else {
        return modal_followup_ephemeral(ctx, modal, err_embed("Invalid Stars", "Enter 0-3."))
            .await;
    };
    let Ok(percent) = fields
        .get("percent")
        .map(|x| x.trim())
        .unwrap_or("")
        .parse::<i32>()
    else {
        return modal_followup_ephemeral(ctx, modal, err_embed("Invalid Percent", "Enter 0-100."))
            .await;
    };
    let is_dc = matches!(
        fields.get("dc").map(|x| x.trim().to_lowercase()).as_deref(),
        Some("yes" | "y" | "true" | "1")
    );

    match attacks::log_single_hit(
        &data.pool,
        &m,
        &s,
        tm.id,
        d_num,
        attacks::HitInput {
            attacker_id,
            stars_after: stars,
            percent_after: percent,
            is_disconnect_retry: is_dc,
            is_voided: false,
        },
        caller,
    )
    .await
    {
        Ok(res) => {
            let refreshed = matches::get_match(&data.pool, mid, None).await.unwrap_or(m);
            refresh_scoreboard_message(&ctx.http, &data.pool, &t, &s, &refreshed, None).await;
            let hit_budget = s
                .max_hits_per_player
                .map(|lim| format!(" • Hits used: **{}/{lim}**", res.attacker_used_hits))
                .unwrap_or_default();
            modal_followup_ephemeral(
                ctx,
                modal,
                ok_embed(
                    format!("Hit #{} Logged — {}", res.attack_num, district_name(d_num)),
                    format!(
                        "**{}** (<@{attacker_id}>) → **{}★ {}%**{}{hit_budget}",
                        tm.name,
                        res.effective_stars,
                        res.effective_percent,
                        if res.was_disconnect_capped {
                            " *(DC 2★ cap)*"
                        } else {
                            ""
                        }
                    ),
                ),
            )
            .await;
        }
        Err(e) => {
            modal_followup_ephemeral(ctx, modal, err_embed(e.title(), e.user_message())).await
        }
    }
}

async fn handle_bulk_bases_modal(
    ctx: &Context,
    modal: &ModalInteraction,
    data: &BotData,
    raw_mid: &str,
    raw_tid: &str,
    fields: &HashMap<String, String>,
) {
    let (Ok(mid), Ok(team_id)) = (raw_mid.parse::<i32>(), raw_tid.parse::<i32>()) else {
        return;
    };
    let _ = modal.defer_ephemeral(&ctx.http).await;

    let Ok(m) = matches::get_match(&data.pool, mid, None).await else {
        return modal_followup_ephemeral(ctx, modal, err_embed("Not Found", "Match not found."))
            .await;
    };
    let Ok(s) = tournaments::get_settings(&data.pool, m.tournament_id).await else {
        return;
    };
    let Ok((active, _)) = matches::get_active_districts_for_match(&data.pool, mid, &s).await else {
        return;
    };

    let caller = modal.user.id.get() as i64;
    let links_raw = fields.get("links").cloned().unwrap_or_default();
    let existing = bases::get_bases_for_team_match(&data.pool, team_id, mid)
        .await
        .unwrap_or_default();
    let existing_urls: HashMap<i32, String> = existing
        .into_iter()
        .map(|b| (b.district, b.screenshot_url))
        .collect();

    let mut saved = Vec::new();
    let mut errors = Vec::new();
    for line in links_raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let link = line.trim_matches(|c| c == '<' || c == '>');
        let Some(d_num) = get_district_from_link(link) else {
            errors.push(format!("Could not detect district in: `{link}`"));
            continue;
        };
        if !active.contains(&d_num) {
            errors.push(format!(
                "{} is banned/disabled for Match #{mid}.",
                district_name(d_num)
            ));
            continue;
        }
        let img = existing_urls.get(&d_num).map(String::as_str).unwrap_or("");
        match bases::save_base_and_recompute_order(
            &data.pool, &m, &s, team_id, d_num, link, img, caller, &active,
        )
        .await
        {
            Ok(_) => saved.push(district_name(d_num).to_string()),
            Err(e) => errors.push(format!("{}: {}", district_name(d_num), e.user_message())),
        }
    }

    let err_txt = if errors.is_empty() {
        String::new()
    } else {
        format!("\n\n**Warnings:**\n• {}", errors.join("\n• "))
    };
    modal_followup_ephemeral(
        ctx,
        modal,
        ok_embed(
            format!("Bulk Base Links Staged — Match #{mid}"),
            format!(
                "**Saved Links ({}):** {}\nUpload each district's screenshot with `/base submit` to complete readiness.{err_txt}",
                saved.len(),
                if saved.is_empty() { "None".into() } else { saved.join(", ") }
            ),
        ),
    )
    .await;
}

async fn handle_spawn_bracket_next(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    raw_tid: &str,
) {
    let Ok(tid) = raw_tid.parse::<i32>() else {
        return;
    };
    let Some(guild_id) = comp.guild_id else {
        return;
    };
    let _ = comp.defer_ephemeral(&ctx.http).await;

    let caller = comp.user.id.get() as i64;
    if !tournaments::is_admin_or_super(&data.pool, caller, tid)
        .await
        .unwrap_or(false)
    {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Permission Denied",
                "Only tournament admins can advance the bracket.",
            ),
        )
        .await;
    }
    let Ok(t) = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(tid)
        .fetch_one(&data.pool)
        .await
    else {
        return;
    };
    let Ok(s) = tournaments::get_settings(&data.pool, tid).await else {
        return;
    };

    match advance_ready_bracket_matches(&ctx.http, &data.pool, &data.caches, guild_id, &t, &s).await
    {
        Ok(created) if created.is_empty() => {
            followup_ephemeral(
                ctx,
                comp,
                info_embed(
                    "No Ready Slots",
                    "All ready bracket matchups are already created.",
                ),
            )
            .await;
        }
        Ok(created) => {
            let _ = comp
                .message
                .clone()
                .edit(&ctx.http, EditMessage::new().components(vec![]))
                .await;
            let lines: Vec<String> = created
                .into_iter()
                .map(|(m, lbl)| {
                    format!(
                        "• `{}` ({lbl}) — Match **#{}**: {} vs {}",
                        m.bracket_slot.as_deref().unwrap_or(""),
                        m.id,
                        m.team1_name,
                        m.team2_name
                    )
                })
                .collect();
            followup_ephemeral(
                ctx,
                comp,
                ok_embed("Bracket Matches Created", lines.join("\n")),
            )
            .await;
        }
        Err(e) => followup_ephemeral(ctx, comp, err_embed(e.title(), e.user_message())).await,
    }
}

async fn handle_pagination(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    token: &str,
    raw_page: &str,
) {
    let Ok(page) = raw_page.parse::<usize>() else {
        return;
    };
    let Some((embed, rows)) = build_paginated_page(&data.pool, token, page).await else {
        return followup_ephemeral(
            ctx,
            comp,
            err_embed(
                "Expired",
                "Pagination data expired. Re-run the `/stats` command.",
            ),
        )
        .await;
    };
    let _ = comp
        .create_response(
            &ctx.http,
            CreateInteractionResponse::UpdateMessage(
                CreateInteractionResponseMessage::new()
                    .embed(embed)
                    .components(rows),
            ),
        )
        .await;
}

async fn handle_global_stats_switch(
    ctx: &Context,
    comp: &ComponentInteraction,
    data: &BotData,
    kind: &str,
    raw_id: &str,
) {
    let selected = match &comp.data.kind {
        ComponentInteractionDataKind::StringSelect { values } => values.first().map(String::as_str),
        _ => None,
    };
    let selected_tid = match selected {
        Some("all") | None => None,
        Some(v) => v.parse::<i32>().ok(),
    };

    let result = if kind == "p" {
        let Ok(pid) = raw_id.parse::<i64>() else {
            return;
        };
        let uname = match UserId::new(pid as u64).to_user(&ctx.http).await {
            Ok(u) => u.name,
            Err(_) => format!("Player {pid}"),
        };
        build_global_player_view(&data.pool, pid, &uname, selected_tid).await
    } else {
        let Ok(anchor_tid) = raw_id.parse::<i32>() else {
            return;
        };
        let tname: String = sqlx::query_scalar("SELECT name FROM teams WHERE id = $1")
            .bind(anchor_tid)
            .fetch_optional(&data.pool)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        if tname.is_empty() {
            return;
        }
        build_global_team_view(&data.pool, &tname, selected_tid).await
    };

    if let Ok((embed, rows)) = result {
        let _ = comp
            .create_response(
                &ctx.http,
                CreateInteractionResponse::UpdateMessage(
                    CreateInteractionResponseMessage::new()
                        .embed(embed)
                        .components(rows),
                ),
            )
            .await;
    }
}
