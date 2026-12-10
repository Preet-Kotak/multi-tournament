use std::collections::HashMap;

use chrono::{Duration, Utc};
use serenity::all::{
    ButtonStyle, ChannelId, ChannelType, Colour, CreateActionRow, CreateButton, CreateChannel,
    CreateEmbed, CreateMessage, CreateSelectMenu, CreateSelectMenuKind, CreateSelectMenuOption,
    GuildId, Http,
};
use sqlx::PgPool;
use tracing::warn;

use crate::db::models::{MatchRow, Tournament, TournamentSettings};
use crate::db::queries::{attacks, matches, teams, timezones, tournaments};
use crate::discord::messages::{info_embed, ok_embed, stage_label};
use crate::discord::{
    Context, ac_district, ac_match_active, ac_match_all, ac_match_pending, ac_team_approved,
    ac_tournament, require_guild, require_tournament_admin, send_embed,
};
use crate::domain::districts::{
    compute_active_districts, district_abbr, district_name, parse_ordered_district_list,
    resolve_district,
};
use crate::domain::qualifiers::{
    BracketMatchSnapshot, compute_ready_bracket_advancements, find_bracket_rule,
};
use crate::domain::schedule::{compute_base_deadline, parse_flexible_time};
use crate::domain::scoring::{
    MatchOutcome, compute_team_match_score, decide_match_winner, format_thousandths,
};
use crate::domain::text::{to_bold_serif, to_sans_serif_bold};
use crate::error::{BotError, BotResult};
use crate::services::infrastructure::{explain_discord_perm_error, send_admin_log};
use crate::services::scoreboard::{post_initial_scoreboard, refresh_scoreboard_message};

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum MatchStageArg {
    #[name = "Standard Match"]
    Standard,
    #[name = "Winners Quarterfinals"]
    WinnersQf,
    #[name = "Winners Semifinals"]
    WinnersSf,
    #[name = "Winners Finals (No Bans)"]
    WinnersFinals,
    #[name = "Losers Round 1"]
    LosersR1,
    #[name = "Losers Round 2"]
    LosersR2,
    #[name = "Losers Semifinals"]
    LosersSf,
    #[name = "Losers Finals (No Bans)"]
    LosersFinals,
    #[name = "Grand Finals (No Bans)"]
    GrandFinals,
}

impl MatchStageArg {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::WinnersQf => "winners_qf",
            Self::WinnersSf => "winners_sf",
            Self::WinnersFinals => "winners_finals",
            Self::LosersR1 => "losers_r1",
            Self::LosersR2 => "losers_r2",
            Self::LosersSf => "losers_sf",
            Self::LosersFinals => "losers_finals",
            Self::GrandFinals => "grand_finals",
        }
    }
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum MatchStatusFilterArg {
    #[name = "All"]
    All,
    #[name = "Pending"]
    Pending,
    #[name = "Scheduled"]
    Scheduled,
    #[name = "Active"]
    Active,
    #[name = "Completed"]
    Completed,
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum PrepTimerKindArg {
    #[name = "Initial FC Prep"]
    FcPrep,
    #[name = "Next Hit Prep"]
    NextHitPrep,
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum ReportCategoryArg {
    #[name = "Prep Time Exceeded"]
    PrepTime,
    #[name = "Disconnect Retry Claim"]
    Disconnect,
    #[name = "Force Quit Suspected"]
    ForceQuit,
    #[name = "Clan Chat Violation"]
    ChatViolation,
    #[name = "Other Issue"]
    Other,
}

impl ReportCategoryArg {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PrepTime => "prep_time",
            Self::Disconnect => "disconnect",
            Self::ForceQuit => "force_quit",
            Self::ChatViolation => "chat_violation",
            Self::Other => "other",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::PrepTime => "Prep Time Exceeded",
            Self::Disconnect => "Disconnect Retry",
            Self::ForceQuit => "Force Quit",
            Self::ChatViolation => "Clan Chat Violation",
            Self::Other => "Other Issue",
        }
    }
}

#[poise::command(
    slash_command,
    rename = "match",
    guild_only,
    subcommands(
        "create",
        "ban",
        "propose",
        "schedule",
        "start",
        "next_district",
        "set_order",
        "report",
        "end",
        "set_first_attacker",
        "timer",
        "list",
        "delete"
    ),
    subcommand_required
)]
pub async fn match_cmd(_ctx: Context<'_>) -> BotResult<()> {
    Ok(())
}

