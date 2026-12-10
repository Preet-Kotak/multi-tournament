use std::collections::{HashMap, HashSet};

use chrono::Utc;
use poise::CreateReply;
use serenity::all::{
    Attachment, ButtonStyle, ChannelId, Colour, CreateActionRow, CreateAttachment, CreateButton,
    CreateEmbed, CreateInputText, CreateMessage, CreateModal, InputTextStyle,
};

use crate::db::models::Tournament;
use crate::db::queries::{bases, matches, teams, tournaments};
use crate::discord::messages::{err_embed, info_embed, ok_embed, warn_embed};
use crate::discord::{
    BotData, Context, ac_district, ac_match_pending, ac_team_approved, ac_tournament,
    require_guild, require_tournament_admin, send_embed,
};
use crate::domain::districts::{district_name, get_district_from_link, resolve_district};
use crate::domain::schedule::compute_base_deadline;
use crate::error::{BotError, BotResult};
use crate::render::base_matrix::{BaseMatrixRow, render_base_matrix_png};
use crate::services::cloudinary::{download_image_bytes, upload_bytes_to_cloudinary};
use crate::services::infrastructure::{deliver_team_bases_screenshots, send_admin_log};

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum SendTargetArg {
    #[name = "Tournament Default"]
    Default,
    #[name = "Attacking Team Channel"]
    TeamChannel,
    #[name = "Match Channel"]
    MatchChannel,
}

#[poise::command(
    slash_command,
    guild_only,
    subcommands(
        "submit",
        "submit_bulk",
        "save_vault",
        "reuse",
        "view",
        "send",
        "status",
        "remind",
        "reset_reminder"
    ),
    subcommand_required
)]
pub async fn base(_ctx: Context<'_>) -> BotResult<()> {
    Ok(())
}

