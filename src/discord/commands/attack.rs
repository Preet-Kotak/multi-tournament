use serenity::all::{ChannelId, Colour, CreateEmbed, CreateMessage, User};

use crate::db::models::{AttackRow, Tournament};
use crate::db::queries::{attacks, matches, teams, tournaments};
use crate::discord::messages::{info_embed, ok_embed, warn_embed};
use crate::discord::{
    Context, ac_district, ac_match_active, ac_match_active_or_done, ac_match_all, ac_team_approved,
    ac_tournament, require_guild, require_tournament_admin, send_embed,
};
use crate::domain::districts::{district_name, resolve_district};
use crate::domain::scoring::{format_thousandths, validate_attack_values};
use crate::error::{BotError, BotResult};
use crate::services::infrastructure::send_admin_log;
use crate::services::scoreboard::refresh_scoreboard_message;

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum PenaltyReasonArg {
    #[name = "Prep Time Exceeded (0.025)"]
    PrepTime,
    #[name = "Disconnect Retry (0.025)"]
    Disconnect,
    #[name = "Repeated Force Quit"]
    ForceQuit,
    #[name = "Clan Chat Violation"]
    ChatViolation,
    #[name = "Other"]
    Other,
}

impl PenaltyReasonArg {
    fn as_str(&self) -> &'static str {
        match self {
            Self::PrepTime => "prep_time",
            Self::Disconnect => "disconnect",
            Self::ForceQuit => "force_quit",
            Self::ChatViolation => "chat_violation",
            Self::Other => "other",
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::PrepTime => "Prep Time Exceeded",
            Self::Disconnect => "Disconnect Retry",
            Self::ForceQuit => "Repeated Force Quit",
            Self::ChatViolation => "Clan Chat Violation",
            Self::Other => "Rule Violation",
        }
    }
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum WarningReasonArg {
    #[name = "Force Quit"]
    ForceQuit,
    #[name = "Unnecessary Clan Chat"]
    ChatViolation,
    #[name = "Other"]
    Other,
}

impl WarningReasonArg {
    fn as_str(&self) -> &'static str {
        match self {
            Self::ForceQuit => "force_quit",
            Self::ChatViolation => "chat_violation",
            Self::Other => "other",
        }
    }
}

#[poise::command(
    slash_command,
    guild_only,
    subcommands(
        "log_hit",
        "log_district",
        "edit",
        "undo",
        "set_attacker",
        "warn",
        "penalty",
        "hits"
    ),
    subcommand_required
)]
pub async fn attack(_ctx: Context<'_>) -> BotResult<()> {
    Ok(())
}