/// Provision the match channel and post interactive ban menus in each team's private channel.
pub async fn provision_match_channels(
    http: &Http,
    pool: &PgPool,
    guild_id: GuildId,
    tournament: &Tournament,
    settings: &TournamentSettings,
    match_row: &MatchRow,
) -> BotResult<Option<ChannelId>> {
    let team1 = teams::get_team_by_id(pool, match_row.team1_id).await?;
    let team2 = teams::get_team_by_id(pool, match_row.team2_id).await?;

    let mut created_channel = None;
    if let Some(cat_id) = settings.matches_category_id {
        let raw_name = format!("{}-vs-{}", team1.name, team2.name).replace(' ', "-");
        let ch_name: String = to_bold_serif(&raw_name).chars().take(100).collect();

        if let Ok(ch) = guild_id
            .create_channel(
                http,
                CreateChannel::new(ch_name)
                    .kind(ChannelType::Text)
                    .category(ChannelId::new(cat_id as u64)),
            )
            .await
        {
            sqlx::query("UPDATE matches SET match_channel_id = $1 WHERE id = $2")
                .bind(ch.id.get() as i64)
                .bind(match_row.id)
                .execute(pool)
                .await?;
            created_channel = Some(ch.id);

            let prev1 =
                matches::get_previous_match_ban(pool, tournament.id, team1.id, match_row.id)
                    .await
                    .unwrap_or(None);
            let prev2 =
                matches::get_previous_match_ban(pool, tournament.id, team2.id, match_row.id)
                    .await
                    .unwrap_or(None);

            let blind_tag = if settings.blind_bans {
                " *(Blind until both teams lock)*"
            } else {
                ""
            };
            let ban_section = if match_row.bans_allowed {
                let dl = match_row
                    .ban_deadline
                    .map(|d| format!("<t:{}:R> (<t:{}:F>)", d.timestamp(), d.timestamp()))
                    .unwrap_or_else(|| "Within 24 hours".into());
                format!(
                    "• **District Bans:** Open until {dl}{blind_tag}\n\
                     • **Prev Match Ban (Locked):** {} = `{}` | {} = `{}`\n\
                     • Team leaders can ban via `/match ban` or the selector in their team channel.",
                    team1.name,
                    prev1.map(district_name).unwrap_or("None"),
                    team2.name,
                    prev2.map(district_name).unwrap_or("None"),
                )
            } else if settings.bans_enabled {
                format!(
                    "• **District Bans:** Disabled for **{}** — all {} enabled districts will be played.",
                    stage_label(&match_row.stage),
                    settings.enabled_districts.len()
                )
            } else {
                "• **District Bans:** Disabled for this tournament.".to_string()
            };

            let rules_checklist = if tournament.is_defensive() {
                format!(
                    "1️⃣ Submit district ban (if any) within {}h\n\
                     2️⃣ Agree on match time (admins schedule via `/match schedule`)\n\
                     3️⃣ Submit bases via `/base submit` ({}h before RW / {}h before normal match)\n\
                     4️⃣ Later base submitter attacks first • Peak = {} hits (CH9) • Max {} hits/player",
                    settings.ban_window_hours,
                    settings.weekend_base_deadline_hours,
                    settings.normal_base_deadline_hours,
                    settings.peak_hits,
                    settings.max_hits_per_player.unwrap_or(6),
                )
            } else {
                format!(
                    "1️⃣ Agree on match time\n\
                     2️⃣ Submit bases via `/base submit` ({}h before RW / {}h before normal match)",
                    settings.weekend_base_deadline_hours, settings.normal_base_deadline_hours,
                )
            };

            let mut ping_parts = Vec::new();
            if let Some(r1) = team1.role_id {
                ping_parts.push(format!("<@&{r1}>"));
            }
            if let Some(r2) = team2.role_id {
                ping_parts.push(format!("<@&{r2}>"));
            }
            let ping_text = if ping_parts.is_empty() {
                format!("**{}** vs **{}**", team1.name, team2.name)
            } else {
                ping_parts.join(" ")
            };

            let embed = CreateEmbed::new()
                .title(format!(
                    "⚔️ {} vs {}",
                    to_sans_serif_bold(&team1.name),
                    to_sans_serif_bold(&team2.name)
                ))
                .description(format!(
                    "**Match:** #{} • **Stage:** {}\n**Tournament:** {} ({})",
                    match_row.id,
                    stage_label(&match_row.stage),
                    tournament.name,
                    tournament.kind().display_label()
                ))
                .field("Ban Rules", ban_section, false)
                .field("Match Flow", rules_checklist, false)
                .color(Colour::BLURPLE);

            if let Err(e) = ch
                .id
                .send_message(http, CreateMessage::new().content(ping_text).embed(embed))
                .await
            {
                warn!(error = %explain_discord_perm_error("Post match intro", &e), "Match channel intro failed");
            }
        }
    }

    // Post interactive ban selector into each team's private channel when bans are open
    if match_row.bans_allowed {
        for (team, opp) in [(&team1, &team2), (&team2, &team1)] {
            let Some(tc_id) = team.channel_id else {
                continue;
            };
            let prev = matches::get_previous_match_ban(pool, tournament.id, team.id, match_row.id)
                .await
                .unwrap_or(None);

            let mut options = vec![
                CreateSelectMenuOption::new("No Ban (play all districts)", "none")
                    .description("Opt out of banning a district for this match"),
            ];

            for &d in &settings.enabled_districts {
                if settings.no_consecutive_same_ban && prev == Some(d) {
                    continue;
                }
                options.push(
                    CreateSelectMenuOption::new(
                        format!("Ban {} ({})", district_name(d), district_abbr(d)),
                        d.to_string(),
                    )
                    .description(format!("District #{d}")),
                );
            }

            let dl_str = match_row
                .ban_deadline
                .map(|d| format!("<t:{}:R> (<t:{}:F>)", d.timestamp(), d.timestamp()))
                .unwrap_or_else(|| "Within 24h".into());
            let prev_note = prev
                .map(|d| {
                    format!(
                        "\n⚠️ Excluded (banned last match): **{}**",
                        district_name(d)
                    )
                })
                .unwrap_or_default();

            let ping = team.role_id.map(|r| format!("<@&{r}>")).unwrap_or_default();

            let embed = CreateEmbed::new()
                .title(format!(
                    "🚫 District Ban Selection — Match #{}",
                    match_row.id
                ))
                .description(format!(
                    "**Opponent:** {}\n**Closes:** {dl_str}{prev_note}\n\n\
                     Select a district below (or use `/match ban`) within {}h.",
                    opp.name, settings.ban_window_hours
                ))
                .color(Colour::ORANGE);

            let menu = CreateSelectMenu::new(
                format!("mt:ban:{}:{}", match_row.id, team.id),
                CreateSelectMenuKind::String { options },
            )
            .placeholder("Choose a district to ban (or No Ban)…");

            let _ = ChannelId::new(tc_id as u64)
                .send_message(
                    http,
                    CreateMessage::new()
                        .content(ping)
                        .embed(embed)
                        .components(vec![CreateActionRow::SelectMenu(menu)]),
                )
                .await;
        }
    }

    Ok(created_channel)
}

/// Shared match creation + channel/ban provisioning helper used by `/match create`, seeding, and bracket auto-advancement.
#[allow(clippy::too_many_arguments)]
pub async fn create_and_provision_match(
    http: &Http,
    pool: &PgPool,
    caches: &crate::services::cache::BotCaches,
    guild_id: GuildId,
    t: &Tournament,
    s: &TournamentSettings,
    team1_id: i32,
    team2_id: i32,
    stage: &str,
    bracket_slot: Option<&str>,
) -> BotResult<(MatchRow, Option<ChannelId>)> {
    let m = matches::create_match_record(pool, t.id, s, team1_id, team2_id, stage, bracket_slot)
        .await?;
    let ch_opt = provision_match_channels(http, pool, guild_id, t, s, &m).await?;
    caches.invalidate_autocomplete().await;
    Ok((m, ch_opt))
}