/// Submit a district base link & screenshot for a match
#[poise::command(slash_command)]
pub async fn submit(
    ctx: Context<'_>,
    #[description = "Clash of Clans Capital base share link"] link: String,
    #[description = "Screenshot of the base"] screenshot: Attachment,
    #[description = "Pending or scheduled match (auto-detected inside match/team channels)"]
    #[autocomplete = "ac_match_pending"]
    match_id: Option<String>,
    #[description = "(Admin only) Team to submit for"]
    #[autocomplete = "ac_team_approved"]
    team: Option<String>,
    #[description = "Overwrite immediately if already submitted?"] replace: Option<bool>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    let guild_id = require_guild(ctx)?;
    if !screenshot
        .content_type
        .as_deref()
        .unwrap_or("")
        .starts_with("image/")
    {
        return Err(BotError::Validation(
            "Screenshot must be a valid image file (PNG/JPG/WEBP).".into(),
        ));
    }

    let clean_link = link
        .trim()
        .trim_matches(|c| c == '<' || c == '>')
        .to_string();
    let district = get_district_from_link(&clean_link).ok_or_else(|| {
        BotError::Validation(
            "Could not detect a Capital district from that link. Copy the full Clash of Clans Capital layout share link.".into(),
        )
    })?;

    let caller = ctx.author().id.get() as i64;
    let match_row = matches::resolve_match_from_context(
        &ctx.data().pool,
        match_id.as_deref(),
        ctx.channel_id().get() as i64,
        caller,
        Some(guild_id.get() as i64),
    )
    .await?;
    let mid = match_row.id;
    let t = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(match_row.tournament_id)
        .fetch_one(&ctx.data().pool)
        .await?;
    if t.server_id != Some(guild_id.get() as i64) {
        return Err(BotError::MatchNotFound(mid));
    }
    if !matches!(match_row.status.as_str(), "pending" | "scheduled") {
        return Err(BotError::Validation(
            "Bases can only be submitted for pending or scheduled matches.".into(),
        ));
    }
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let is_admin = tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id).await?;

    let (active, banned) =
        matches::get_active_districts_for_match(&ctx.data().pool, mid, &s).await?;
    if banned.contains(&district) {
        return Err(BotError::Validation(format!(
            "**{}** is banned for Match #{mid} — no base submission needed.",
            district_name(district)
        )));
    }
    if !active.contains(&district) {
        return Err(BotError::Validation(format!(
            "**{}** is not enabled in **{}**.",
            district_name(district),
            t.name
        )));
    }

    let target_team = if is_admin && team.is_some() {
        let tn = team.unwrap_or_default();
        let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &tn).await?;
        if tm.id != match_row.team1_id && tm.id != match_row.team2_id {
            return Err(BotError::Validation(format!(
                "**{}** is not in Match #{mid}.",
                tm.name
            )));
        }
        tm
    } else {
        matches::get_user_team_in_match(&ctx.data().pool, caller, &match_row, &["leader", "sudo"])
            .await?
            .ok_or_else(|| {
                BotError::PermissionDenied(
                    "Only a team Leader/Co-Leader in this match (or an admin) can submit bases."
                        .into(),
                )
            })?
    };

    if !s.allow_base_reuse
        && let Some(prev_mid) =
            bases::has_used_link_before(&ctx.data().pool, target_team.id, mid, &clean_link).await?
    {
        return Err(BotError::Validation(format!(
            "Base reuse is disabled in **{}** — **{}** already used this exact layout link in Match #{prev_mid}.",
            t.name, target_team.name
        )));
    }

    // Deadline enforcement (admins bypass)
    if !is_admin && let Some(sched) = match_row.scheduled_time {
        let (deadline, kind) = compute_base_deadline(sched, &s);
        if Utc::now() >= deadline {
            let existing_cnt =
                bases::get_bases_for_team_match(&ctx.data().pool, target_team.id, mid)
                    .await?
                    .iter()
                    .filter(|b| active.contains(&b.district) && !b.screenshot_url.trim().is_empty())
                    .count();
            return send_embed(
                ctx,
                err_embed(
                    "Base Submission Deadline Passed",
                    format!(
                        "The **{}** deadline passed <t:{}:R> (<t:{}:F>).\n\
                         Submitted: **{}/{}** active districts.\nContact an admin to supply missing bases.",
                        kind.label(),
                        deadline.timestamp(),
                        deadline.timestamp(),
                        existing_cnt,
                        active.len()
                    ),
                ),
                true,
            )
            .await;
        }
    }

    let already_exists: Option<i32> = sqlx::query_scalar(
        "SELECT id FROM bases WHERE team_id = $1 AND match_id = $2 AND district = $3 AND screenshot_url <> ''",
    )
    .bind(target_team.id)
    .bind(mid)
    .bind(district)
    .fetch_optional(&ctx.data().pool)
    .await?;

    let bytes = download_image_bytes(&ctx.data().http_client, &screenshot.url).await?;
    let mut stored_url = upload_bytes_to_cloudinary(
        &ctx.data().http_client,
        &ctx.data().config,
        bytes.clone(),
        &screenshot.filename,
        &format!("base_{}_{}_{}", mid, target_team.id, district),
        &format!("tournament_{}_bases", t.id),
    )
    .await;

    if let Some(img_ch) = s.admin_image_channel_id {
        let content = format!(
            "Match #{} | Team: {} | District: {} | By <@{}>",
            mid,
            target_team.name,
            district_name(district),
            caller
        );
        if let Ok(msg) = ChannelId::new(img_ch as u64)
            .send_message(
                ctx.http(),
                CreateMessage::new()
                    .content(content)
                    .add_file(CreateAttachment::bytes(bytes, screenshot.filename.clone())),
            )
            .await
            && stored_url.is_none()
        {
            stored_url = msg.attachments.first().map(|a| a.url.clone());
        }
    }

    let final_url = stored_url.unwrap_or_else(|| screenshot.url.clone());

    if already_exists.is_some() && !replace.unwrap_or(false) {
        let token = format!(
            "{:x}",
            (Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64) ^ (caller as u64)
        );
        let payload = serde_json::json!({
            "match_id": mid,
            "team_id": target_team.id,
            "district": district,
            "link": clean_link,
            "screenshot_url": final_url,
            "submitter_id": caller,
        })
        .to_string();

        sqlx::query(
            "INSERT INTO settings (key, value) VALUES ($1, $2)
             ON CONFLICT (key) DO UPDATE SET value = $2, updated_at = NOW()",
        )
        .bind(format!("pending_base_replace:{token}"))
        .bind(payload)
        .execute(&ctx.data().pool)
        .await?;

        let btns = vec![CreateActionRow::Buttons(vec![
            CreateButton::new(format!("mt:base_rep:{token}"))
                .label("Yes, Replace Base")
                .style(ButtonStyle::Danger),
            CreateButton::new(format!("mt:base_rep_cancel:{token}"))
                .label("Cancel (Keep Existing)")
                .style(ButtonStyle::Secondary),
        ])];
        ctx.send(
            CreateReply::default()
                .embed(warn_embed(
                    "Base Already Submitted",
                    format!(
                        "**{}** already has a base for **{}** in Match #{mid}.\nConfirm replacement below or click Cancel (or pass `replace: true`).",
                        target_team.name,
                        district_name(district)
                    ),
                ))
                .components(btns)
                .ephemeral(true),
        )
        .await?;
        return Ok(());
    }

    let outcome = bases::save_base_and_recompute_order(
        &ctx.data().pool,
        &match_row,
        &s,
        target_team.id,
        district,
        &clean_link,
        &final_url,
        caller,
        &active,
    )
    .await?;

    let mut desc = format!(
        "**District:** {}\n**Links:** {}/{} active districts",
        district_name(district),
        outcome.submitted_active_count,
        outcome.total_active_count
    );

    if outcome.team_completed_now {
        desc.push_str("\n\n🎉 **All active bases & screenshots submitted!**");
        if let Some(fid) = outcome.first_attacker_team_id {
            let fname = if fid == match_row.team1_id {
                &match_row.team1_name
            } else {
                &match_row.team2_name
            };
            desc.push_str(&format!(
                "\n⚔️ **First Attacker Locked:** {fname} (submitted later)"
            ));
        }
        send_admin_log(
            ctx.http(),
            &s,
            ok_embed(
                format!("All Bases Submitted — Match #{mid}"),
                format!(
                    "**{}** completed all {}/{} active bases.",
                    target_team.name, outcome.submitted_active_count, outcome.total_active_count
                ),
            ),
        )
        .await;
    } else {
        if !outcome.missing_districts.is_empty() {
            let rem = outcome
                .missing_districts
                .iter()
                .map(|&d| district_name(d))
                .collect::<Vec<_>>()
                .join(", ");
            desc.push_str(&format!("\n**Missing Bases:** {rem}"));
        }
        let img_only_missing: Vec<i32> = outcome
            .screenshot_missing_districts
            .iter()
            .copied()
            .filter(|d| !outcome.missing_districts.contains(d))
            .collect();
        if !img_only_missing.is_empty() {
            let rem_img = img_only_missing
                .iter()
                .map(|&d| district_name(d))
                .collect::<Vec<_>>()
                .join(", ");
            desc.push_str(&format!("\n**Needs Screenshot:** {rem_img}"));
        }
        if let Some(&next_missing) = outcome
            .missing_districts
            .first()
            .or_else(|| outcome.screenshot_missing_districts.first())
        {
            desc.push_str(&format!(
                "\n💡 **Next Suggested:** {}",
                district_name(next_missing)
            ));
        }
    }

    send_embed(
        ctx,
        ok_embed(format!("Base Saved — {}", target_team.name), desc),
        true,
    )
    .await
}