#[allow(clippy::too_many_arguments)]
/// Log the next individual hit (1, 2, or 3 on Peak) on a district (Tournament Admin)
#[poise::command(slash_command)]
pub async fn log_hit(
    ctx: Context<'_>,
    #[description = "District"]
    #[autocomplete = "ac_district"]
    district: String,
    #[description = "Player who executed this hit"] attacker: User,
    #[description = "Total district stars AFTER this hit (0-3)"] stars: i32,
    #[description = "Total district percent AFTER this hit (0-100)"] percent: i32,
    #[description = "Active match (auto-detected inside match channels)"]
    #[autocomplete = "ac_match_active"]
    match_id: Option<String>,
    #[description = "Attacking team (auto-detected from attacker roster if omitted)"]
    #[autocomplete = "ac_team_approved"]
    team: Option<String>,
    #[description = "Disconnect retry? (caps stars at 2 + applies -0.025 penalty)"]
    disconnect_retry: Option<bool>,
    #[description = "Voided extra hit? (0 score impact, audit only)"] void_extra_hit: Option<bool>,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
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
    let m = matches::resolve_match_from_context(
        &ctx.data().pool,
        match_id.as_deref(),
        ctx.channel_id().get() as i64,
        caller,
        Some(guild_id.get() as i64),
    )
    .await?;
    let mid = m.id;
    let t = if let Some(tname) = tournament {
        tournaments::resolve_tournament(
            &ctx.data().pool,
            Some(&tname),
            Some(guild_id.get() as i64),
            false,
        )
        .await?
    } else {
        sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
            .bind(m.tournament_id)
            .fetch_one(&ctx.data().pool)
            .await?
    };
    if t.id != m.tournament_id {
        return Err(BotError::MatchNotFound(mid));
    }
    require_tournament_admin(ctx, t.id, &t.name).await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    let d_num = resolve_district(&district)
        .ok_or_else(|| BotError::Validation(format!("Unknown district `{district}`.")))?;
    if m.status != "active" {
        return Err(BotError::Validation(format!(
            "Match #{mid} is `{}` — must be active to log hits.",
            m.status
        )));
    }
    let (active, _) = matches::get_active_districts_for_match(&ctx.data().pool, mid, &s).await?;
    if !active.contains(&d_num) {
        return Err(BotError::Validation(format!(
            "**{}** is disabled or banned in Match #{mid}.",
            district_name(d_num)
        )));
    }

    let attacker_id = attacker.id.get() as i64;
    let tm = if let Some(team_name) = team {
        let resolved = teams::get_team_by_name(&ctx.data().pool, t.id, &team_name).await?;
        if resolved.id != m.team1_id && resolved.id != m.team2_id {
            return Err(BotError::Validation(format!(
                "**{}** is not playing in Match #{mid}.",
                resolved.name
            )));
        }
        resolved
    } else {
        matches::get_user_team_in_match(
            &ctx.data().pool,
            attacker_id,
            &m,
            &["leader", "sudo", "member"],
        )
        .await?
        .ok_or_else(|| {
            BotError::Validation(format!(
                "<@{attacker_id}> is not on either roster in Match #{mid}. Specify `team` explicitly or add them to the roster."
            ))
        })?
    };

    let res = attacks::log_single_hit(
        &ctx.data().pool,
        &m,
        &s,
        tm.id,
        d_num,
        attacks::HitInput {
            attacker_id,
            stars_after: stars,
            percent_after: percent,
            is_disconnect_retry: disconnect_retry.unwrap_or(false),
            is_voided: void_extra_hit.unwrap_or(false),
        },
        caller,
    )
    .await?;

    let refreshed_match = matches::get_match(&ctx.data().pool, mid, Some(t.id))
        .await
        .unwrap_or(m);
    refresh_scoreboard_message(ctx.http(), &ctx.data().pool, &t, &s, &refreshed_match, None).await;

    let hit_cap_str = match s.max_hits_per_player {
        Some(lim) if !res.counts_toward_limit => format!(
            "{}/{lim} (Peak final hit exempt ✨)",
            res.attacker_used_hits
        ),
        Some(lim) => format!("{}/{lim}", res.attacker_used_hits),
        None => format!("{} (unlimited)", res.attacker_used_hits),
    };
    let cap_note = if res.was_disconnect_capped {
        format!(
            "\n⚠️ Disconnect retry capped at {}★ and `-{}` penalty recorded.",
            s.disconnect_star_cap,
            format_thousandths(s.disconnect_penalty_thousandths)
        )
    } else {
        String::new()
    };
    let auto_timer_note = if s.auto_prep_timers && res.attack_num == 1 && !res.district_completed {
        format!(
            "\n⏱️ Auto-started {}m Next-Hit prep timer.",
            s.next_hit_prep_minutes.max(1)
        )
    } else {
        String::new()
    };

    let desc = format!(
        "**Match:** #{mid} | **Team:** {}\n\
         **District:** {} (Hit #{}/{})\n\
         **Attacker:** <@{attacker_id}> (`{hit_cap_str}` hits)\n\
         **Result:** {}★ {}% ({}){cap_note}{auto_timer_note}",
        tm.name,
        district_name(d_num),
        res.attack_num,
        s.expected_hits_for_district(d_num),
        res.effective_stars,
        res.effective_percent,
        if res.district_completed {
            "District Completed"
        } else {
            "In Progress"
        }
    );

    send_admin_log(
        ctx.http(),
        &s,
        info_embed(format!("⚔️ Hit Logged — {}", district_name(d_num)), &desc),
    )
    .await;

    send_embed(ctx, ok_embed("Hit Logged", desc), eph).await
}

