use chrono::{Duration, Utc};
use poise::CreateReply;
use serenity::all::{CreateAttachment, User};

use crate::db::queries::{matches, teams, timezones, tournaments};
use crate::discord::messages::{info_embed, ok_embed};
use crate::discord::{
    Context, ac_match_all, ac_timezone, ac_tournament, require_guild, send_embed,
};
use crate::domain::schedule::{format_offset_minutes, parse_timezone_input, resolve_offset_at};
use crate::error::BotError;
use crate::error::BotResult;
use crate::render::timezone_grid::{
    TimezonePlayerEntry, TimezoneTeamGroup, render_match_timezone_png_with_window,
};

#[poise::command(
    slash_command,
    guild_only,
    subcommands("set", "get", "match_grid"),
    subcommand_required
)]
pub async fn timezone(_ctx: Context<'_>) -> BotResult<()> {
    Ok(())
}

/// Set your timezone (IANA name like Asia/Kolkata, abbreviation like IST/EST, or ±HH:MM)
#[poise::command(slash_command)]
pub async fn set(
    ctx: Context<'_>,
    #[description = "Timezone (e.g. Asia/Kolkata, IST, EST, America/New_York, +05:30, UTC)"]
    #[autocomplete = "ac_timezone"]
    timezone: String,
    #[description = "Target user (Admin only for other players)"] user: Option<User>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    let guild_id = require_guild(ctx)?;
    let caller = ctx.author().id.get() as i64;
    let target = user.as_ref().unwrap_or_else(|| ctx.author());
    let target_id = target.id.get() as i64;

    if target_id != caller {
        let is_super = tournaments::is_super_admin(&ctx.data().pool, caller).await?;
        if !is_super {
            let any_admin: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT 1 FROM tournament_admins ta
                    JOIN tournaments t ON t.id = ta.tournament_id
                    WHERE ta.user_id = $1 AND t.server_id = $2
                 )",
            )
            .bind(caller)
            .bind(guild_id.get() as i64)
            .fetch_one(&ctx.data().pool)
            .await?;
            if !any_admin {
                return Err(BotError::PermissionDenied(
                    "Only tournament admins can set timezones for other users.".into(),
                ));
            }
        }
    }

    let now = Utc::now();
    let parsed = parse_timezone_input(&timezone, now).map_err(BotError::Validation)?;
    timezones::upsert_timezone(
        &ctx.data().pool,
        target_id,
        parsed.offset_minutes,
        &parsed.display,
        parsed.iana_tz.as_deref(),
    )
    .await?;

    let local_now = now + Duration::minutes(parsed.offset_minutes as i64);
    let dst_note = parsed
        .iana_tz
        .as_deref()
        .map(|z| format!("\n**IANA Zone (DST-aware):** `{z}`"))
        .unwrap_or_default();
    send_embed(
        ctx,
        ok_embed(
            "Timezone Saved",
            format!(
                "**Player:** <@{target_id}>\n**Timezone:** `{}`{}\n**Local Time:** `{}`",
                parsed.display,
                dst_note,
                local_now.format("%Y-%m-%d %H:%M")
            ),
        ),
        true,
    )
    .await
}

/// Check a player's stored timezone
#[poise::command(slash_command)]
pub async fn get(
    ctx: Context<'_>,
    #[description = "Player (defaults to you)"] user: Option<User>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    let target = user.as_ref().unwrap_or_else(|| ctx.author());
    let target_id = target.id.get() as i64;

    let Some(row) = timezones::get_timezone(&ctx.data().pool, target_id).await? else {
        return send_embed(
            ctx,
            info_embed(
                "No Timezone Set",
                format!("<@{target_id}> hasn't set a timezone yet. Run `/timezone set` first."),
            ),
            true,
        )
        .await;
    };

    let now = Utc::now();
    let cur_off = resolve_offset_at(row.iana_tz.as_deref(), row.timezone_offset_minutes, now);
    let local_now = now + Duration::minutes(cur_off as i64);
    send_embed(
        ctx,
        info_embed(
            "🕐 Player Timezone",
            format!(
                "**Player:** <@{target_id}>\n**Stored:** `{}` (Current offset: `{}`)\n**Local Time:** `{}`",
                row.timezone_display,
                format_offset_minutes(cur_off),
                local_now.format("%Y-%m-%d %H:%M")
            ),
        ),
        true,
    )
    .await
}

/// Render a PNG availability grid with mutual window suggestions for both rosters in a match
#[poise::command(slash_command)]
pub async fn match_grid(
    ctx: Context<'_>,
    #[description = "Match ID (auto-detected inside match/team channels)"]
    #[autocomplete = "ac_match_all"]
    match_id: Option<String>,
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
    let _ = tournament;
    let s = tournaments::get_settings(&ctx.data().pool, m.tournament_id).await?;

    let m1 = teams::list_team_members(&ctx.data().pool, m.team1_id).await?;
    let m2 = teams::list_team_members(&ctx.data().pool, m.team2_id).await?;
    let all_uids: Vec<i64> = m1.iter().chain(m2.iter()).map(|x| x.user_id).collect();
    let tz_map = timezones::get_timezones_batch(&ctx.data().pool, &all_uids).await?;
    let ref_time = m.scheduled_time.unwrap_or_else(Utc::now);

    let mut g1 = Vec::with_capacity(m1.len());
    for mem in m1 {
        let name = ctx
            .data()
            .caches
            .get_username(ctx.serenity_context(), mem.user_id, Some(guild_id))
            .await;
        let tz = tz_map.get(&mem.user_id);
        let eff_off = tz
            .map(|x| resolve_offset_at(x.iana_tz.as_deref(), x.timezone_offset_minutes, ref_time));
        g1.push(TimezonePlayerEntry {
            display_name: name,
            offset_minutes: eff_off,
            timezone_display: eff_off.map(format_offset_minutes),
        });
    }
    let mut g2 = Vec::with_capacity(m2.len());
    for mem in m2 {
        let name = ctx
            .data()
            .caches
            .get_username(ctx.serenity_context(), mem.user_id, Some(guild_id))
            .await;
        let tz = tz_map.get(&mem.user_id);
        let eff_off = tz
            .map(|x| resolve_offset_at(x.iana_tz.as_deref(), x.timezone_offset_minutes, ref_time));
        g2.push(TimezonePlayerEntry {
            display_name: name,
            offset_minutes: eff_off,
            timezone_display: eff_off.map(format_offset_minutes),
        });
    }

    let png = render_match_timezone_png_with_window(
        &format!("Match #{mid}: {} vs {}", m.team1_name, m.team2_name),
        &[
            TimezoneTeamGroup {
                team_name: m.team1_name,
                players: g1,
            },
            TimezoneTeamGroup {
                team_name: m.team2_name,
                players: g2,
            },
        ],
        s.optimal_window_start_hour,
        s.optimal_window_end_hour,
    )?;

    ctx.send(
        CreateReply::default()
            .attachment(CreateAttachment::bytes(png, "match_timezones.png"))
            .ephemeral(eph),
    )
    .await?;
    Ok(())
}
