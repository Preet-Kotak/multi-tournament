use std::collections::HashMap;

use chrono::{Duration, Utc};
use poise::Modal;
use serenity::all::{
    ButtonStyle, ChannelId, Colour, CreateActionRow, CreateButton, CreateEmbed, CreateMessage,
};

use crate::db::queries::{qualifiers, teams, timezones, tournaments};
use crate::discord::messages::{err_embed, info_embed, ok_embed, rank_badge, warn_embed};
use crate::discord::{
    BotData, Context, ac_district, ac_team_approved, ac_tournament, ac_tournament_global,
    require_guild, require_tournament_admin, send_embed,
};
use crate::domain::districts::{district_abbr, district_name, resolve_district};
use crate::domain::qualifiers::{QualifierTrack, parse_qualifier_input};
use crate::domain::schedule::parse_flexible_time;
use crate::domain::scoring::format_thousandths;
use crate::domain::text::to_sans_serif_bold;
use crate::error::{BotError, BotResult};
use crate::services::infrastructure::send_admin_log;

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum TrackArg {
    #[name = "Attacking Qualifier"]
    Attacking,
    #[name = "Defending Qualifier"]
    Defending,
}

impl TrackArg {
    fn to_track(self) -> QualifierTrack {
        match self {
            Self::Attacking => QualifierTrack::Attacking,
            Self::Defending => QualifierTrack::Defending,
        }
    }
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum LeaderboardTrackArg {
    #[name = "All / Qualification Summary"]
    All,
    #[name = "Attacking Qualifier"]
    Attacking,
    #[name = "Defending Qualifier"]
    Defending,
}

#[derive(Debug, poise::Modal)]
#[name = "Submit Qualifier Scores"]
struct QualifierSubmitModal {
    #[name = "District: stars.percent (one per line)"]
    #[placeholder = "Capital Peak: 3.95\nWizard Valley: 2.88"]
    #[paragraph]
    scores_input: String,
}

#[poise::command(
    slash_command,
    guild_only,
    subcommands(
        "ready",
        "queue",
        "set_bases",
        "session_start",
        "submit",
        "leaderboard",
        "team_info",
        "district_lb",
        "resolve_tie",
        "finalize"
    ),
    subcommand_required
)]
pub async fn qualifier(_ctx: Context<'_>) -> BotResult<()> {
    Ok(())
}