#[allow(clippy::too_many_arguments)]
/// Log all 2 hits (or 3 hits on Peak) for a district at once (Tournament Admin)
#[poise::command(slash_command)]
pub async fn log_district(
    ctx: Context<'_>,
    #[description = "Active match"]
    #[autocomplete = "ac_match_active"]
    match_id: String,
    #[description = "District"]
    #[autocomplete = "ac_district"]
    district: String,
    #[description = "Attacking team"]
    #[autocomplete = "ac_team_approved"]
    team: String,
    #[description = "Hit 1 player"] attacker1: User,
    #[description = "Hit 1 stars (0-3)"] hit1_stars: i32,
    #[description = "Hit 1 percent (0-100)"] hit1_percent: i32,
    #[description = "Hit 2 stars (0-3)"] hit2_stars: i32,
    #[description = "Hit 2 percent (0-100)"] hit2_percent: i32,
    #[description = "Hit 2 player (defaults to Hit 1 player)"] attacker2: Option<User>,
    #[description = "Hit 3 player (for 3-hit Capital Peak)"] attacker3: Option<User>,
    #[description = "Hit 3 stars (0-3, for 3-hit Capital Peak)"] hit3_stars: Option<i32>,
    #[description = "Hit 3 percent (0-100, for 3-hit Capital Peak)"] hit3_percent: Option<i32>,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(false);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let guild_id = require_guild(ctx)?;
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        Some(guild_id.get() as i64),
        false,
    )
    .await?;
    require_tournament_admin(ctx, t.id, &t.name).await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    let d_num = resolve_district(&district)
        .ok_or_else(|| BotError::Validation(format!("Unknown district `{district}`.")))?;
    let mid = matches::parse_match_id(&match_id)?;
    let m = matches::get_match(&ctx.data().pool, mid, Some(t.id)).await?;
    if m.status != "active" {
        return Err(BotError::Validation(
            "Match must be active to log attacks.".into(),
        ));
    }
    let (active, _) = matches::get_active_districts_for_match(&ctx.data().pool, mid, &s).await?;
    if !active.contains(&d_num) {
        return Err(BotError::Validation(format!(
            "**{}** is disabled or banned in Match #{mid}.",
            district_name(d_num)
        )));
    }

    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;
    if tm.id != m.team1_id && tm.id != m.team2_id {
        return Err(BotError::Validation(format!(
            "**{}** is not playing in Match #{mid}.",
            tm.name
        )));
    }

    let existing_cnt: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM attacks WHERE match_id = $1 AND team_id = $2 AND district = $3",
    )
    .bind(mid)
    .bind(tm.id)
    .bind(d_num)
    .fetch_one(&ctx.data().pool)
    .await?;
    if existing_cnt > 0 {
        return Err(BotError::Validation(format!(
            "Hits are already logged for **{}** on **{}**. Use `/attack edit` or `/attack undo`.",
            tm.name,
            district_name(d_num)
        )));
    }

    let reporter = ctx.author().id.get() as i64;
    let a2 = attacker2.as_ref().unwrap_or(&attacker1);

    let r1 = attacks::log_single_hit(
        &ctx.data().pool,
        &m,
        &s,
        tm.id,
        d_num,
        attacks::HitInput {
            attacker_id: attacker1.id.get() as i64,
            stars_after: hit1_stars,
            percent_after: hit1_percent,
            is_disconnect_retry: false,
            is_voided: false,
        },
        reporter,
    )
    .await?;

    let r2 = attacks::log_single_hit(
        &ctx.data().pool,
        &m,
        &s,
        tm.id,
        d_num,
        attacks::HitInput {
            attacker_id: a2.id.get() as i64,
            stars_after: hit2_stars,
            percent_after: hit2_percent,
            is_disconnect_retry: false,
            is_voided: false,
        },
        reporter,
    )
    .await?;

    let mut summary = vec![
        format!(
            "Hit 1: <@{}> — {}★ {}%",
            attacker1.id.get(),
            r1.effective_stars,
            r1.effective_percent
        ),
        format!(
            "Hit 2: <@{}> — {}★ {}%",
            a2.id.get(),
            r2.effective_stars,
            r2.effective_percent
        ),
    ];

    if let (Some(h3s), Some(h3p)) = (hit3_stars, hit3_percent) {
        let a3 = attacker3.as_ref().unwrap_or(a2);
        let r3 = attacks::log_single_hit(
            &ctx.data().pool,
            &m,
            &s,
            tm.id,
            d_num,
            attacks::HitInput {
                attacker_id: a3.id.get() as i64,
                stars_after: h3s,
                percent_after: h3p,
                is_disconnect_retry: false,
                is_voided: false,
            },
            reporter,
        )
        .await?;
        summary.push(format!(
            "Hit 3: <@{}> — {}★ {}%{}",
            a3.id.get(),
            r3.effective_stars,
            r3.effective_percent,
            if !r3.counts_toward_limit {
                " *(exempt from 6-hit cap)*"
            } else {
                ""
            }
        ));
    }

    refresh_scoreboard_message(ctx.http(), &ctx.data().pool, &t, &s, &m, None).await;
    let body = summary.join("\n");
    send_admin_log(
        ctx.http(),
        &s,
        info_embed(
            format!(
                "⚔️ District Logged — {} ({})",
                district_name(d_num),
                tm.name
            ),
            format!("Match #{mid}\n{body}"),
        ),
    )
    .await;

    send_embed(
        ctx,
        ok_embed(
            format!("Logged {} — {}", district_name(d_num), tm.name),
            body,
        ),
        eph,
    )
    .await
}