/// Shared schedule application + notifications used by `/match schedule` and `mt:prop_conf:`.
pub async fn apply_match_schedule(
    http: &Http,
    pool: &PgPool,
    caches: &crate::services::cache::BotCaches,
    t: &Tournament,
    s: &TournamentSettings,
    m: &MatchRow,
    sched_utc: chrono::DateTime<Utc>,
) -> BotResult<()> {
    let _ = t;
    matches::update_scheduled_time(pool, m.id, sched_utc).await?;

    let (deadline_utc, dl_kind) = compute_base_deadline(sched_utc, s);
    let dispatch_utc = sched_utc - Duration::minutes(s.pre_match_dispatch_minutes.max(1) as i64);
    let (active, banned) = matches::get_active_districts_for_match(pool, m.id, s).await?;
    let banned_str = if m.bans_allowed && s.blind_bans && m.ban_locked_at.is_none() {
        "Blind (hidden until lock)".to_string()
    } else if banned.is_empty() {
        "None".to_string()
    } else {
        banned
            .iter()
            .map(|&d| district_abbr(d))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let sched_embed = CreateEmbed::new()
        .title(format!(
            "📅 Match Scheduled — {} vs {}",
            to_sans_serif_bold(&m.team1_name),
            to_sans_serif_bold(&m.team2_name)
        ))
        .description(format!(
            "**Match #{}** • {}\n\
             **Kickoff:** <t:{}:F> (<t:{}:R>)\n\
             **Base Deadline ({}):** <t:{}:F> (<t:{}:R>)\n\
             **Targets Delivered:** <t:{}:R> ({}m prior)\n\
             **Active Districts:** {}/{} (Banned: `{banned_str}`)",
            m.id,
            stage_label(&m.stage),
            sched_utc.timestamp(),
            sched_utc.timestamp(),
            dl_kind.label(),
            deadline_utc.timestamp(),
            deadline_utc.timestamp(),
            dispatch_utc.timestamp(),
            s.pre_match_dispatch_minutes,
            active.len(),
            s.enabled_districts.len(),
        ))
        .color(Colour::BLUE);

    if let Some(ann_ch) = s.announcements_channel_id {
        let _ = ChannelId::new(ann_ch as u64)
            .send_message(http, CreateMessage::new().embed(sched_embed.clone()))
            .await;
    }
    if let Some(mc) = m.match_channel_id {
        let _ = ChannelId::new(mc as u64)
            .send_message(http, CreateMessage::new().embed(sched_embed.clone()))
            .await;
    }
    for tid in [m.team1_id, m.team2_id] {
        if let Ok(team) = teams::get_team_by_id(pool, tid).await
            && let Some(tc) = team.channel_id
        {
            let _ = ChannelId::new(tc as u64)
                .send_message(http, CreateMessage::new().embed(sched_embed.clone()))
                .await;
        }
    }

    caches.invalidate_autocomplete().await;
    Ok(())
}

/// Spawn any next-round 8-team Double Elimination bracket matches whose feeder slots are both completed.
pub async fn advance_ready_bracket_matches(
    http: &Http,
    pool: &PgPool,
    caches: &crate::services::cache::BotCaches,
    guild_id: GuildId,
    t: &Tournament,
    s: &TournamentSettings,
) -> BotResult<Vec<(MatchRow, &'static str)>> {
    let rows = sqlx::query_as::<_, MatchRow>(
        "SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
         FROM matches m
         JOIN teams t1 ON m.team1_id = t1.id
         JOIN teams t2 ON m.team2_id = t2.id
         WHERE m.tournament_id = $1 AND m.bracket_slot IS NOT NULL",
    )
    .bind(t.id)
    .fetch_all(pool)
    .await?;

    let snaps: Vec<BracketMatchSnapshot> = rows
        .iter()
        .filter_map(|m| {
            m.bracket_slot.as_ref().map(|slot| BracketMatchSnapshot {
                slot: slot.clone(),
                team1_id: m.team1_id,
                team2_id: m.team2_id,
                winner_team_id: if m.status == "completed" {
                    m.winner_team_id
                } else {
                    None
                },
            })
        })
        .collect();

    let ready = compute_ready_bracket_advancements(&snaps);
    let mut created = Vec::new();
    for r in ready {
        let (m, _) = create_and_provision_match(
            http,
            pool,
            caches,
            guild_id,
            t,
            s,
            r.team1_id,
            r.team2_id,
            r.stage,
            Some(r.slot),
        )
        .await?;
        let label = find_bracket_rule(r.slot).map(|x| x.label).unwrap_or(r.slot);
        created.push((m, label));
    }
    Ok(created)
}

/// Create a match between two approved teams (Tournament Admin)
#[poise::command(slash_command)]
pub async fn create(
    ctx: Context<'_>,
    #[description = "First team"]
    #[autocomplete = "ac_team_approved"]
    team1: String,
    #[description = "Second team"]
    #[autocomplete = "ac_team_approved"]
    team2: String,
    #[description = "Bracket stage (Finals automatically disable bans)"] stage: Option<
        MatchStageArg,
    >,
    #[description = "Optional bracket slot code (e.g. WQ1, LF, GF)"] bracket_slot: Option<String>,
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

    let t1 = teams::get_team_by_name(&ctx.data().pool, t.id, &team1).await?;
    let t2 = teams::get_team_by_name(&ctx.data().pool, t.id, &team2).await?;
    if t1.id == t2.id {
        return Err(BotError::Validation(
            "A team cannot play against itself.".into(),
        ));
    }
    if !t1.is_approved || !t2.is_approved {
        return Err(BotError::Validation(
            "Both teams must be approved before creating a match.".into(),
        ));
    }

    let stage_str = stage.map(|st| st.as_str()).unwrap_or("standard");
    let (m, ch_opt) = create_and_provision_match(
        ctx.http(),
        &ctx.data().pool,
        &ctx.data().caches,
        guild_id,
        &t,
        &s,
        t1.id,
        t2.id,
        stage_str,
        bracket_slot.as_deref(),
    )
    .await?;

    let ch_note = ch_opt
        .map(|c| format!("\n**Channel:** <#{}>", c.get()))
        .unwrap_or_default();
    let ban_note = if m.bans_allowed {
        format!(
            "\n**Ban Window:** Closes <t:{}:R>",
            m.ban_deadline.map(|d| d.timestamp()).unwrap_or(0)
        )
    } else {
        "\n**Bans:** Disabled for this match".into()
    };

    send_embed(
        ctx,
        ok_embed(
            format!("Match #{} Created", m.id),
            format!(
                "**{}** vs **{}**\n**Stage:** {}{ch_note}{ban_note}",
                m.team1_name,
                m.team2_name,
                stage_label(&m.stage)
            ),
        ),
        eph,
    )
    .await
}

/// Ban a district for an upcoming match (Team Leader directly, or Admin)
#[poise::command(slash_command)]
pub async fn ban(
    ctx: Context<'_>,
    #[description = "District to ban (0-8, name, abbr like WV/DC, or 'none' for No Ban)"]
    #[autocomplete = "ac_district"]
    district: String,
    #[description = "Upcoming match (auto-detected inside match/team channels)"]
    #[autocomplete = "ac_match_pending"]
    match_id: Option<String>,
    #[description = "(Admin only) Team submitting the ban"]
    #[autocomplete = "ac_team_approved"]
    team: Option<String>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    let guild_id = require_guild(ctx)?;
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
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let is_admin = tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id).await?;

    let target_team = if let Some(team_name) = team {
        if !is_admin {
            return Err(BotError::PermissionDenied(
                "Only tournament admins can specify another team.".into(),
            ));
        }
        let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team_name).await?;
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
                    "You must be a Leader or Co-Leader of a team in this match.".into(),
                )
            })?
    };

    let banned_district = if matches!(
        district.trim().to_lowercase().as_str(),
        "none" | "no" | "noban" | "skip"
    ) {
        None
    } else {
        let d = resolve_district(&district).ok_or_else(|| {
            BotError::Validation(format!(
                "Unknown district `{district}`. Use 0-8, name/abbr, or `none`."
            ))
        })?;
        Some(d)
    };

    let all_bans = matches::submit_match_ban(
        &ctx.data().pool,
        &match_row,
        &s,
        target_team.id,
        banned_district,
        caller,
        is_admin,
    )
    .await?;

    let choice_label = banned_district.map(district_name).unwrap_or("No Ban");
    if let Some(mc) = match_row.match_channel_id {
        let banned_list: Vec<i32> = all_bans.iter().filter_map(|b| b.banned_district).collect();
        let active = compute_active_districts(&s.enabled_districts, &banned_list);
        let msg_embed = if s.blind_bans && all_bans.len() < 2 {
            info_embed(
                format!("🙈 Blind Ban Submitted — Match #{mid}"),
                format!(
                    "**{}** has locked in their district ban selection.\n⏳ Selections will be revealed automatically once both teams submit (or when the ban window closes).",
                    target_team.name
                ),
            )
        } else if s.blind_bans && all_bans.len() >= 2 {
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
                format!("🔓 Blind Bans Revealed — Match #{mid}"),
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
                    "\n🔒 Both teams submitted — **{} active districts** locked.",
                    active.len()
                )
            } else {
                "\n⏳ Waiting on opponent's ban selection.".into()
            };
            ok_embed(
                format!("Ban Submitted — Match #{mid}"),
                format!(
                    "**{}** chose: **{choice_label}**{lock_note}",
                    target_team.name
                ),
            )
        };

        let _ = ChannelId::new(mc as u64)
            .send_message(ctx.http(), CreateMessage::new().embed(msg_embed))
            .await;
    }

    send_admin_log(
        ctx.http(),
        &s,
        CreateEmbed::new()
            .title(format!("🚫 District Ban — Match #{mid}"))
            .field("Team", &target_team.name, true)
            .field("Ban", choice_label, true)
            .field("By", format!("<@{caller}>"), true)
            .color(Colour::ORANGE),
    )
    .await;

    send_embed(
        ctx,
        ok_embed(
            "Ban Recorded",
            format!(
                "**{}**'s ban for Match #{mid}: **{choice_label}**",
                target_team.name
            ),
        ),
        true,
    )
    .await
}