/// Stage multiple base links at once via modal (auto-detects districts)
#[poise::command(slash_command)]
pub async fn submit_bulk(
    ctx: poise::ApplicationContext<'_, BotData, BotError>,
    #[description = "Pending or scheduled match (auto-detected inside match/team channels)"]
    #[autocomplete = "ac_match_pending"]
    match_id: Option<String>,
    #[description = "(Admin only) Team to stage links for"]
    #[autocomplete = "ac_team_approved"]
    team: Option<String>,
) -> BotResult<()> {
    let pctx = poise::Context::Application(ctx);
    let guild_id = require_guild(pctx)?;
    let caller = ctx.interaction.user.id.get() as i64;
    let m = matches::resolve_match_from_context(
        &ctx.data.pool,
        match_id.as_deref(),
        ctx.interaction.channel_id.get() as i64,
        caller,
        Some(guild_id.get() as i64),
    )
    .await?;
    let is_admin = tournaments::is_admin_or_super(&ctx.data.pool, caller, m.tournament_id).await?;
    let target_team = if is_admin && let Some(tn) = team {
        teams::get_team_by_name(&ctx.data.pool, m.tournament_id, &tn).await?
    } else {
        matches::get_user_team_in_match(&ctx.data.pool, caller, &m, &["leader", "sudo"])
            .await?
            .ok_or_else(|| {
                BotError::PermissionDenied(
                    "Only a team Leader/Co-Leader in this match (or admin) can bulk stage links."
                        .into(),
                )
            })?
    };

    let modal = CreateModal::new(
        format!("mt:bulk_bases:{}:{}", m.id, target_team.id),
        format!("Bulk Stage Base Links — Match #{}", m.id),
    )
    .components(vec![CreateActionRow::InputText(
        CreateInputText::new(
            InputTextStyle::Paragraph,
            "Paste CoC Capital layout links (one per line)",
            "links",
        )
        .placeholder("https://link.clashofclans.com/en?action=OpenLayout&id=CC...\nhttps://link.clashofclans.com/...")
        .required(true),
    )]);
    ctx.interaction
        .create_response(
            &ctx.serenity_context.http,
            serenity::all::CreateInteractionResponse::Modal(modal),
        )
        .await?;
    Ok(())
}