/// Edit stars & percent of a logged hit (Tournament Admin)
#[allow(clippy::too_many_arguments)]
#[poise::command(slash_command)]
pub async fn edit(
    ctx: Context<'_>,
    #[description = "Match ID"]
    #[autocomplete = "ac_match_active_or_done"]
    match_id: String,
    #[description = "District"]
    #[autocomplete = "ac_district"]
    district: String,
    #[description = "Team"]
    #[autocomplete = "ac_team_approved"]
    team: String,
    #[description = "Hit number (1, 2, or 3)"] hit_number: i32,
    #[description = "New stars after this hit (0-3)"] stars: i32,
    #[description = "New percent after this hit (0-100)"] percent: i32,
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
    require_tournament_admin(ctx, t.id, &t.name).await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    let d_num = resolve_district(&district)
        .ok_or_else(|| BotError::Validation(format!("Unknown district `{district}`.")))?;
    let mid = matches::parse_match_id(&match_id)?;
    let m = matches::get_match(&ctx.data().pool, mid, Some(t.id)).await?;
    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;

    let mut tx = ctx.data().pool.begin().await?;
    let mut list = sqlx::query_as::<_, AttackRow>(
        "SELECT * FROM attacks WHERE match_id = $1 AND team_id = $2 AND district = $3 ORDER BY attack_num ASC",
    )
    .bind(mid)
    .bind(tm.id)
    .bind(d_num)
    .fetch_all(&mut *tx)
    .await?;

    let idx = usize::try_from(hit_number - 1)
        .ok()
        .filter(|&i| i < list.len())
        .ok_or_else(|| {
            BotError::Validation(format!(
                "Hit #{hit_number} does not exist for **{}** on **{}**.",
                tm.name,
                district_name(d_num)
            ))
        })?;

    let (sb, pb) = if idx > 0 {
        (list[idx - 1].stars_after, list[idx - 1].percent_after)
    } else {
        (0, 0)
    };
    validate_attack_values(sb, pb, stars, percent).map_err(BotError::Validation)?;
    list[idx].stars_after = stars;
    list[idx].percent_after = percent;

    // Validate downstream hits stay monotonic
    for i in (idx + 1)..list.len() {
        let prev = &list[i - 1];
        validate_attack_values(
            prev.stars_after,
            prev.percent_after,
            list[i].stars_after,
            list[i].percent_after,
        )
        .map_err(BotError::Validation)?;
        sqlx::query("UPDATE attacks SET stars_before = $1, percent_before = $2 WHERE id = $3")
            .bind(prev.stars_after)
            .bind(prev.percent_after)
            .bind(list[i].id)
            .execute(&mut *tx)
            .await?;
    }

    sqlx::query("UPDATE attacks SET stars_after = $1, percent_after = $2 WHERE id = $3")
        .bind(stars)
        .bind(percent)
        .bind(list[idx].id)
        .execute(&mut *tx)
        .await?;

    attacks::recompute_district_and_player_stats(&mut tx, &m, &s, tm.id, d_num).await?;
    tx.commit().await?;

    refresh_scoreboard_message(ctx.http(), &ctx.data().pool, &t, &s, &m, None).await;
    send_embed(
        ctx,
        ok_embed(
            "Hit Edited",
            format!(
                "Updated **{}** Hit #{hit_number} on **{}** to `{stars}★ {percent}%`.",
                tm.name,
                district_name(d_num)
            ),
        ),
        true,
    )
    .await
}