/// Propose a match time to your opponent (`Opponent Accept` -> `Admin Confirm & Schedule`)
#[poise::command(slash_command)]
pub async fn propose(
    ctx: Context<'_>,
    #[description = "Proposed time (e.g. 'Sat 19:30', '2027-01-02 19:30', or <t:...:F>)"]
    time: String,
    #[description = "Match ID (auto-detected inside match/team channels)"]
    #[autocomplete = "ac_match_pending"]
    match_id: Option<String>,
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
    let t = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(m.tournament_id)
        .fetch_one(&ctx.data().pool)
        .await?;
    if t.server_id != Some(guild_id.get() as i64) {
        return Err(BotError::MatchNotFound(m.id));
    }

    let tm = matches::get_user_team_in_match(
        &ctx.data().pool,
        caller,
        &m,
        &["leader", "sudo", "member"],
    )
    .await?
    .ok_or_else(|| {
        BotError::PermissionDenied("Only players in this match can propose a match time.".into())
    })?;

    let tz = timezones::get_timezone(&ctx.data().pool, caller).await?;
    let (off, iana) = tz
        .as_ref()
        .map(|r| (r.timezone_offset_minutes, r.iana_tz.as_deref()))
        .unwrap_or((0, None));
    let proposed_utc =
        parse_flexible_time(&time, off, iana, Utc::now()).map_err(BotError::Validation)?;

    let prop =
        matches::create_match_proposal(&ctx.data().pool, m.id, t.id, tm.id, caller, proposed_utc)
            .await?;

    let opp_id = if tm.id == m.team1_id {
        m.team2_id
    } else {
        m.team1_id
    };
    let opp = teams::get_team_by_id(&ctx.data().pool, opp_id).await?;
    let opp_ping = opp.role_id.map(|r| format!("<@&{r}> ")).unwrap_or_default();

    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let (dl, dl_kind) = compute_base_deadline(proposed_utc, &s);

    let prop_embed = CreateEmbed::new()
        .title(format!("🗓️ Match Time Proposed — Match #{}", m.id))
        .description(format!(
            "**{}** proposed kickoff: **<t:{}:F>** (<t:{}:R>)\n\
             • Base Deadline if confirmed ({}): <t:{}:F>\n\n\
             {} — please accept or decline below.",
            tm.name,
            proposed_utc.timestamp(),
            proposed_utc.timestamp(),
            dl_kind.label(),
            dl.timestamp(),
            opp.name,
        ))
        .color(Colour::TEAL);

    let btns = vec![CreateActionRow::Buttons(vec![
        CreateButton::new(format!("mt:prop_acc:{}", prop.id))
            .label("✅ Opponent Accept")
            .style(ButtonStyle::Success),
        CreateButton::new(format!("mt:prop_dec:{}", prop.id))
            .label("❌ Decline")
            .style(ButtonStyle::Danger),
    ])];

    let target_ch = m.match_channel_id.unwrap_or(ctx.channel_id().get() as i64);
    ChannelId::new(target_ch as u64)
        .send_message(
            ctx.http(),
            CreateMessage::new()
                .content(opp_ping)
                .embed(prop_embed)
                .components(btns),
        )
        .await?;

    send_embed(
        ctx,
        ok_embed(
            "Time Proposal Sent",
            format!(
                "Proposed <t:{}:F> for Match #{} in <#{target_ch}>.",
                proposed_utc.timestamp(),
                m.id
            ),
        ),
        true,
    )
    .await
}