/// Register your team's clan invite / slot availability for Qualifiers (Team Leader)
#[allow(clippy::too_many_arguments)]
#[poise::command(slash_command)]
pub async fn ready(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team_approved"]
    team: String,
    #[description = "Qualifier track"] track: TrackArg,
    #[description = "Clan tag for invite (required for Defending Qualifiers)"] clan_tag: Option<
        String,
    >,
    #[description = "Clan name (optional)"] clan_name: Option<String>,
    #[description = "Preferred time (e.g. 'Sat 19:30', '2027-01-02 18:00', <t:...:F>)"]
    preferred_time: Option<String>,
    #[description = "Availability / organizer invite note"] notes: Option<String>,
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
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;

    let caller = ctx.author().id.get() as i64;
    let is_admin = tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id).await?;
    let role = teams::get_member_role_in_team(&ctx.data().pool, tm.id, caller).await?;
    let is_lead = matches!(role.as_deref(), Some("leader") | Some("sudo"));
    if !is_admin && !is_lead {
        return Err(BotError::PermissionDenied(
            "Only your team's Leader/Co-Leader (or an admin) can submit qualifier readiness."
                .into(),
        ));
    }

    let qtrack = track.to_track();
    let tag = clan_tag.or_else(|| tm.clan_tag.clone());
    if qtrack == QualifierTrack::Defending && tag.as_deref().map(str::trim).unwrap_or("").is_empty()
    {
        return Err(BotError::Validation("Defending Qualifiers require your clan tag so organizers can visit and attack your BC, BW, DC bases.".into()));
    }

    let mut parsed_pref_time = None;
    let mut window_warn = String::new();
    if let Some(ref pt) = preferred_time
        && !pt.trim().is_empty()
    {
        let tz = timezones::get_timezone(&ctx.data().pool, caller).await?;
        let (off, iana) = tz
            .as_ref()
            .map(|r| (r.timezone_offset_minutes, r.iana_tz.as_deref()))
            .unwrap_or((0, None));
        let dt = parse_flexible_time(pt, off, iana, Utc::now()).map_err(BotError::Validation)?;
        parsed_pref_time = Some(dt);

        let (win_start, win_end) = match qtrack {
            QualifierTrack::Attacking => (s.attacking_qualifier_start, s.attacking_qualifier_end),
            QualifierTrack::Defending => (s.defending_qualifier_start, s.defending_qualifier_end),
        };
        if let Some(ws) = win_start
            && dt < ws
        {
            window_warn.push_str(&format!(
                "\n⚠️ Preferred time is before the qualifier window starts (<t:{}:F>).",
                ws.timestamp()
            ));
        }
        if let Some(we) = win_end
            && dt > we
        {
            window_warn.push_str(&format!(
                "\n⚠️ Preferred time is after the qualifier window ends (<t:{}:F>).",
                we.timestamp()
            ));
        }
    }

    sqlx::query(
        "INSERT INTO qualifier_sessions (tournament_id, team_id, qualifier_type, clan_tag, clan_name, scheduled_time, status)
         VALUES ($1, $2, $3, $4, $5, $6, 'ready')
         ON CONFLICT (tournament_id, team_id, qualifier_type)
         DO UPDATE SET clan_tag = COALESCE($4, qualifier_sessions.clan_tag),
                       clan_name = COALESCE($5, qualifier_sessions.clan_name),
                       scheduled_time = COALESCE($6, qualifier_sessions.scheduled_time),
                       status = 'ready'",
    )
    .bind(t.id)
    .bind(tm.id)
    .bind(qtrack.as_str())
    .bind(&tag)
    .bind(&clan_name)
    .bind(parsed_pref_time)
    .execute(&ctx.data().pool)
    .await?;

    let dists: Vec<String> = match qtrack {
        QualifierTrack::Attacking => s
            .attacking_qualifier_districts
            .iter()
            .map(|&d| district_abbr(d).into())
            .collect(),
        QualifierTrack::Defending => s
            .defending_qualifier_districts
            .iter()
            .map(|&d| district_abbr(d).into())
            .collect(),
    };

    let time_line = parsed_pref_time
        .map(|dt| {
            format!(
                "**Preferred Slot:** <t:{}:F> (<t:{}:R>)\n",
                dt.timestamp(),
                dt.timestamp()
            )
        })
        .unwrap_or_default();

    let admin_embed = info_embed(
        format!("🎯 Qualifier Ready — {} ({})", tm.name, qtrack.label()),
        format!(
            "**Submitted By:** <@{caller}>\n**Districts:** {}\n**Clan:** {} {}\n{time_line}{}{window_warn}",
            dists.join(", "),
            clan_name.as_deref().unwrap_or("—"),
            tag.as_deref().unwrap_or(""),
            notes
                .as_deref()
                .map(|n| format!("**Notes:** {n}"))
                .unwrap_or_default()
        ),
    );
    send_admin_log(ctx.http(), &s, admin_embed).await;

    send_embed(
        ctx,
        ok_embed(
            format!("{} Readiness Recorded", qtrack.label()),
            format!(
                "Organizers have been notified in `#admin-log` for **{}** ({}).{window_warn}",
                tm.name,
                dists.join(", ")
            ),
        ),
        true,
    )
    .await
}

/// View the active qualifier session queue and claim runs (Tournament Admin)
#[poise::command(slash_command)]
pub async fn queue(
    ctx: Context<'_>,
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

    let rows = qualifiers::list_qualifier_queue(&ctx.data().pool, t.id).await?;
    if rows.is_empty() {
        return send_embed(
            ctx,
            info_embed(
                format!("Qualifier Queue — {}", t.name),
                "No teams currently waiting in the qualifier queue.",
            ),
            true,
        )
        .await;
    }

    let lines: Vec<String> = rows
        .iter()
        .map(|r| {
            let slot = r
                .scheduled_time
                .map(|dt| format!(" • <t:{}:R>", dt.timestamp()))
                .unwrap_or_default();
            let admin = r
                .admin_id
                .map(|id| format!(" → 🛡️ <@{id}>"))
                .unwrap_or_else(|| " → *Unclaimed*".into());
            let tag = r.clan_tag.as_deref().unwrap_or("—");
            format!(
                "**#{}** `{}` **{}** (`{}`) • `{tag}`{slot}{admin}",
                r.id, r.qualifier_type, r.team_name, r.status
            )
        })
        .collect();

    let buttons: Vec<CreateButton> = rows
        .iter()
        .filter(|r| r.admin_id.is_none())
        .take(5)
        .map(|r| {
            CreateButton::new(format!("mt:qclaim:{}", r.id))
                .label(format!("Claim #{} ({})", r.id, r.team_name))
                .style(ButtonStyle::Primary)
        })
        .collect();

    let embed = info_embed(format!("📋 Qualifier Queue — {}", t.name), lines.join("\n"));
    if buttons.is_empty() {
        send_embed(ctx, embed, true).await
    } else {
        ctx.send(
            poise::CreateReply::default()
                .embed(embed)
                .components(vec![CreateActionRow::Buttons(buttons)])
                .ephemeral(true),
        )
        .await?;
        Ok(())
    }
}