/// Save a reusable layout + screenshot into your Team Base Vault
#[poise::command(slash_command)]
pub async fn save_vault(
    ctx: Context<'_>,
    #[description = "Clash of Clans Capital base share link"] link: String,
    #[description = "Preset label (e.g. anti-miner-1, main)"] label: String,
    #[description = "Screenshot of the base"] screenshot: Attachment,
    #[description = "(Admin only) Team name"]
    #[autocomplete = "ac_team_approved"]
    team: Option<String>,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    let guild_id = require_guild(ctx)?;
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        Some(guild_id.get() as i64),
        false,
    )
    .await?;
    let caller = ctx.author().id.get() as i64;
    let is_admin = tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id).await?;
    let clean_link = link
        .trim()
        .trim_matches(|c| c == '<' || c == '>')
        .to_string();
    let d_num = get_district_from_link(&clean_link)
        .ok_or_else(|| BotError::Validation("Could not detect district from link.".into()))?;

    let target_team = if is_admin && let Some(tn) = team {
        teams::get_team_by_name(&ctx.data().pool, t.id, &tn).await?
    } else {
        teams::resolve_user_team_in_tournament(&ctx.data().pool, t.id, caller)
            .await?
            .ok_or_else(|| {
                BotError::Validation("You are not registered on a team in this tournament.".into())
            })?
    };

    let bytes = download_image_bytes(&ctx.data().http_client, &screenshot.url).await?;
    let uploaded = upload_bytes_to_cloudinary(
        &ctx.data().http_client,
        &ctx.data().config,
        bytes,
        &screenshot.filename,
        &format!("vault_{}_{}_{}", target_team.id, d_num, label.trim()),
        &format!("tournament_{}_vault", t.id),
    )
    .await
    .unwrap_or_else(|| screenshot.url.clone());

    let saved = bases::upsert_vault_base(
        &ctx.data().pool,
        target_team.id,
        t.id,
        d_num,
        &label,
        &clean_link,
        &uploaded,
        caller,
    )
    .await?;

    send_embed(
        ctx,
        ok_embed(
            "Saved to Team Base Vault",
            format!(
                "**Team:** {}\n**District:** {}\n**Preset Label:** `{}`\nReuse in any match via `/base reuse`.",
                target_team.name,
                district_name(saved.district),
                saved.label
            ),
        ),
        true,
    )
    .await
}