/// Undo/remove the latest hit on a district (Tournament Admin)
#[poise::command(slash_command)]
pub async fn undo(
    ctx: Context<'_>,
    #[description = "Match ID"]
    #[autocomplete = "ac_match_active_or_done"]
    match_id: String,
    #[description = "District"]
    #[autocomplete = "ac_district"]
    district: String,
    #[description = "Team"]
    #[autocomplete = "ac_team_approved"]
    team: String,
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
    require_tournament_admin(ctx, t.id, &t.name).await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    let d_num = resolve_district(&district)
        .ok_or_else(|| BotError::Validation(format!("Unknown district `{district}`.")))?;
    let mid = matches::parse_match_id(&match_id)?;
    let m = matches::get_match(&ctx.data().pool, mid, Some(t.id)).await?;
    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;

    let removed = attacks::undo_last_hit(&ctx.data().pool, &m, &s, tm.id, d_num).await?;
    refresh_scoreboard_message(ctx.http(), &ctx.data().pool, &t, &s, &m, None).await;

    send_embed(
        ctx,
        ok_embed(
            "Hit Removed",
            format!(
                "Removed Hit #{} (<@{}>: {}★ {}%) from **{}** at **{}**.",
                removed.attack_num,
                removed.attacker_id,
                removed.stars_after,
                removed.percent_after,
                tm.name,
                district_name(d_num)
            ),
        ),
        true,
    )
    .await
}

/// Reassign the attacker of a logged hit (Tournament Admin)
#[poise::command(slash_command)]
pub async fn set_attacker(
    ctx: Context<'_>,
    #[description = "Match ID"]
    #[autocomplete = "ac_match_active_or_done"]
    match_id: String,
    #[description = "District"]
    #[autocomplete = "ac_district"]
    district: String,
    #[description = "Team"]
    #[autocomplete = "ac_team_approved"]
    team: String,
    #[description = "Hit number (1, 2, or 3)"] hit_number: i32,
    #[description = "New attacker"] new_attacker: User,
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
    require_tournament_admin(ctx, t.id, &t.name).await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    let d_num = resolve_district(&district)
        .ok_or_else(|| BotError::Validation(format!("Unknown district `{district}`.")))?;
    let mid = matches::parse_match_id(&match_id)?;
    let m = matches::get_match(&ctx.data().pool, mid, Some(t.id)).await?;
    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;

    let mut tx = ctx.data().pool.begin().await?;
    let row = sqlx::query_as::<_, AttackRow>(
        "SELECT * FROM attacks WHERE match_id = $1 AND team_id = $2 AND district = $3 AND attack_num = $4",
    )
    .bind(mid)
    .bind(tm.id)
    .bind(d_num)
    .bind(hit_number)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| BotError::Validation(format!("Hit #{hit_number} not found for **{}** on **{}**.", tm.name, district_name(d_num))))?;

    let new_uid = new_attacker.id.get() as i64;
    if row.counts_toward_limit
        && !row.is_voided
        && let Some(lim) = s.max_hits_per_player
    {
        let cnt: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM attacks
                 WHERE match_id = $1 AND team_id = $2 AND attacker_id = $3
                   AND counts_toward_limit = TRUE AND is_voided = FALSE AND id <> $4",
        )
        .bind(mid)
        .bind(tm.id)
        .bind(new_uid)
        .bind(row.id)
        .fetch_one(&mut *tx)
        .await?;
        if cnt >= lim as i64 {
            return Err(BotError::Validation(format!(
                "<@{new_uid}> already has **{cnt}/{lim}** counted hits in Match #{mid}."
            )));
        }
    }

    sqlx::query("UPDATE attacks SET attacker_id = $1 WHERE id = $2")
        .bind(new_uid)
        .bind(row.id)
        .execute(&mut *tx)
        .await?;

    attacks::recompute_district_and_player_stats(&mut tx, &m, &s, tm.id, d_num).await?;
    tx.commit().await?;

    send_embed(
        ctx,
        ok_embed(
            "Attacker Updated",
            format!(
                "Hit #{hit_number} at **{}** for **{}** assigned to <@{new_uid}>.",
                district_name(d_num),
                tm.name
            ),
        ),
        true,
    )
    .await
}