/// Set private organizer notes for Attacking Qualifier Phase 1 & 2 (Admin)
#[poise::command(slash_command)]
pub async fn set_bases(
    ctx: Context<'_>,
    #[description = "Private Phase 1 clan tag / instructions (shown only to admin on session start)"]
    phase1_notes: Option<String>,
    #[description = "Private Phase 2 clan tag / instructions (shown only to admin on Phase 2)"]
    phase2_notes: Option<String>,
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

    if phase1_notes.is_none() && phase2_notes.is_none() {
        return Err(BotError::Validation(
            "Provide `phase1_notes` and/or `phase2_notes`.".into(),
        ));
    }

    if let Some(ref p1) = phase1_notes {
        let val =
            (!matches!(p1.trim().to_lowercase().as_str(), "clear" | "none")).then(|| p1.clone());
        sqlx::query("UPDATE tournament_settings SET qualifier_base_notes_phase1 = $1, updated_at = NOW() WHERE tournament_id = $2")
            .bind(val)
            .bind(t.id)
            .execute(&ctx.data().pool)
            .await?;
    }
    if let Some(ref p2) = phase2_notes {
        let val =
            (!matches!(p2.trim().to_lowercase().as_str(), "clear" | "none")).then(|| p2.clone());
        sqlx::query("UPDATE tournament_settings SET qualifier_base_notes_phase2 = $1, updated_at = NOW() WHERE tournament_id = $2")
            .bind(val)
            .bind(t.id)
            .execute(&ctx.data().pool)
            .await?;
    }

    send_embed(
        ctx,
        ok_embed(
            format!("Private Qualifier Base Notes Saved — {}", t.name),
            "Notes will be displayed **only ephemerally** to organizers when starting Phase 1 & Phase 2.",
        ),
        true,
    )
    .await
}