/// Reuse a saved layout + screenshot from your Team Base Vault into a match
#[poise::command(slash_command)]
pub async fn reuse(
    ctx: Context<'_>,
    #[description = "District to populate"]
    #[autocomplete = "ac_district"]
    district: String,
    #[description = "Vault preset label (defaults to most recent for this district)"] label: Option<
        String,
    >,
    #[description = "Match ID (auto-detected inside match/team channels)"]
    #[autocomplete = "ac_match_pending"]
    match_id: Option<String>,
    #[description = "(Admin only) Team name"]
    #[autocomplete = "ac_team_approved"]
    team: Option<String>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    let guild_id = require_guild(ctx)?;
    let caller = ctx.author().id.get() as i64;
    let m = matches::resolve_match_from_context(
        &ctx.data().pool,
        match_id.as_deref(),
        ctx.channel_id().get() as i64,
        caller,
        Some(guild_id.get() as i64),
    )
    .await?;
    let s = tournaments::get_settings(&ctx.data().pool, m.tournament_id).await?;
    let is_admin =
        tournaments::is_admin_or_super(&ctx.data().pool, caller, m.tournament_id).await?;

    if !s.allow_base_reuse && !is_admin {
        return Err(BotError::Validation(
            "Base reuse from the vault is disabled for this tournament.".into(),
        ));
    }

    let d_num = resolve_district(&district)
        .ok_or_else(|| BotError::Validation(format!("Unknown district `{district}`.")))?;
    let (active, banned) =
        matches::get_active_districts_for_match(&ctx.data().pool, m.id, &s).await?;
    if banned.contains(&d_num) || !active.contains(&d_num) {
        return Err(BotError::Validation(format!(
            "**{}** is banned or disabled for Match #{}.",
            district_name(d_num),
            m.id
        )));
    }

    let target_team = if is_admin && let Some(tn) = team {
        teams::get_team_by_name(&ctx.data().pool, m.tournament_id, &tn).await?
    } else {
        matches::get_user_team_in_match(&ctx.data().pool, caller, &m, &["leader", "sudo"])
            .await?
            .ok_or_else(|| {
                BotError::PermissionDenied(
                    "Only a team Leader/Co-Leader in this match (or admin) can reuse bases.".into(),
                )
            })?
    };

    let vault = bases::get_vault_base(&ctx.data().pool, target_team.id, d_num, label.as_deref())
        .await?
        .ok_or_else(|| {
            BotError::Validation(format!(
                "No saved vault layout found for **{}** ({}). Save one first with `/base save-vault`.",
                target_team.name,
                district_name(d_num)
            ))
        })?;

    if !s.allow_base_reuse
        && let Some(prev_mid) =
            bases::has_used_link_before(&ctx.data().pool, target_team.id, m.id, &vault.link).await?
    {
        return Err(BotError::Validation(format!(
            "Base reuse is disabled — `{}` was already used in Match #{prev_mid}.",
            vault.label
        )));
    }

    let outcome = bases::save_base_and_recompute_order(
        &ctx.data().pool,
        &m,
        &s,
        target_team.id,
        d_num,
        &vault.link,
        &vault.screenshot_url,
        caller,
        &active,
    )
    .await?;
    bases::mark_vault_base_used(&ctx.data().pool, vault.id, m.id).await?;

    send_embed(
        ctx,
        ok_embed(
            format!("Reused Vault Base — Match #{}", m.id),
            format!(
                "Applied `{}` for **{}** ({}/{} active districts ready).",
                vault.label,
                district_name(d_num),
                outcome.submitted_active_count,
                outcome.total_active_count
            ),
        ),
        true,
    )
    .await
}

/// View submitted bases for a match (own team or any team as Admin)
#[poise::command(slash_command)]
pub async fn view(
    ctx: Context<'_>,
    #[description = "Match ID"]
    #[autocomplete = "ac_match_pending"]
    match_id: String,
    #[description = "(Admin only) Team to view"]
    #[autocomplete = "ac_team_approved"]
    team: Option<String>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    let guild_id = require_guild(ctx)?;
    let mid = matches::parse_match_id(&match_id)?;
    let match_row = matches::get_match(&ctx.data().pool, mid, None).await?;
    let t = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(match_row.tournament_id)
        .fetch_one(&ctx.data().pool)
        .await?;
    if t.server_id != Some(guild_id.get() as i64) {
        return Err(BotError::MatchNotFound(mid));
    }

    let caller = ctx.author().id.get() as i64;
    let is_admin = tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id).await?;
    let target_team = if is_admin {
        let tn = team.ok_or_else(|| {
            BotError::Validation("As an admin, specify the `team` parameter to view bases.".into())
        })?;
        teams::get_team_by_name(&ctx.data().pool, t.id, &tn).await?
    } else {
        matches::get_user_team_in_match(
            &ctx.data().pool,
            caller,
            &match_row,
            &["leader", "sudo", "member"],
        )
        .await?
        .ok_or_else(|| {
            BotError::PermissionDenied("You are not a member of either team in this match.".into())
        })?
    };

    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let (active, _) = matches::get_active_districts_for_match(&ctx.data().pool, mid, &s).await?;
    let active_set: HashSet<i32> = active.into_iter().collect();
    let list = bases::get_bases_for_team_match(&ctx.data().pool, target_team.id, mid).await?;

    let filtered: Vec<_> = list
        .into_iter()
        .filter(|b| active_set.contains(&b.district))
        .collect();
    if filtered.is_empty() {
        return send_embed(
            ctx,
            info_embed(
                format!("Bases — {}", target_team.name),
                format!("No active bases submitted for Match #{mid}."),
            ),
            true,
        )
        .await;
    }

    for b in filtered {
        let embed = CreateEmbed::new()
            .title(format!("🗺️ {}", district_name(b.district)))
            .field("Team", &target_team.name, true)
            .field("Match", format!("#{mid}"), true)
            .field("Base Link", &b.link, false)
            .image(&b.screenshot_url)
            .color(Colour::BLURPLE);
        ctx.send(CreateReply::default().embed(embed).ephemeral(true))
            .await?;
    }
    Ok(())
}