/// Issue an official warning (force-quit / clan chat) in a match (Tournament Admin)
#[poise::command(slash_command)]
pub async fn warn(
    ctx: Context<'_>,
    #[description = "Match ID"]
    #[autocomplete = "ac_match_all"]
    match_id: String,
    #[description = "Team"]
    #[autocomplete = "ac_team_approved"]
    team: String,
    #[description = "Warning reason"] reason: WarningReasonArg,
    #[description = "Player involved (optional)"] player: Option<User>,
    #[description = "Details / notes"] notes: Option<String>,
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
    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;

    let issuer = ctx.author().id.get() as i64;
    let pid = player.as_ref().map(|u| u.id.get() as i64);

    sqlx::query(
        "INSERT INTO match_warnings (match_id, team_id, player_id, reason, notes, issued_by)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(mid)
    .bind(tm.id)
    .bind(pid)
    .bind(reason.as_str())
    .bind(&notes)
    .bind(issuer)
    .execute(&ctx.data().pool)
    .await?;

    let warn_cnt: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM match_warnings WHERE match_id = $1 AND team_id = $2",
    )
    .bind(mid)
    .bind(tm.id)
    .fetch_one(&ctx.data().pool)
    .await?;

    let p_str = pid.map(|id| format!(" (<@{id}>)")).unwrap_or_default();
    let note_str = notes
        .map(|n| format!("\n**Notes:** {n}"))
        .unwrap_or_default();
    let embed = warn_embed(
        format!("Official Warning #{} — {}", warn_cnt, tm.name),
        format!(
            "**Match:** #{mid}\n**Reason:** `{}`{p_str}{note_str}\n\n*Repeated violations will incur score penalties.*",
            reason.as_str()
        ),
    );

    if let Some(mc) = m.match_channel_id {
        let _ = ChannelId::new(mc as u64)
            .send_message(ctx.http(), CreateMessage::new().embed(embed.clone()))
            .await;
    }
    send_admin_log(ctx.http(), &s, embed.clone()).await;
    send_embed(ctx, embed, true).await
}