/// Start a team's Attacking Qualifier timed run (Phase 1 -> Phase 2) (Tournament Admin)
#[poise::command(slash_command)]
pub async fn session_start(
    ctx: Context<'_>,
    #[description = "Team starting attacking qualifier"]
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
    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;

    let p1_mins = s.attacking_phase1_minutes.max(1) as i64;
    let p2_mins = s.attacking_phase2_minutes.max(1) as i64;
    let now = Utc::now();
    let expires = now + Duration::minutes(p1_mins);

    let target_ch = tm
        .channel_id
        .map(|c| ChannelId::new(c as u64))
        .unwrap_or(ctx.channel_id());

    let session_id: i32 = sqlx::query_scalar(
        "INSERT INTO qualifier_sessions
             (tournament_id, team_id, qualifier_type, status, phase1_started_at, channel_id, admin_id)
         VALUES ($1, $2, 'attacking', 'phase1', $3, $4, $5)
         ON CONFLICT (tournament_id, team_id, qualifier_type)
         DO UPDATE SET status = 'phase1', phase1_started_at = $3, channel_id = $4, admin_id = $5
         RETURNING id",
    )
    .bind(t.id)
    .bind(tm.id)
    .bind(now)
    .bind(target_ch.get() as i64)
    .bind(ctx.author().id.get() as i64)
    .fetch_one(&ctx.data().pool)
    .await?;

    let ping = tm.role_id.map(|r| format!("<@&{r}>")).unwrap_or_default();
    sqlx::query(
        "INSERT INTO match_timers
             (tournament_id, qualifier_session_id, timer_kind, channel_id, ping_target,
              duration_seconds, started_at, expires_at)
         VALUES ($1, $2, 'qual_phase1', $3, $4, $5, $6, $7)",
    )
    .bind(t.id)
    .bind(session_id)
    .bind(target_ch.get() as i64)
    .bind(&ping)
    .bind((p1_mins * 60) as i32)
    .bind(now)
    .bind(expires)
    .execute(&ctx.data().pool)
    .await?;

    let p1_names = s
        .attacking_phase1_districts
        .iter()
        .map(|&d| district_name(d))
        .collect::<Vec<_>>()
        .join(", ");
    let p2_names = s
        .attacking_phase2_districts
        .iter()
        .map(|&d| district_name(d))
        .collect::<Vec<_>>()
        .join(", ");

    let embed = CreateEmbed::new()
        .title(format!(
            "⏱️ Attacking Qualifier Started — {} ({p1_mins}m Phase 1)",
            tm.name
        ))
        .description(format!(
            "**Phase 1 ({p1_mins}m — Scout & Attack):** {p1_names} (CH9)\n\
             **Ends:** <t:{}:R> (<t:{}:T>)\n\n\
             **Up Next (Phase 2 — {p2_mins}m):** {p2_names}\n\n\
             🔒 **STRICT RULE: DO NOT LEAK THESE BASES TO OTHER TEAMS.**",
            expires.timestamp(),
            expires.timestamp()
        ))
        .color(Colour::RED);

    let btns = vec![CreateActionRow::Buttons(vec![
        CreateButton::new(format!("mt:qphase2:{session_id}"))
            .label(format!("▶ Start Phase 2 ({p2_mins}m)"))
            .style(ButtonStyle::Success),
    ])];

    target_ch
        .send_message(
            ctx.http(),
            CreateMessage::new()
                .content(ping)
                .embed(embed)
                .components(btns),
        )
        .await?;

    let p1_secret = s
        .qualifier_base_notes_phase1
        .as_deref()
        .filter(|x| !x.trim().is_empty())
        .map(|n| format!("\n\n🗝️ **Private Admin Base Notes (Phase 1):**\n{n}"))
        .unwrap_or_default();

    send_embed(
        ctx,
        ok_embed(
            "Qualifier Session Live",
            format!(
                "Started Phase 1 ({p1_mins}m) for **{}** in <#{}>.{p1_secret}",
                tm.name,
                target_ch.get()
            ),
        ),
        true,
    )
    .await
}