/// Manually deliver a team's base screenshots to opponent or match channel (Admin)
#[poise::command(slash_command)]
pub async fn send(
    ctx: Context<'_>,
    #[description = "Match ID"]
    #[autocomplete = "ac_match_pending"]
    match_id: String,
    #[description = "Team whose bases to send"]
    #[autocomplete = "ac_team_approved"]
    team: String,
    #[description = "Delivery destination"] target: Option<SendTargetArg>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    let guild_id = require_guild(ctx)?;
    let mid = matches::parse_match_id(&match_id)?;
    let m = matches::get_match(&ctx.data().pool, mid, None).await?;
    let t = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(m.tournament_id)
        .fetch_one(&ctx.data().pool)
        .await?;
    if t.server_id != Some(guild_id.get() as i64) {
        return Err(BotError::MatchNotFound(mid));
    }
    require_tournament_admin(ctx, t.id, &t.name).await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    let defending = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;
    let attacking_id = if defending.id == m.team1_id {
        m.team2_id
    } else if defending.id == m.team2_id {
        m.team1_id
    } else {
        return Err(BotError::Validation(format!(
            "**{}** is not in Match #{mid}.",
            defending.name
        )));
    };
    let attacking = teams::get_team_by_id(&ctx.data().pool, attacking_id).await?;

    let mode = match target.unwrap_or(SendTargetArg::Default) {
        SendTargetArg::TeamChannel => "team_channel",
        SendTargetArg::MatchChannel => "match_channel",
        SendTargetArg::Default => s.screenshot_delivery_target.as_str(),
    };

    let dest = if mode == "match_channel" {
        m.match_channel_id
            .map(|c| ChannelId::new(c as u64))
            .unwrap_or(ctx.channel_id())
    } else {
        attacking
            .channel_id
            .or(m.match_channel_id)
            .map(|c| ChannelId::new(c as u64))
            .unwrap_or(ctx.channel_id())
    };

    let (sent, total, failed) = deliver_team_bases_screenshots(
        ctx.http(),
        &ctx.data().pool,
        &ctx.data().http_client,
        &t,
        &s,
        &m,
        &defending,
        &attacking,
        dest,
    )
    .await?;

    if sent == 0 {
        return Err(BotError::Validation(format!(
            "No deliverable base screenshots found for **{}** in Match #{mid}.",
            defending.name
        )));
    }

    let fail_note = if failed.is_empty() {
        String::new()
    } else {
        format!(
            "\n⚠️ Failed downloads: {}",
            failed
                .into_iter()
                .map(district_name)
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    send_embed(
        ctx,
        ok_embed(
            "Bases Delivered",
            format!(
                "Sent **{sent}/{total}** active screenshots of **{}** to <#{}>.{fail_note}",
                defending.name,
                dest.get()
            ),
        ),
        true,
    )
    .await
}

/// Check base submission status (matrix PNG for admins without match_id)
#[poise::command(slash_command)]
pub async fn status(
    ctx: Context<'_>,
    #[description = "Match ID (omit as Admin for full tournament matrix PNG)"]
    #[autocomplete = "ac_match_pending"]
    match_id: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(false);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let guild_id = require_guild(ctx)?;
    let caller = ctx.author().id.get() as i64;

    if match_id.is_none() {
        let t = tournaments::resolve_tournament(
            &ctx.data().pool,
            None,
            Some(guild_id.get() as i64),
            false,
        )
        .await?;
        require_tournament_admin(ctx, t.id, &t.name).await?;
        let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

        let match_list = sqlx::query_as::<_, crate::db::models::MatchRow>(
            "SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
             FROM matches m
             JOIN teams t1 ON m.team1_id = t1.id
             JOIN teams t2 ON m.team2_id = t2.id
             WHERE m.tournament_id = $1 AND m.status IN ('pending', 'scheduled')
             ORDER BY m.id ASC",
        )
        .bind(t.id)
        .fetch_all(&ctx.data().pool)
        .await?;

        if match_list.is_empty() {
            return send_embed(
                ctx,
                info_embed("Base Status", "No pending or scheduled matches."),
                eph,
            )
            .await;
        }

        let match_ids: Vec<i32> = match_list.iter().map(|m| m.id).collect();
        let raw_bases: Vec<(i32, i32, i32, String)> = sqlx::query_as(
            "SELECT match_id, team_id, district, screenshot_url FROM bases WHERE match_id = ANY($1)",
        )
        .bind(&match_ids)
        .fetch_all(&ctx.data().pool)
        .await?;
        let mut ready_map: HashMap<(i32, i32), HashSet<i32>> = HashMap::new();
        let mut link_only_map: HashMap<(i32, i32), HashSet<i32>> = HashMap::new();
        for (mid, tid, d, url) in raw_bases {
            if url.trim().is_empty() {
                link_only_map.entry((mid, tid)).or_default().insert(d);
            } else {
                ready_map.entry((mid, tid)).or_default().insert(d);
            }
        }
        let all_bans: Vec<(i32, Option<i32>)> = sqlx::query_as(
            "SELECT match_id, banned_district FROM match_bans WHERE match_id = ANY($1)",
        )
        .bind(&match_ids)
        .fetch_all(&ctx.data().pool)
        .await?;

        let mut bans_by_match: HashMap<i32, Vec<i32>> = HashMap::new();
        for (mid, bd) in all_bans {
            if let Some(d) = bd {
                bans_by_match.entry(mid).or_default().push(d);
            }
        }

        let mut matrix_rows = Vec::with_capacity(match_list.len() * 2);
        for m in &match_list {
            let banned = bans_by_match.get(&m.id).map(Vec::as_slice).unwrap_or(&[]);
            let active_set: HashSet<i32> =
                crate::domain::districts::compute_active_districts(&s.enabled_districts, banned)
                    .into_iter()
                    .collect();
            let banned_set: HashSet<i32> = banned.iter().copied().collect();

            for (tid, tname) in [(m.team1_id, &m.team1_name), (m.team2_id, &m.team2_name)] {
                matrix_rows.push(BaseMatrixRow {
                    match_id: m.id,
                    team_name: tname.clone(),
                    submitted: ready_map.get(&(m.id, tid)).cloned().unwrap_or_default(),
                    link_only: link_only_map.get(&(m.id, tid)).cloned().unwrap_or_default(),
                    active: active_set.clone(),
                    banned: banned_set.clone(),
                });
            }
        }

        let png = render_base_matrix_png(&t.name, &matrix_rows)?;
        ctx.send(
            CreateReply::default()
                .attachment(CreateAttachment::bytes(png, "base_status.png"))
                .ephemeral(eph),
        )
        .await?;
        return Ok(());
    }

    let mid = matches::parse_match_id(&match_id.unwrap())?;
    let m = matches::get_match(&ctx.data().pool, mid, None).await?;
    let t = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(m.tournament_id)
        .fetch_one(&ctx.data().pool)
        .await?;
    if t.server_id != Some(guild_id.get() as i64) {
        return Err(BotError::MatchNotFound(mid));
    }
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let is_admin = tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id).await?;
    let (active, banned) =
        matches::get_active_districts_for_match(&ctx.data().pool, mid, &s).await?;
    let sub_map = bases::get_submitted_districts_for_matches(&ctx.data().pool, &[mid]).await?;

    let target_teams: Vec<(i32, String)> = if is_admin {
        vec![
            (m.team1_id, m.team1_name.clone()),
            (m.team2_id, m.team2_name.clone()),
        ]
    } else {
        let tm = matches::get_user_team_in_match(
            &ctx.data().pool,
            caller,
            &m,
            &["leader", "sudo", "member"],
        )
        .await?
        .ok_or_else(|| BotError::PermissionDenied("You are not in this match.".into()))?;
        vec![(tm.id, tm.name)]
    };

    let mut embed = info_embed(
        format!("🗺️ Base Status — Match #{mid}"),
        if banned.is_empty() {
            format!("All {} enabled districts active.", active.len())
        } else {
            format!(
                "Banned: {}",
                banned
                    .iter()
                    .map(|&d| district_name(d))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        },
    );

    for (tid, tname) in target_teams {
        let sub = sub_map.get(&(mid, tid));
        let lines: Vec<String> = active
            .iter()
            .map(|&d| {
                let mark = if sub.is_some_and(|x| x.contains(&d)) {
                    "✅"
                } else {
                    "❌"
                };
                format!("{mark} {}", district_name(d))
            })
            .collect();
        let done = active
            .iter()
            .filter(|d| sub.is_some_and(|x| x.contains(d)))
            .count();
        embed = embed.field(
            format!("{tname} ({done}/{})", active.len()),
            lines.join("\n"),
            true,
        );
    }

    send_embed(ctx, embed, eph).await
}

/// Manually remind teams with missing bases (Tournament Admin)
#[poise::command(slash_command)]
pub async fn remind(
    ctx: Context<'_>,
    #[description = "(Optional) Specific team"]
    #[autocomplete = "ac_team_approved"]
    team: Option<String>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    let guild_id = require_guild(ctx)?;
    let t =
        tournaments::resolve_tournament(&ctx.data().pool, None, Some(guild_id.get() as i64), false)
            .await?;
    require_tournament_admin(ctx, t.id, &t.name).await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    let filter_tid = if let Some(tn) = team {
        Some(
            teams::get_team_by_name(&ctx.data().pool, t.id, &tn)
                .await?
                .id,
        )
    } else {
        None
    };

    let match_list = sqlx::query_as::<_, crate::db::models::MatchRow>(
        "SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
         FROM matches m
         JOIN teams t1 ON m.team1_id = t1.id
         JOIN teams t2 ON m.team2_id = t2.id
         WHERE m.tournament_id = $1 AND m.status IN ('pending', 'scheduled')
         ORDER BY m.id ASC",
    )
    .bind(t.id)
    .fetch_all(&ctx.data().pool)
    .await?;

    if match_list.is_empty() {
        return send_embed(
            ctx,
            info_embed("Base Reminders", "No pending/scheduled matches found."),
            true,
        )
        .await;
    }

    let match_ids: Vec<i32> = match_list.iter().map(|m| m.id).collect();
    let sub_map = bases::get_submitted_districts_for_matches(&ctx.data().pool, &match_ids).await?;
    let mut results = Vec::new();

    for m in match_list {
        let (active, _) =
            matches::get_active_districts_for_match(&ctx.data().pool, m.id, &s).await?;
        for tid in [m.team1_id, m.team2_id] {
            if filter_tid.is_some_and(|f| f != tid) {
                continue;
            }
            let Ok(tm) = teams::get_team_by_id(&ctx.data().pool, tid).await else {
                continue;
            };
            let sub = sub_map.get(&(m.id, tid));
            let missing: Vec<i32> = active
                .iter()
                .copied()
                .filter(|d| !sub.is_some_and(|x| x.contains(d)))
                .collect();

            if missing.is_empty() {
                results.push(format!("Match #{} **{}**: ✅ Complete", m.id, tm.name));
                continue;
            }
            let Some(ch) = tm.channel_id else {
                results.push(format!(
                    "Match #{} **{}**: ⚠️ No team channel ({} missing)",
                    m.id,
                    tm.name,
                    missing.len()
                ));
                continue;
            };

            let ping = tm.role_id.map(|r| format!("<@&{r}>")).unwrap_or_default();
            let list_str = missing
                .iter()
                .map(|&d| format!("❌ {}", district_name(d)))
                .collect::<Vec<_>>()
                .join("\n");
            let embed = warn_embed(
                format!("Missing Bases — Match #{}", m.id),
                format!("Please submit your remaining bases via `/base submit`:\n\n{list_str}"),
            );
            let _ = ChannelId::new(ch as u64)
                .send_message(ctx.http(), CreateMessage::new().content(ping).embed(embed))
                .await;
            results.push(format!(
                "Match #{} **{}**: 🔔 Reminded ({} missing)",
                m.id,
                tm.name,
                missing.len()
            ));
        }
    }

    send_embed(
        ctx,
        ok_embed("Base Reminders Sent", results.join("\n")),
        true,
    )
    .await
}

/// Reset the automatic base reminder flag for a match (Tournament Admin)
#[poise::command(slash_command)]
pub async fn reset_reminder(
    ctx: Context<'_>,
    #[description = "Match ID"]
    #[autocomplete = "ac_match_pending"]
    match_id: String,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    let guild_id = require_guild(ctx)?;
    let mid = matches::parse_match_id(&match_id)?;
    let m = matches::get_match(&ctx.data().pool, mid, None).await?;
    let t = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(m.tournament_id)
        .fetch_one(&ctx.data().pool)
        .await?;
    if t.server_id != Some(guild_id.get() as i64) {
        return Err(BotError::MatchNotFound(mid));
    }
    require_tournament_admin(ctx, t.id, &t.name).await?;

    sqlx::query("UPDATE matches SET base_reminder_sent = FALSE WHERE id = $1")
        .bind(mid)
        .execute(&ctx.data().pool)
        .await?;

    send_embed(
        ctx,
        ok_embed(
            "Reminder Reset",
            format!("Automatic base reminder re-armed for Match #{mid}."),
        ),
        true,
    )
    .await
}