#[allow(clippy::too_many_arguments)]
/// Apply a score penalty (e.g. 0.025 prep/disconnect/force-quit/chat) (Tournament Admin)
#[poise::command(slash_command)]
pub async fn penalty(
    ctx: Context<'_>,
    #[description = "Match ID"]
    #[autocomplete = "ac_match_all"]
    match_id: String,
    #[description = "Team penalized"]
    #[autocomplete = "ac_team_approved"]
    team: String,
    #[description = "Penalty reason"] reason: PenaltyReasonArg,
    #[description = "Penalty in thousandths (defaults to tournament setting, e.g. 25 = 0.025)"]
    penalty_thousandths: Option<i32>,
    #[description = "Related district (optional)"]
    #[autocomplete = "ac_district"]
    district: Option<String>,
    #[description = "Player involved (optional)"] player: Option<User>,
    #[description = "Reporting opponent user (optional)"] reported_by: Option<User>,
    #[description = "Notes"] notes: Option<String>,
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
    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;
    if tm.id != m.team1_id && tm.id != m.team2_id {
        return Err(BotError::Validation(format!(
            "**{}** is not in Match #{mid}.",
            tm.name
        )));
    }

    let d_num = district.as_deref().and_then(resolve_district);
    let amount = penalty_thousandths.unwrap_or(match reason {
        PenaltyReasonArg::Disconnect => s.disconnect_penalty_thousandths,
        _ => s.prep_penalty_thousandths,
    });
    if amount <= 0 {
        return Err(BotError::Validation(
            "Penalty must be positive (e.g. `25` for `0.025`).".into(),
        ));
    }

    let issuer = ctx.author().id.get() as i64;
    sqlx::query(
        "INSERT INTO match_penalties
             (match_id, team_id, tournament_id, district, player_id, reason,
              penalty_thousandths, notes, reported_by, issued_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(mid)
    .bind(tm.id)
    .bind(t.id)
    .bind(d_num)
    .bind(player.as_ref().map(|u| u.id.get() as i64))
    .bind(reason.as_str())
    .bind(amount)
    .bind(&notes)
    .bind(reported_by.as_ref().map(|u| u.id.get() as i64))
    .bind(issuer)
    .execute(&ctx.data().pool)
    .await?;

    refresh_scoreboard_message(ctx.http(), &ctx.data().pool, &t, &s, &m, None).await;

    let embed = CreateEmbed::new()
        .title(format!("⚖️ Penalty Applied — {}", tm.name))
        .description(format!(
            "**Match:** #{mid}\n**Reason:** {}\n**Deduction:** `-{}`{}",
            reason.label(),
            format_thousandths(amount),
            notes
                .map(|n| format!("\n**Notes:** {n}"))
                .unwrap_or_default()
        ))
        .color(Colour::RED);

    if let Some(mc) = m.match_channel_id {
        let _ = ChannelId::new(mc as u64)
            .send_message(ctx.http(), CreateMessage::new().embed(embed.clone()))
            .await;
    }
    send_admin_log(ctx.http(), &s, embed.clone()).await;
    send_embed(ctx, embed, true).await
}

/// Show per-player attack hit counts & remaining limits for a match
#[poise::command(slash_command)]
pub async fn hits(
    ctx: Context<'_>,
    #[description = "Match ID"]
    #[autocomplete = "ac_match_all"]
    match_id: String,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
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
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let rows = attacks::get_all_player_hit_counts_in_match(&ctx.data().pool, mid).await?;

    let limit_str = s
        .max_hits_per_player
        .map(|v| format!("/{v}"))
        .unwrap_or_default();
    let mut t1_lines = Vec::new();
    let mut t2_lines = Vec::new();
    for (tid, pid, counted, exempt) in rows {
        let link = ctx
            .data()
            .caches
            .fetch_player_link(ctx.serenity_context(), pid, Some(guild_id))
            .await;
        let ex_str = if exempt > 0 {
            format!(" (+{exempt} Peak 3rd exempt)")
        } else {
            String::new()
        };
        let line = format!("• {link}: **{counted}{limit_str}** hits{ex_str}");
        if tid == m.team1_id {
            t1_lines.push(line);
        } else {
            t2_lines.push(line);
        }
    }

    let embed = info_embed(
        format!("🎯 Player Hit Tracker — Match #{mid}"),
        format!("{} vs {}", m.team1_name, m.team2_name),
    )
    .field(
        &m.team1_name,
        if t1_lines.is_empty() {
            "No hits logged yet".into()
        } else {
            t1_lines.join("\n")
        },
        true,
    )
    .field(
        &m.team2_name,
        if t2_lines.is_empty() {
            "No hits logged yet".into()
        } else {
            t2_lines.join("\n")
        },
        true,
    );

    send_embed(ctx, embed, eph).await
}