/// Schedule a match using Discord hammer time, ISO, or weekday+time (Tournament Admin)
#[poise::command(slash_command)]
pub async fn schedule(
    ctx: Context<'_>,
    #[description = "Match time (<t:...:F>, '2027-01-02 19:30', or 'Sat 7:30pm')"] time: String,
    #[description = "Match ID (auto-detected inside match/team channels)"]
    #[autocomplete = "ac_match_pending"]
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
        return Err(BotError::MatchNotFound(m.id));
    }
    require_tournament_admin(ctx, t.id, &t.name).await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    let tz = timezones::get_timezone(&ctx.data().pool, caller).await?;
    let (off, iana) = tz
        .as_ref()
        .map(|r| (r.timezone_offset_minutes, r.iana_tz.as_deref()))
        .unwrap_or((0, None));
    let sched_utc =
        parse_flexible_time(&time, off, iana, Utc::now()).map_err(BotError::Validation)?;

    apply_match_schedule(
        ctx.http(),
        &ctx.data().pool,
        &ctx.data().caches,
        &t,
        &s,
        &m,
        sched_utc,
    )
    .await?;

    send_embed(
        ctx,
        ok_embed(
            format!("Match #{} Scheduled", m.id),
            format!("Kickoff set for <t:{}:F>.", sched_utc.timestamp()),
        ),
        eph,
    )
    .await
}