/// Submit Attacking or Defending qualifier scores via modal (Tournament Admin)
#[poise::command(slash_command)]
pub async fn submit(
    ctx: poise::ApplicationContext<'_, BotData, BotError>,
    #[description = "Team name"]
    #[autocomplete = "ac_team_approved"]
    team: String,
    #[description = "Qualifier track (Attacking or Defending; defaults to Attacking)"]
    track: Option<TrackArg>,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
) -> BotResult<()> {
    let guild_id = ctx
        .guild_id()
        .ok_or_else(|| BotError::Validation("This command must be used in a server.".into()))?;
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        Some(guild_id.get() as i64),
        false,
    )
    .await?;

    let caller = ctx.author().id.get() as i64;
    if !tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id).await? {
        return Err(BotError::PermissionDenied(
            "Only tournament admins can submit qualifier scores.".into(),
        ));
    }
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    if !s.has_qualifiers {
        return Err(BotError::Validation(format!(
            "{} has qualifiers disabled.",
            t.name
        )));
    }
    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;

    let qtrack = if t.is_defensive() {
        track.unwrap_or(TrackArg::Attacking).to_track()
    } else {
        QualifierTrack::Attacking
    };

    let allowed_districts = match qtrack {
        QualifierTrack::Attacking if t.is_defensive() => s.attacking_qualifier_districts.clone(),
        QualifierTrack::Attacking => s.qualifier_districts.clone(),
        QualifierTrack::Defending => s.defending_qualifier_districts.clone(),
    };

    let existing_rows =
        qualifiers::get_team_qualifier_scores(&ctx.data().pool, t.id, tm.id, qtrack).await?;
    let existing_map: HashMap<i32, (i32, i32)> = existing_rows
        .into_iter()
        .map(|r| (r.district, (r.stars, r.percent)))
        .collect();

    let prefill = allowed_districts
        .iter()
        .map(|&d| {
            if let Some(&(stars, pct)) = existing_map.get(&d) {
                format!("{}: {} {}", district_name(d), stars, pct)
            } else {
                format!("{}: ", district_name(d))
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    let modal = QualifierSubmitModal::execute_with_defaults(
        ctx,
        QualifierSubmitModal {
            scores_input: prefill,
        },
    )
    .await?;

    let Some(data_modal) = modal else {
        return Ok(());
    };

    let (parsed, mut errors) = parse_qualifier_input(&data_modal.scores_input);
    for &d in parsed.keys() {
        if !allowed_districts.contains(&d) {
            errors.push(format!(
                "{} is not part of the {} districts for this tournament.",
                district_name(d),
                qtrack.label()
            ));
        }
    }

    if !errors.is_empty() || parsed.is_empty() {
        let msg = if errors.is_empty() {
            "No scores found. Use format `District Name: 3.95` or `District Name: 3 95`.".into()
        } else {
            errors
                .into_iter()
                .take(8)
                .map(|e| format!("• {e}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        ctx.send(
            poise::CreateReply::default()
                .embed(err_embed("Invalid Qualifier Scores", msg))
                .ephemeral(true),
        )
        .await?;
        return Ok(());
    }

    qualifiers::upsert_qualifier_scores(&ctx.data().pool, t.id, tm.id, qtrack, &parsed, caller)
        .await?;

    let mut sorted: Vec<_> = parsed.iter().collect();
    sorted.sort_by_key(|(d, _)| *d);
    let lines: Vec<String> = sorted
        .iter()
        .map(|&(&d, &(st, pct))| format!("**{}:** {st}★ {pct}%", district_name(d)))
        .collect();

    send_admin_log(
        ctx.http(),
        &s,
        info_embed(
            format!("🎯 {} Logged — {}", qtrack.label(), tm.name),
            format!(
                "**Tournament:** {}\n**Logged By:** <@{caller}>\n\n{}",
                t.name,
                lines.join("\n")
            ),
        ),
    )
    .await;

    ctx.send(
        poise::CreateReply::default()
            .embed(ok_embed(
                format!(
                    "{} Saved — {}",
                    qtrack.label(),
                    to_sans_serif_bold(&tm.name)
                ),
                lines.join("\n"),
            ))
            .ephemeral(true),
    )
    .await?;
    Ok(())
}

/// View Attacking, Defending, and Qualified Standings Leaderboards
#[poise::command(slash_command)]
pub async fn leaderboard(
    ctx: Context<'_>,
    #[description = "Which leaderboard to display"] track: Option<LeaderboardTrackArg>,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament_global"]
    tournament: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let guild_id = ctx.guild_id().map(|g| g.get() as i64);
    let t =
        tournaments::resolve_tournament(&ctx.data().pool, tournament.as_deref(), guild_id, true)
            .await?;

    let caller = ctx.author().id.get() as i64;
    if !tournaments::can_view_qualifier_scores(&ctx.data().pool, caller, &t).await? {
        return send_embed(
            ctx,
            info_embed(
                "🔒 Qualifier Scores Hidden",
                format!(
                    "Qualifier standings for **{}** are hidden while qualifiers are running. They become public when the tournament transitions to **active**.",
                    t.name
                ),
            ),
            eph,
        )
        .await;
    }

    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let res =
        qualifiers::compute_tournament_qualification(&ctx.data().pool, t.id, &s, t.is_defensive())
            .await?;

    let view = track.unwrap_or(LeaderboardTrackArg::All);
    let mut embed = info_embed(
        format!("🎯 Qualifier Standings — {}", t.name),
        format!("Mode: **{}**", t.kind().display_label()),
    );

    if matches!(
        view,
        LeaderboardTrackArg::All | LeaderboardTrackArg::Attacking
    ) {
        let atk_lines = if res.attacking_board.is_empty() {
            "No attacking qualifier scores submitted yet.".into()
        } else {
            res.attacking_board
                .iter()
                .map(|r| {
                    let badge = if r.qualified {
                        "✅"
                    } else if r.disregarded {
                        "🚫"
                    } else if r.pending_tie_discretion {
                        "⚖️"
                    } else {
                        "▫️"
                    };
                    let tag = if r.disregarded {
                        " *(disregarded — ranked higher in Def)*"
                    } else {
                        ""
                    };
                    format!(
                        "{badge} {} **{}** — `{}` ({}★ {}% • {}/{} dist){tag}",
                        rank_badge(r.rank),
                        r.aggregate.team_name,
                        format_thousandths(r.aggregate.total_thousandths()),
                        r.aggregate.total_stars,
                        r.aggregate.total_percent,
                        r.aggregate.districts_submitted,
                        r.aggregate.expected_districts,
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let slot_cnt = if t.is_defensive() {
            s.attacking_qualifier_slots
        } else {
            s.qualified_team_count
        };
        embed = embed.field(
            format!("⚔️ Attacking Qualifier (Highest Score • Top {slot_cnt})"),
            atk_lines,
            false,
        );
    }

    if t.is_defensive()
        && matches!(
            view,
            LeaderboardTrackArg::All | LeaderboardTrackArg::Defending
        )
    {
        let def_lines = if res.defending_board.is_empty() {
            "No defending qualifier scores submitted yet.".into()
        } else {
            res.defending_board
                .iter()
                .map(|r| {
                    let badge = if r.qualified {
                        "✅"
                    } else if r.disregarded {
                        "🚫"
                    } else if r.pending_tie_discretion {
                        "⚖️"
                    } else {
                        "▫️"
                    };
                    let tag = if r.disregarded {
                        " *(disregarded — ranked higher in Atk)*"
                    } else {
                        ""
                    };
                    format!(
                        "{badge} {} **{}** — `{}` conceded ({}★ {}% • {}/{} dist){tag}",
                        rank_badge(r.rank),
                        r.aggregate.team_name,
                        format_thousandths(r.aggregate.total_thousandths()),
                        r.aggregate.total_stars,
                        r.aggregate.total_percent,
                        r.aggregate.districts_submitted,
                        r.aggregate.expected_districts,
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        embed = embed.field(
            format!(
                "🛡️ Defending Qualifier (Lowest Score • Top {})",
                s.defending_qualifier_slots
            ),
            def_lines,
            false,
        );
    }

    if matches!(view, LeaderboardTrackArg::All) && !res.qualified.is_empty() {
        let q_lines: Vec<String> = res
            .qualified
            .iter()
            .enumerate()
            .map(|(i, q)| {
                let via = match q.track {
                    QualifierTrack::Attacking => format!("Atk #{}", q.track_rank),
                    QualifierTrack::Defending => format!("Def #{}", q.track_rank),
                };
                format!(
                    "{}. **{}** (`{via}` • `{}`)",
                    i + 1,
                    q.team_name,
                    format_thousandths(q.score_thousandths)
                )
            })
            .collect();
        embed = embed.field(
            format!(
                "🏆 Projected Qualifiers ({}/{})",
                res.qualified.len(),
                s.qualified_team_count
            ),
            q_lines.join("\n"),
            false,
        );
    }

    let mut action_rows = Vec::new();
    if !res.pending_ties.is_empty() {
        let tie_txt: Vec<String> = res
            .pending_ties
            .iter()
            .map(|c| {
                format!(
                    "⚖️ **{}** tied at rank **#{}** in both tracks (Atk `{}` / Def `{}`) — admin discretion required!",
                    c.team_name,
                    c.shared_rank,
                    format_thousandths(c.atk_score_thousandths),
                    format_thousandths(c.def_score_thousandths),
                )
            })
            .collect();
        embed = embed.field("Admin Discretion Required", tie_txt.join("\n"), false);

        if tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id)
            .await
            .unwrap_or(false)
            && let Some(first_tie) = res.pending_ties.first()
        {
            action_rows.push(CreateActionRow::Buttons(vec![
                CreateButton::new(format!(
                    "mt:tie_keep:{}:{}:attacking",
                    t.id, first_tie.team_id
                ))
                .label(format!("Keep {} Attacking", first_tie.team_name))
                .style(ButtonStyle::Primary),
                CreateButton::new(format!(
                    "mt:tie_keep:{}:{}:defending",
                    t.id, first_tie.team_id
                ))
                .label(format!("Keep {} Defending", first_tie.team_name))
                .style(ButtonStyle::Secondary),
            ]));
        }
    }

    if !res.cutoff_tie_warnings.is_empty() {
        embed = embed.field("⚠️ Cutoff Ties", res.cutoff_tie_warnings.join("\n"), false);
    }

    let mut reply = poise::CreateReply::default().embed(embed).ephemeral(eph);
    if !action_rows.is_empty() {
        reply = reply.components(action_rows);
    }
    ctx.send(reply).await?;
    Ok(())
}

/// Show per-district qualifier scores for a team
#[poise::command(slash_command)]
pub async fn team_info(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team_approved"]
    team: String,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament_global"]
    tournament: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let guild_id = ctx.guild_id().map(|g| g.get() as i64);
    let t =
        tournaments::resolve_tournament(&ctx.data().pool, tournament.as_deref(), guild_id, true)
            .await?;
    let caller = ctx.author().id.get() as i64;
    if !tournaments::can_view_qualifier_scores(&ctx.data().pool, caller, &t).await? {
        return send_embed(
            ctx,
            info_embed(
                "🔒 Qualifier Scores Hidden",
                "Qualifier scores are hidden until qualifiers conclude.",
            ),
            eph,
        )
        .await;
    }

    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;
    let atk_rows = qualifiers::get_team_qualifier_scores(
        &ctx.data().pool,
        t.id,
        tm.id,
        QualifierTrack::Attacking,
    )
    .await?;
    let def_rows = qualifiers::get_team_qualifier_scores(
        &ctx.data().pool,
        t.id,
        tm.id,
        QualifierTrack::Defending,
    )
    .await?;

    let mut embed = info_embed(
        format!("🎯 Qualifier Breakdown — {}", to_sans_serif_bold(&tm.name)),
        &t.name,
    );

    let atk_dists = if t.is_defensive() {
        &s.attacking_qualifier_districts
    } else {
        &s.qualifier_districts
    };
    let atk_map: HashMap<i32, (i32, i32)> = atk_rows
        .iter()
        .map(|r| (r.district, (r.stars, r.percent)))
        .collect();
    let atk_lines: Vec<String> = atk_dists
        .iter()
        .map(|&d| match atk_map.get(&d) {
            Some(&(st, p)) => format!("**{}:** {st}★ {p}%", district_name(d)),
            None => format!("**{}:** —", district_name(d)),
        })
        .collect();
    embed = embed.field("⚔️ Attacking Track", atk_lines.join("\n"), true);

    if t.is_defensive() {
        let def_map: HashMap<i32, (i32, i32)> = def_rows
            .iter()
            .map(|r| (r.district, (r.stars, r.percent)))
            .collect();
        let def_lines: Vec<String> = s
            .defending_qualifier_districts
            .iter()
            .map(|&d| match def_map.get(&d) {
                Some(&(st, p)) => format!("**{}:** {st}★ {p}%", district_name(d)),
                None => format!("**{}:** —", district_name(d)),
            })
            .collect();
        embed = embed.field("🛡️ Defending Track", def_lines.join("\n"), true);
    }

    send_embed(ctx, embed, eph).await
}

/// Qualifier rankings for a single district
#[poise::command(slash_command)]
pub async fn district_lb(
    ctx: Context<'_>,
    #[description = "District"]
    #[autocomplete = "ac_district"]
    district: String,
    #[description = "Track"] track: Option<TrackArg>,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament_global"]
    tournament: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let guild_id = ctx.guild_id().map(|g| g.get() as i64);
    let t =
        tournaments::resolve_tournament(&ctx.data().pool, tournament.as_deref(), guild_id, true)
            .await?;
    let caller = ctx.author().id.get() as i64;
    if !tournaments::can_view_qualifier_scores(&ctx.data().pool, caller, &t).await? {
        return send_embed(
            ctx,
            info_embed(
                "🔒 Qualifier Scores Hidden",
                "Qualifier scores are hidden until qualifiers conclude.",
            ),
            eph,
        )
        .await;
    }

    let d_num = resolve_district(&district)
        .ok_or_else(|| BotError::Validation(format!("Unknown district `{district}`.")))?;
    let qtrack = track.unwrap_or(TrackArg::Attacking).to_track();

    let order_sql = if qtrack == QualifierTrack::Defending {
        "ORDER BY qs.stars ASC, qs.percent ASC"
    } else {
        "ORDER BY qs.stars DESC, qs.percent DESC"
    };
    let sql = format!(
        "SELECT te.name, qs.stars, qs.percent
         FROM qualifier_scores qs
         JOIN teams te ON te.id = qs.team_id
         WHERE qs.tournament_id = $1 AND qs.qualifier_type = $2 AND qs.district = $3
         {order_sql}"
    );
    let rows: Vec<(String, i32, i32)> = sqlx::query_as(&sql)
        .bind(t.id)
        .bind(qtrack.as_str())
        .bind(d_num)
        .fetch_all(&ctx.data().pool)
        .await?;

    if rows.is_empty() {
        return send_embed(
            ctx,
            info_embed(
                format!("{} — {}", district_name(d_num), qtrack.label()),
                "No scores submitted for this district yet.",
            ),
            eph,
        )
        .await;
    }

    let lines: Vec<String> = rows
        .into_iter()
        .enumerate()
        .map(|(i, (name, st, p))| format!("{} **{}** — {st}★ {p}%", rank_badge(i + 1), name))
        .collect();

    send_embed(
        ctx,
        info_embed(
            format!("🎯 {} ({})", district_name(d_num), qtrack.label()),
            lines.join("\n"),
        ),
        eph,
    )
    .await
}

/// Resolve a dual-track rank tie by choosing which track to keep (Tournament Admin)
#[poise::command(slash_command)]
pub async fn resolve_tie(
    ctx: Context<'_>,
    #[description = "Team tied on both leaderboards"]
    #[autocomplete = "ac_team_approved"]
    team: String,
    #[description = "Which qualifier score to KEEP (the other will be disregarded)"]
    keep_track: TrackArg,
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
    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;

    let keep = keep_track.to_track();
    sqlx::query(
        "INSERT INTO qualifier_tie_resolutions (tournament_id, team_id, keep_track, resolved_by)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (tournament_id, team_id)
         DO UPDATE SET keep_track = $3, resolved_by = $4, resolved_at = NOW()",
    )
    .bind(t.id)
    .bind(tm.id)
    .bind(keep.as_str())
    .bind(ctx.author().id.get() as i64)
    .execute(&ctx.data().pool)
    .await?;

    send_embed(
        ctx,
        ok_embed(
            "Tie Discretion Recorded",
            format!(
                "Kept **{}**'s **{}** score (other track disregarded).",
                tm.name,
                keep.label()
            ),
        ),
        true,
    )
    .await
}

/// Finalize qualifier results and save qualified teams & provisional seeds (Tournament Admin)
#[poise::command(slash_command)]
pub async fn finalize(
    ctx: Context<'_>,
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

    let res =
        qualifiers::compute_tournament_qualification(&ctx.data().pool, t.id, &s, t.is_defensive())
            .await?;
    if !res.pending_ties.is_empty() {
        let list = res
            .pending_ties
            .iter()
            .map(|c| format!("• **{}** (tied at #{})", c.team_name, c.shared_rank))
            .collect::<Vec<_>>()
            .join("\n");
        return send_embed(
            ctx,
            warn_embed(
                "Pending Tie Discretion",
                format!("Resolve these same-rank ties first via `/qualifier resolve-tie`:\n{list}"),
            ),
            true,
        )
        .await;
    }

    sqlx::query(
        "UPDATE teams SET qualifier_seed = NULL, qualified_via = NULL, disregarded_qualifier_track = NULL WHERE tournament_id = $1",
    )
    .bind(t.id)
    .execute(&ctx.data().pool)
    .await?;

    for (idx, q) in res.qualified.iter().enumerate() {
        sqlx::query(
            "UPDATE teams
             SET qualifier_seed = $1,
                 qualified_via = $2,
                 disregarded_qualifier_track = $3
             WHERE id = $4",
        )
        .bind((idx + 1) as i32)
        .bind(q.track.as_str())
        .bind(q.disregarded_track.map(|tr| tr.as_str()))
        .bind(q.team_id)
        .execute(&ctx.data().pool)
        .await?;
    }

    let lines: Vec<String> = res
        .qualified
        .iter()
        .enumerate()
        .map(|(i, q)| {
            format!(
                "`#{}` **{}** — {} ({})",
                i + 1,
                q.team_name,
                q.track.label(),
                format_thousandths(q.score_thousandths)
            )
        })
        .collect();

    send_embed(
        ctx,
        ok_embed(
            format!("Qualifiers Finalized — {}", t.name),
            format!(
                "Saved {} qualified teams. Admins can adjust order & generate quarterfinals via `/tournament seed-bracket`.\n\n{}",
                res.qualified.len(),
                lines.join("\n")
            ),
        ),
        true,
    )
    .await
}