/// Start a match and initialize its live scoreboard (Tournament Admin)
#[poise::command(slash_command)]
pub async fn start(
    ctx: Context<'_>,
    #[description = "Match ID (auto-detected inside match/team channels)"]
    #[autocomplete = "ac_match_pending"]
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
    let mut m = matches::resolve_match_from_context(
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

    if !matches!(m.status.as_str(), "pending" | "scheduled") {
        return Err(BotError::Validation(format!(
            "Match #{mid} is `{}` — only pending/scheduled matches can be started.",
            m.status
        )));
    }

    sqlx::query("UPDATE matches SET status = 'active', ban_locked_at = COALESCE(ban_locked_at, NOW()) WHERE id = $1")
        .bind(mid)
        .execute(&ctx.data().pool)
        .await?;
    m.status = "active".into();

    // Post initial scoreboard in #results
    if let Some(res_ch) = s.results_channel_id
        && let Some(sb_msg_id) = post_initial_scoreboard(
            ctx.http(),
            &ctx.data().pool,
            ChannelId::new(res_ch as u64),
            &t,
            &s,
            &m,
        )
        .await?
    {
        sqlx::query("UPDATE matches SET scoreboard_message_id = $1, scoreboard_channel_id = $2 WHERE id = $3")
                .bind(sb_msg_id)
                .bind(res_ch)
                .bind(mid)
                .execute(&ctx.data().pool)
                .await?;
    }

    let (active, banned) =
        matches::get_active_districts_for_match(&ctx.data().pool, mid, &s).await?;
    let ordered = matches::effective_district_order(&m, &s, &active);
    let order_str = ordered
        .iter()
        .map(|&d| district_abbr(d))
        .collect::<Vec<_>>()
        .join(" → ");
    let banned_str = if banned.is_empty() {
        "None".to_string()
    } else {
        banned
            .iter()
            .map(|&d| district_name(d))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let first_str = match m.first_attacker_team_id {
        Some(fid) if fid == m.team1_id => format!("**{}** attacks first", m.team1_name),
        Some(fid) if fid == m.team2_id => format!("**{}** attacks first", m.team2_name),
        _ => "First attacker: TBD".into(),
    };

    let live_embed = CreateEmbed::new()
        .title(format!(
            "🔴 LIVE: {} vs {}",
            to_sans_serif_bold(&m.team1_name),
            to_sans_serif_bold(&m.team2_name)
        ))
        .description(format!(
            "**Match #{}** • {}\n**First Attacker:** {first_str}\n**Attack Order ({}):** `{order_str}`\n**Banned:** {banned_str}",
            m.id,
            stage_label(&m.stage),
            active.len()
        ))
        .color(Colour::RED);

    if let Some(ann_ch) = s.announcements_channel_id {
        let ping = s
            .participant_role_id
            .map(|r| format!("<@&{r}> "))
            .unwrap_or_default();
        let _ = ChannelId::new(ann_ch as u64)
            .send_message(
                ctx.http(),
                CreateMessage::new()
                    .content(format!("{ping}Match #{mid} is LIVE!"))
                    .embed(live_embed.clone()),
            )
            .await;
    }

    if let Some(mc) = m.match_channel_id {
        let next_opts: Vec<CreateSelectMenuOption> = ordered
            .iter()
            .map(|&d| {
                CreateSelectMenuOption::new(
                    format!("Next: {} ({})", district_name(d), district_abbr(d)),
                    d.to_string(),
                )
            })
            .collect();
        let next_menu = CreateSelectMenu::new(
            format!("mt:next_dist:{mid}"),
            CreateSelectMenuKind::String { options: next_opts },
        )
        .placeholder("📍 Announce Next Target District (for your team)…");

        let rows = vec![
            CreateActionRow::Buttons(vec![
                CreateButton::new(format!("mt:timer:{mid}:fc"))
                    .label(format!("⏱️ Start {}m FC Prep", s.fc_prep_minutes))
                    .style(ButtonStyle::Primary),
                CreateButton::new(format!("mt:timer:{mid}:next"))
                    .label(format!("⏱️ Start {}m Next-Hit", s.next_hit_prep_minutes))
                    .style(ButtonStyle::Secondary),
                CreateButton::new(format!("mt:score_pad:{mid}"))
                    .label("📝 Quick Score Pad")
                    .style(ButtonStyle::Success),
                CreateButton::new(format!("mt:rep_btn:{mid}"))
                    .label("🚩 Report Violation / DC")
                    .style(ButtonStyle::Danger),
            ]),
            CreateActionRow::SelectMenu(next_menu),
        ];
        let _ = ChannelId::new(mc as u64)
            .send_message(
                ctx.http(),
                CreateMessage::new().embed(live_embed).components(rows),
            )
            .await;
    }

    ctx.data().caches.invalidate_autocomplete().await;
    send_embed(
        ctx,
        ok_embed(
            format!("Match #{mid} Live"),
            "Scoreboard posted and live match controls initialized.",
        ),
        eph,
    )
    .await
}

/// Declare your team's next district target for an active match
#[poise::command(slash_command)]
pub async fn next_district(
    ctx: Context<'_>,
    #[description = "Next district your team will attack"]
    #[autocomplete = "ac_district"]
    district: String,
    #[description = "Active match (auto-detected inside match/team channels)"]
    #[autocomplete = "ac_match_active"]
    match_id: Option<String>,
    #[description = "(Admin only) Team declaring target"]
    #[autocomplete = "ac_team_approved"]
    team: Option<String>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    let guild_id = require_guild(ctx)?;
    let caller = ctx.author().id.get() as i64;
    let mut m = matches::resolve_match_from_context(
        &ctx.data().pool,
        match_id.as_deref(),
        ctx.channel_id().get() as i64,
        caller,
        Some(guild_id.get() as i64),
    )
    .await?;
    let t = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(m.tournament_id)
        .fetch_one(&ctx.data().pool)
        .await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let is_admin = tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id).await?;

    let d_num = resolve_district(&district)
        .ok_or_else(|| BotError::Validation(format!("Unknown district `{district}`.")))?;
    let (active, _) = matches::get_active_districts_for_match(&ctx.data().pool, m.id, &s).await?;
    if !active.contains(&d_num) {
        return Err(BotError::Validation(format!(
            "**{}** is banned or disabled in Match #{}.",
            district_name(d_num),
            m.id
        )));
    }

    let tm = if is_admin && let Some(tname) = team {
        teams::get_team_by_name(&ctx.data().pool, t.id, &tname).await?
    } else {
        matches::get_user_team_in_match(&ctx.data().pool, caller, &m, &["leader", "sudo", "member"])
            .await?
            .ok_or_else(|| {
                BotError::PermissionDenied(
                    "Only players in this match can declare their next district.".into(),
                )
            })?
    };

    matches::set_next_district(&ctx.data().pool, &m, tm.id, d_num).await?;
    if tm.id == m.team1_id {
        m.team1_next_district = Some(d_num);
    } else {
        m.team2_next_district = Some(d_num);
    }
    refresh_scoreboard_message(ctx.http(), &ctx.data().pool, &t, &s, &m, None).await;

    if let Some(mc) = m.match_channel_id {
        let _ = ChannelId::new(mc as u64)
            .send_message(
                ctx.http(),
                CreateMessage::new().embed(info_embed(
                    format!("🎯 Next District Declared — Match #{}", m.id),
                    format!(
                        "**{}** will attack **{}** next.",
                        tm.name,
                        district_name(d_num)
                    ),
                )),
            )
            .await;
    }

    send_embed(
        ctx,
        ok_embed(
            "Next Target Updated",
            format!(
                "Set next target for **{}** to **{}**.",
                tm.name,
                district_name(d_num)
            ),
        ),
        true,
    )
    .await
}

/// Set or reset a custom district attack order for a specific match (Tournament Admin)
#[poise::command(slash_command)]
pub async fn set_order(
    ctx: Context<'_>,
    #[description = "Ordered list (e.g. 'Peak, WV, GM, BC') or 'default' to clear override"]
    order: String,
    #[description = "Match ID (auto-detected inside match/team channels)"]
    #[autocomplete = "ac_match_all"]
    match_id: Option<String>,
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
    let t = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(m.tournament_id)
        .fetch_one(&ctx.data().pool)
        .await?;
    require_tournament_admin(ctx, t.id, &t.name).await?;

    let parsed: Option<Vec<i32>> = if matches!(
        order.trim().to_lowercase().as_str(),
        "default" | "reset" | "clear" | "none"
    ) {
        None
    } else {
        Some(parse_ordered_district_list(&order).map_err(BotError::Validation)?)
    };

    sqlx::query("UPDATE matches SET custom_district_order = $1 WHERE id = $2")
        .bind(&parsed)
        .bind(m.id)
        .execute(&ctx.data().pool)
        .await?;

    let msg = match &parsed {
        Some(v) => v
            .iter()
            .map(|&d| district_abbr(d))
            .collect::<Vec<_>>()
            .join(" → "),
        None => "Tournament default order restored".into(),
    };
    send_embed(
        ctx,
        ok_embed(
            format!("Match #{} Order Updated", m.id),
            format!("Order: `{msg}`"),
        ),
        true,
    )
    .await
}

/// Report a rule violation, prep-time overrun, or disconnect for admin review
#[poise::command(slash_command)]
pub async fn report(
    ctx: Context<'_>,
    #[description = "Violation or disconnect category"] category: ReportCategoryArg,
    #[description = "District involved (if applicable)"]
    #[autocomplete = "ac_district"]
    district: Option<String>,
    #[description = "Match ID (auto-detected inside match/team channels)"]
    #[autocomplete = "ac_match_all"]
    match_id: Option<String>,
    #[description = "Details (timestamp, undeployed troop/spell space, context)"] details: Option<
        String,
    >,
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
    let t = sqlx::query_as::<_, Tournament>("SELECT * FROM tournaments WHERE id = $1")
        .bind(m.tournament_id)
        .fetch_one(&ctx.data().pool)
        .await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    let reporting_team = matches::get_user_team_in_match(
        &ctx.data().pool,
        caller,
        &m,
        &["leader", "sudo", "member"],
    )
    .await?
    .ok_or_else(|| {
        BotError::PermissionDenied(
            "Only participants in this match can file a match report.".into(),
        )
    })?;

    let reported_team_id = if matches!(category, ReportCategoryArg::Disconnect) {
        reporting_team.id
    } else if reporting_team.id == m.team1_id {
        m.team2_id
    } else {
        m.team1_id
    };
    let d_num = district.as_deref().and_then(resolve_district);

    let rep = matches::create_match_report(
        &ctx.data().pool,
        m.id,
        t.id,
        reported_team_id,
        reporting_team.id,
        caller,
        category.as_str(),
        d_num,
        details.as_deref(),
    )
    .await?;

    let rep_target_name = if reported_team_id == m.team1_id {
        &m.team1_name
    } else {
        &m.team2_name
    };
    let dist_label = d_num.map(district_name).unwrap_or("General / Match");
    let pen_amt = match category {
        ReportCategoryArg::Disconnect => s.disconnect_penalty_thousandths,
        ReportCategoryArg::PrepTime => s.prep_penalty_thousandths,
        _ => s.prep_penalty_thousandths,
    };

    if let Some(log_ch) = s.admin_log_channel_id {
        let embed = CreateEmbed::new()
            .title(format!("🚩 Match Report #{} — Match #{}", rep.id, m.id))
            .description(format!(
                "**Category:** {}\n**Reported Team:** {}\n**District:** {dist_label}\n**Filed By:** <@{caller}> ({})\n{}",
                category.label(),
                rep_target_name,
                reporting_team.name,
                details
                    .as_deref()
                    .map(|d| format!("**Details:** {d}"))
                    .unwrap_or_default(),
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
                ctx.http(),
                CreateMessage::new().embed(embed).components(btns),
            )
            .await;
    }

    send_embed(
        ctx,
        ok_embed(
            format!("Report #{} Submitted", rep.id),
            "Tournament admins have been alerted in `#admin-log` with quick review actions.",
        ),
        true,
    )
    .await
}

/// End an active match, compute net winner & lock results (Tournament Admin)
#[poise::command(slash_command)]
pub async fn end(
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
    let mut m = matches::resolve_match_from_context(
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
    if m.status != "active" {
        return Err(BotError::Validation(format!(
            "Match #{mid} is `{}` — only active matches can be ended.",
            m.status
        )));
    }

    let scores = attacks::get_district_scores_map(&ctx.data().pool, mid).await?;
    let penalties = attacks::get_penalty_totals_by_team(&ctx.data().pool, mid).await?;
    let (active, _) = matches::get_active_districts_for_match(&ctx.data().pool, mid, &s).await?;

    let mut map1 = HashMap::new();
    let mut map2 = HashMap::new();
    for &d in &active {
        if let Some(sc) = scores.get(&(m.team1_id, d)) {
            map1.insert(d, (sc.current_stars, sc.current_percent));
        }
        if let Some(sc) = scores.get(&(m.team2_id, d)) {
            map2.insert(d, (sc.current_stars, sc.current_percent));
        }
    }
    let tot1 = compute_team_match_score(
        &active,
        &map1,
        penalties.get(&m.team1_id).copied().unwrap_or(0),
    );
    let tot2 = compute_team_match_score(
        &active,
        &map2,
        penalties.get(&m.team2_id).copied().unwrap_or(0),
    );

    let outcome = decide_match_winner(&tot1, &tot2);
    let (winner_id, winner_name): (Option<i32>, Option<&str>) = match outcome {
        MatchOutcome::Team1 => (Some(m.team1_id), Some(&m.team1_name)),
        MatchOutcome::Team2 => (Some(m.team2_id), Some(&m.team2_name)),
        MatchOutcome::Tie => (None, None),
    };

    sqlx::query("UPDATE matches SET status = 'completed', completed_at = NOW(), winner_team_id = $1 WHERE id = $2")
        .bind(winner_id)
        .bind(mid)
        .execute(&ctx.data().pool)
        .await?;
    m.status = "completed".into();
    m.winner_team_id = winner_id;

    refresh_scoreboard_message(ctx.http(), &ctx.data().pool, &t, &s, &m, winner_name).await;

    if let Some(mc) = m.match_channel_id {
        let headline = match winner_name {
            Some(w) => format!("🏆 **{w}** won Match #{mid}!"),
            None => format!("🤝 Match #{mid} ended in a tie!"),
        };
        let embed = CreateEmbed::new()
            .title(format!("🏁 Match #{mid} Completed"))
            .description(format!(
                "{headline}\n\n\
                 • **{}:** {}★ {}% (Penalties: `-{}`) → **Net `{}`**\n\
                 • **{}:** {}★ {}% (Penalties: `-{}`) → **Net `{}`**",
                m.team1_name,
                tot1.raw_stars,
                tot1.raw_percent,
                format_thousandths(tot1.penalty_thousandths),
                format_thousandths(tot1.net_thousandths),
                m.team2_name,
                tot2.raw_stars,
                tot2.raw_percent,
                format_thousandths(tot2.penalty_thousandths),
                format_thousandths(tot2.net_thousandths),
            ))
            .color(Colour::GOLD);
        let _ = ChannelId::new(mc as u64)
            .send_message(ctx.http(), CreateMessage::new().embed(embed))
            .await;
    }

    ctx.data().caches.invalidate_autocomplete().await;

    // Check if completing this bracket match unblocks next-round matchups (Item #15)
    let ready_next = if m.bracket_slot.is_some() {
        let rows = sqlx::query_as::<_, MatchRow>(
            "SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
             FROM matches m
             JOIN teams t1 ON m.team1_id = t1.id
             JOIN teams t2 ON m.team2_id = t2.id
             WHERE m.tournament_id = $1 AND m.bracket_slot IS NOT NULL",
        )
        .bind(t.id)
        .fetch_all(&ctx.data().pool)
        .await
        .unwrap_or_default();
        let snaps: Vec<BracketMatchSnapshot> = rows
            .iter()
            .filter_map(|r| {
                r.bracket_slot.as_ref().map(|slot| BracketMatchSnapshot {
                    slot: slot.clone(),
                    team1_id: r.team1_id,
                    team2_id: r.team2_id,
                    winner_team_id: if r.status == "completed" {
                        r.winner_team_id
                    } else {
                        None
                    },
                })
            })
            .collect();
        compute_ready_bracket_advancements(&snaps)
    } else {
        Vec::new()
    };

    if ready_next.is_empty() {
        send_embed(
            ctx,
            ok_embed(
                format!("Match #{mid} Completed"),
                winner_name
                    .map(|w| format!("Winner: **{w}**"))
                    .unwrap_or_else(|| "Result: Tie".into()),
            ),
            eph,
        )
        .await
    } else {
        let slots_list: Vec<String> = ready_next.iter().map(|r| format!("`{}`", r.slot)).collect();
        let embed = ok_embed(
            format!("Match #{mid} Completed"),
            format!(
                "{}\n\n🚀 Ready next-round bracket slot(s): {}\nClick below (or run `/tournament advance-bracket`) to create them!",
                winner_name
                    .map(|w| format!("Winner: **{w}**"))
                    .unwrap_or_else(|| "Result: Tie".into()),
                slots_list.join(", ")
            ),
        );
        let btns = vec![CreateActionRow::Buttons(vec![
            CreateButton::new(format!("mt:brk_next:{}", t.id))
                .label(format!(
                    "🚀 Spawn {} Next Bracket Match(es)",
                    ready_next.len()
                ))
                .style(ButtonStyle::Success),
        ])];
        ctx.send(
            poise::CreateReply::default()
                .embed(embed)
                .components(btns)
                .ephemeral(eph),
        )
        .await?;
        Ok(())
    }
}

/// Override which team attacks first in a match (Tournament Admin)
#[poise::command(slash_command)]
pub async fn set_first_attacker(
    ctx: Context<'_>,
    #[description = "Match ID"]
    #[autocomplete = "ac_match_pending"]
    match_id: String,
    #[description = "Team that attacks first"]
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

    let mid = matches::parse_match_id(&match_id)?;
    let m = matches::get_match(&ctx.data().pool, mid, Some(t.id)).await?;
    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;
    if tm.id != m.team1_id && tm.id != m.team2_id {
        return Err(BotError::Validation(format!(
            "**{}** is not in Match #{mid}.",
            tm.name
        )));
    }

    sqlx::query("UPDATE matches SET first_attacker_team_id = $1 WHERE id = $2")
        .bind(tm.id)
        .bind(mid)
        .execute(&ctx.data().pool)
        .await?;

    if let Some(mc) = m.match_channel_id {
        let _ = ChannelId::new(mc as u64)
            .send_message(
                ctx.http(),
                CreateMessage::new().embed(info_embed(
                    format!("⚔️ First Attacker Set — Match #{mid}"),
                    format!("**{}** will attack first.", tm.name),
                )),
            )
            .await;
    }

    send_embed(
        ctx,
        ok_embed(
            "First Attacker Updated",
            format!("**{}** set as first attacker for Match #{mid}.", tm.name),
        ),
        true,
    )
    .await
}

/// Start a 2m initial FC or 3m next-hit prep timer in the match channel
#[poise::command(slash_command)]
pub async fn timer(
    ctx: Context<'_>,
    #[description = "Active match"]
    #[autocomplete = "ac_match_all"]
    match_id: String,
    #[description = "Timer type"] kind: PrepTimerKindArg,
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
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    let (tk, mins, label) = match kind {
        PrepTimerKindArg::FcPrep => ("fc_prep", s.fc_prep_minutes.max(1), "Initial FC Prep"),
        PrepTimerKindArg::NextHitPrep => (
            "next_hit_prep",
            s.next_hit_prep_minutes.max(1),
            "Next-Hit Prep",
        ),
    };
    let now = Utc::now();
    let expires = now + Duration::minutes(mins as i64);
    let target_ch = m.match_channel_id.unwrap_or(ctx.channel_id().get() as i64);

    sqlx::query(
        "INSERT INTO match_timers
             (tournament_id, match_id, timer_kind, channel_id, duration_seconds, started_at, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(t.id)
    .bind(mid)
    .bind(tk)
    .bind(target_ch)
    .bind(mins * 60)
    .bind(now)
    .bind(expires)
    .execute(&ctx.data().pool)
    .await?;

    let _ = ChannelId::new(target_ch as u64)
        .send_message(
            ctx.http(),
            CreateMessage::new().embed(info_embed(
                format!("⏱️ {label} Timer — Match #{mid} ({mins}m)"),
                format!(
                    "Started by <@{}> • Expires <t:{}:R> (<t:{}:T>)",
                    ctx.author().id.get(),
                    expires.timestamp(),
                    expires.timestamp()
                ),
            )),
        )
        .await;

    send_embed(
        ctx,
        ok_embed(
            "Timer Started",
            format!("{label} ({mins}m) running in <#{target_ch}>."),
        ),
        true,
    )
    .await
}

/// List matches in a tournament
#[poise::command(slash_command)]
pub async fn list(
    ctx: Context<'_>,
    #[description = "Filter by status"] status: Option<MatchStatusFilterArg>,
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

    let st_filter = match status.unwrap_or(MatchStatusFilterArg::All) {
        MatchStatusFilterArg::All => None,
        MatchStatusFilterArg::Pending => Some("pending"),
        MatchStatusFilterArg::Scheduled => Some("scheduled"),
        MatchStatusFilterArg::Active => Some("active"),
        MatchStatusFilterArg::Completed => Some("completed"),
    };

    let rows = sqlx::query_as::<_, MatchRow>(
        "SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
         FROM matches m
         JOIN teams t1 ON m.team1_id = t1.id
         JOIN teams t2 ON m.team2_id = t2.id
         WHERE m.tournament_id = $1 AND ($2::text IS NULL OR m.status = $2)
         ORDER BY m.id DESC
         LIMIT 15",
    )
    .bind(t.id)
    .bind(st_filter)
    .fetch_all(&ctx.data().pool)
    .await?;

    if rows.is_empty() {
        return send_embed(
            ctx,
            info_embed(format!("Matches — {}", t.name), "No matches found."),
            eph,
        )
        .await;
    }

    let lines: Vec<String> = rows
        .into_iter()
        .map(|m| {
            let icon = match m.status.as_str() {
                "active" => "🔴",
                "scheduled" => "📅",
                "completed" => "✅",
                _ => "⏳",
            };
            let time = m
                .scheduled_time
                .map(|dt| format!(" • <t:{}:R>", dt.timestamp()))
                .unwrap_or_default();
            format!(
                "{icon} **#{}** {} vs {} — *{}* (`{}`){time}",
                m.id,
                m.team1_name,
                m.team2_name,
                stage_label(&m.stage),
                m.status
            )
        })
        .collect();

    send_embed(
        ctx,
        info_embed(format!("⚔️ Matches — {}", t.name), lines.join("\n")),
        eph,
    )
    .await
}

/// Delete a match and its Discord channel (Tournament Admin)
#[poise::command(slash_command)]
pub async fn delete(
    ctx: Context<'_>,
    #[description = "Match ID"]
    #[autocomplete = "ac_match_all"]
    match_id: String,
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

    let mid = matches::parse_match_id(&match_id)?;
    let m = matches::get_match(&ctx.data().pool, mid, Some(t.id)).await?;
    sqlx::query("DELETE FROM matches WHERE id = $1")
        .bind(mid)
        .execute(&ctx.data().pool)
        .await?;
    ctx.data().caches.invalidate_autocomplete().await;

    if let Some(ch_id) = m.match_channel_id
        && let Err(e) = ChannelId::new(ch_id as u64).delete(ctx.http()).await
    {
        warn!(error = %e, "Could not delete match channel");
    }

    send_embed(
        ctx,
        ok_embed(
            "Match Deleted",
            format!(
                "Deleted Match **#{mid}** ({} vs {}).",
                m.team1_name, m.team2_name
            ),
        ),
        true,
    )
    .await
}
