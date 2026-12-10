use poise::CreateReply;
use serenity::all::{Colour, CreateAttachment, CreateEmbed, RoleId, User};

use crate::db::models::{Team, TournamentType};
use crate::db::queries::{attacks, tournaments};
use crate::discord::commands::match_cmd::{
    advance_ready_bracket_matches, create_and_provision_match,
};
use crate::discord::messages::{err_embed, info_embed, ok_embed, stage_label};
use crate::discord::{
    Context, ac_tournament, require_guild, require_super_admin, require_tournament_admin,
    send_embed,
};
use crate::domain::districts::{district_name, parse_custom_district_hits, parse_district_list};
use crate::domain::qualifiers::generate_8_team_qf_pairings;
use crate::domain::schedule::parse_hammer_time;
use crate::error::{BotError, BotResult};
use crate::render::bracket::{BracketMatchCard, render_bracket_png};
use crate::services::infrastructure::{
    archive_tournament_channels, create_tournament_infrastructure,
};

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum TournamentTypeArg {
    #[name = "Offensive (Normal)"]
    Offensive,
    #[name = "Defensive"]
    Defensive,
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum TournamentStatusArg {
    #[name = "setup"]
    Setup,
    #[name = "registration"]
    Registration,
    #[name = "qualifier"]
    Qualifier,
    #[name = "active"]
    Active,
    #[name = "paused"]
    Paused,
    #[name = "completed"]
    Completed,
}

impl TournamentStatusArg {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Registration => "registration",
            Self::Qualifier => "qualifier",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
        }
    }
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum DistrictScopeArg {
    #[name = "Enabled Match Districts"]
    Enabled,
    #[name = "Offensive Qualifier Districts"]
    Qualifier,
    #[name = "Attacking Qualifier Districts"]
    AttackingQual,
    #[name = "Defending Qualifier Districts"]
    DefendingQual,
    #[name = "Attacking Phase 1 Districts"]
    QualPhase1,
    #[name = "Attacking Phase 2 Districts"]
    QualPhase2,
    #[name = "Mandatory Opening District Order"]
    MandatoryOrder,
    #[name = "Default District Order"]
    DefaultOrder,
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum ScreenshotTargetArg {
    #[name = "Team Private Channels"]
    TeamChannel,
    #[name = "Match Channel"]
    MatchChannel,
    #[name = "Both Team & Match Channels"]
    Both,
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum FirstAttackerRuleArg {
    #[name = "Later Base Submitter Attacks First"]
    LateBaseSubmitter,
    #[name = "Manual Admin Selection"]
    Manual,
}

#[poise::command(
    slash_command,
    guild_only,
    subcommands(
        "create",
        "configure",
        "set_rules",
        "set_districts",
        "set_windows",
        "set_status",
        "add_admin",
        "remove_admin",
        "admins",
        "list",
        "info",
        "current",
        "bracket",
        "seed_bracket",
        "advance_bracket",
        "clone",
        "health",
        "archive",
        "delete"
    ),
    subcommand_required
)]
pub async fn tournament(_ctx: Context<'_>) -> BotResult<()> {
    Ok(())
}

/// Create a new offensive or defensive tournament (Super Admin)
#[poise::command(slash_command)]
pub async fn create(
    ctx: Context<'_>,
    #[description = "Tournament name (3-50 chars)"] name: String,
    #[description = "Short initials (2-6 chars, e.g. CC1, DEF1)"] initials: String,
    #[description = "Tournament mode (Offensive or Defensive)"] tournament_type: TournamentTypeArg,
    #[description = "Initial status (defaults to setup)"] initial_status: Option<
        TournamentStatusArg,
    >,
    #[description = "Optional tournament description"] description: Option<String>,
    #[description = "Show response publicly? (default: false)"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(false);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    require_super_admin(ctx).await?;
    let guild_id = require_guild(ctx)?;

    if !(3..=50).contains(&name.trim().len()) {
        return Err(BotError::Validation(
            "Tournament name must be 3–50 characters.".into(),
        ));
    }
    if !(2..=6).contains(&initials.trim().len()) {
        return Err(BotError::Validation(
            "Initials must be 2–6 characters.".into(),
        ));
    }

    let kind = match tournament_type {
        TournamentTypeArg::Offensive => TournamentType::Offensive,
        TournamentTypeArg::Defensive => TournamentType::Defensive,
    };
    let status = initial_status.map(|s| s.as_str()).unwrap_or("setup");

    let (t, s) = tournaments::create_tournament_with_settings(
        &ctx.data().pool,
        &name,
        &initials,
        kind,
        status,
        guild_id.get() as i64,
        ctx.author().id.get() as i64,
        description.as_deref(),
    )
    .await?;

    let infra_ok = create_tournament_infrastructure(
        ctx.http(),
        &ctx.data().pool,
        guild_id,
        t.id,
        &t.name,
        &t.initials,
    )
    .await
    .is_ok();

    ctx.data().caches.invalidate_autocomplete().await;

    let mut embed = ok_embed(
        format!("Tournament Created — {} ({})", t.name, t.initials),
        format!(
            "**Mode:** {}\n**Status:** `{}`\n**Infrastructure:** {}",
            t.kind().display_label(),
            t.status,
            if infra_ok {
                "✅ Categories, roles & channels ready"
            } else {
                "⚠️ Partial setup (check bot permissions)"
            }
        ),
    )
    .field("Peak Hits / Max Hits", format!("{} / {}", s.peak_hits, s.max_hits_per_player.map(|v| v.to_string()).unwrap_or("∞".into())), true)
    .field("Bans Enabled", if s.bans_enabled { "Yes" } else { "No" }, true)
    .field(
        "Base Deadlines",
        format!("RW: {}h prior | Normal: {}h prior", s.weekend_base_deadline_hours, s.normal_base_deadline_hours),
        true,
    )
    .footer(serenity::all::CreateEmbedFooter::new(
        "Customize anything via /tournament configure, /tournament set-rules, /tournament set-districts",
    ));

    if let Some(desc) = &t.description {
        embed = embed.field("Description", desc, false);
    }

    send_embed(ctx, embed, eph).await
}

/// Configure general, ban, timer & window settings for a tournament (Super Admin)
#[allow(clippy::too_many_arguments)]
#[poise::command(slash_command)]
pub async fn configure(
    ctx: Context<'_>,
    #[description = "Tournament name or initials"]
    #[autocomplete = "ac_tournament"]
    tournament: String,
    #[description = "Enable qualifier stage?"] has_qualifiers: Option<bool>,
    #[description = "Minimum members per team"] min_members: Option<i32>,
    #[description = "Maximum members per team"] max_members: Option<i32>,
    #[description = "Enable district bans?"] bans_enabled: Option<bool>,
    #[description = "Ban window duration in hours (default 24)"] ban_window_hours: Option<i32>,
    #[description = "Forbid consecutive same-district bans?"] no_consecutive_same_ban: Option<bool>,
    #[description = "Blind bans (hide bans until both lock or window closes)?"] blind_bans: Option<
        bool,
    >,
    #[description = "Auto-chain Next-Hit prep timer after Hit #1 is logged?"]
    auto_prep_timers: Option<bool>,
    #[description = "Allow reusing previous match base layouts / Base Vault?"]
    allow_base_reuse: Option<bool>,
    #[description = "Mutual timezone availability start local hour (0-23, default 16)"]
    optimal_window_start_hour: Option<i32>,
    #[description = "Mutual timezone availability end local hour (0-23, default 23)"]
    optimal_window_end_hour: Option<i32>,
    #[description = "Where pre-match screenshots are delivered"] screenshot_target: Option<
        ScreenshotTargetArg,
    >,
    #[description = "How first attacker is chosen"] first_attacker_rule: Option<
        FirstAttackerRuleArg,
    >,
    #[description = "Show response publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(false);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    require_super_admin(ctx).await?;
    let guild_id = require_guild(ctx)?;
    let t = tournaments::get_tournament_by_name_or_initials(
        &ctx.data().pool,
        &tournament,
        Some(guild_id.get() as i64),
    )
    .await?;
    let mut s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    if let Some(v) = has_qualifiers {
        s.has_qualifiers = v;
    }
    if let Some(v) = min_members {
        s.min_team_members = (v > 0).then_some(v);
    }
    if let Some(v) = max_members {
        s.max_team_members = (v > 0).then_some(v);
    }
    if let (Some(min), Some(max)) = (s.min_team_members, s.max_team_members)
        && min > max
    {
        return Err(BotError::Validation(
            "`min_members` cannot exceed `max_members`.".into(),
        ));
    }
    if let Some(v) = bans_enabled {
        s.bans_enabled = v;
    }
    if let Some(v) = ban_window_hours {
        s.ban_window_hours = v.max(1);
    }
    if let Some(v) = no_consecutive_same_ban {
        s.no_consecutive_same_ban = v;
    }
    if let Some(v) = blind_bans {
        s.blind_bans = v;
    }
    if let Some(v) = auto_prep_timers {
        s.auto_prep_timers = v;
    }
    if let Some(v) = allow_base_reuse {
        s.allow_base_reuse = v;
    }
    if let Some(v) = optimal_window_start_hour {
        s.optimal_window_start_hour = v.clamp(0, 23);
    }
    if let Some(v) = optimal_window_end_hour {
        s.optimal_window_end_hour = v.clamp(0, 23);
    }
    if let Some(v) = screenshot_target {
        s.screenshot_delivery_target = match v {
            ScreenshotTargetArg::TeamChannel => "team_channel",
            ScreenshotTargetArg::MatchChannel => "match_channel",
            ScreenshotTargetArg::Both => "both",
        }
        .into();
    }
    if let Some(v) = first_attacker_rule {
        s.first_attacker_rule = match v {
            FirstAttackerRuleArg::LateBaseSubmitter => "late_base_submitter",
            FirstAttackerRuleArg::Manual => "manual",
        }
        .into();
    }

    sqlx::query(
        "UPDATE tournament_settings
         SET has_qualifiers = $1,
             min_team_members = $2,
             max_team_members = $3,
             bans_enabled = $4,
             ban_window_hours = $5,
             no_consecutive_same_ban = $6,
             blind_bans = $7,
             auto_prep_timers = $8,
             allow_base_reuse = $9,
             optimal_window_start_hour = $10,
             optimal_window_end_hour = $11,
             screenshot_delivery_target = $12,
             first_attacker_rule = $13,
             updated_at = NOW()
         WHERE tournament_id = $14",
    )
    .bind(s.has_qualifiers)
    .bind(s.min_team_members)
    .bind(s.max_team_members)
    .bind(s.bans_enabled)
    .bind(s.ban_window_hours)
    .bind(s.no_consecutive_same_ban)
    .bind(s.blind_bans)
    .bind(s.auto_prep_timers)
    .bind(s.allow_base_reuse)
    .bind(s.optimal_window_start_hour)
    .bind(s.optimal_window_end_hour)
    .bind(&s.screenshot_delivery_target)
    .bind(&s.first_attacker_rule)
    .bind(t.id)
    .execute(&ctx.data().pool)
    .await?;

    let embed = ok_embed(
        format!("Configured — {}", t.name),
        format!(
            "**Qualifiers:** {}\n**Team Size:** {}–{}\n**Bans:** {} ({}h, consecutive block: {}, blind: {})\n**Auto Prep Timers:** {} • **Base Reuse:** {}\n**Mutual TZ Window:** {:02}:00–{:02}:59 local\n**Screenshot Target:** `{}` • **First Attacker:** `{}`",
            if s.has_qualifiers {
                "Enabled"
            } else {
                "Disabled"
            },
            s.min_team_members
                .map(|v| v.to_string())
                .unwrap_or("1".into()),
            s.max_team_members
                .map(|v| v.to_string())
                .unwrap_or("∞".into()),
            if s.bans_enabled {
                "Enabled"
            } else {
                "Disabled"
            },
            s.ban_window_hours,
            s.no_consecutive_same_ban,
            s.blind_bans,
            s.auto_prep_timers,
            s.allow_base_reuse,
            s.optimal_window_start_hour,
            s.optimal_window_end_hour,
            s.screenshot_delivery_target,
            s.first_attacker_rule,
        ),
    );
    send_embed(ctx, embed, eph).await
}

#[allow(clippy::too_many_arguments)]
/// Configure combat, hit-limit, deadline & qualifier slot rules (Super Admin)
#[poise::command(slash_command)]
pub async fn set_rules(
    ctx: Context<'_>,
    #[description = "Tournament name or initials"]
    #[autocomplete = "ac_tournament"]
    tournament: String,
    #[description = "Hits allowed on Capital Peak (e.g. 3 defensive, 2 offensive)"]
    peak_hits: Option<i32>,
    #[description = "Max counted hits per player per match (0 = unlimited)"]
    max_hits_per_player: Option<i32>,
    #[description = "Exempt Peak's final hit from player hit cap?"] peak_last_hit_exempt: Option<
        bool,
    >,
    #[description = "Normal match base deadline (hours before match)"]
    normal_deadline_hours: Option<i32>,
    #[description = "Raid Weekend base deadline (hours before RW start)"]
    weekend_deadline_hours: Option<i32>,
    #[description = "Pre-match screenshot dispatch (minutes before match)"]
    dispatch_minutes: Option<i32>,
    #[description = "Prep penalty in thousandths (25 = 0.025)"] prep_penalty_thousandths: Option<
        i32,
    >,
    #[description = "Disconnect penalty in thousandths (25 = 0.025)"]
    disconnect_penalty_thousandths: Option<i32>,
    #[description = "Disconnect retry star cap (default 2)"] disconnect_star_cap: Option<i32>,
    #[description = "Attacking qualifier qualifying slots (default 5)"] attacking_slots: Option<
        i32,
    >,
    #[description = "Defending qualifier qualifying slots (default 3)"] defending_slots: Option<
        i32,
    >,
    #[description = "Total teams qualifying for bracket (default 8)"] qualified_count: Option<i32>,
    #[description = "Attacking qualifier Phase 1 timer minutes (default 15)"]
    phase1_minutes: Option<i32>,
    #[description = "Attacking qualifier Phase 2 timer minutes (default 25)"]
    phase2_minutes: Option<i32>,
    #[description = "Stages where bans are forbidden (comma-separated)"] no_ban_stages: Option<
        String,
    >,
    #[description = "Custom per-district hit counts (e.g. 'Peak:3, BC:2, GM:3' or 'clear')"]
    custom_district_hits: Option<String>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    require_super_admin(ctx).await?;
    let guild_id = require_guild(ctx)?;
    let t = tournaments::get_tournament_by_name_or_initials(
        &ctx.data().pool,
        &tournament,
        Some(guild_id.get() as i64),
    )
    .await?;
    let mut s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    if let Some(v) = peak_hits {
        s.peak_hits = v.clamp(1, 5);
    }
    if let Some(v) = max_hits_per_player {
        s.max_hits_per_player = (v > 0).then_some(v);
    }
    if let Some(v) = peak_last_hit_exempt {
        s.peak_last_hit_exempt = v;
    }
    if let Some(v) = normal_deadline_hours {
        s.normal_base_deadline_hours = v.max(0);
    }
    if let Some(v) = weekend_deadline_hours {
        s.weekend_base_deadline_hours = v.max(0);
    }
    if let Some(v) = dispatch_minutes {
        s.pre_match_dispatch_minutes = v.max(1);
    }
    if let Some(v) = prep_penalty_thousandths {
        s.prep_penalty_thousandths = v.max(0);
    }
    if let Some(v) = disconnect_penalty_thousandths {
        s.disconnect_penalty_thousandths = v.max(0);
    }
    if let Some(v) = disconnect_star_cap {
        s.disconnect_star_cap = v.clamp(0, 3);
    }
    if let Some(v) = attacking_slots {
        s.attacking_qualifier_slots = v.max(0);
    }
    if let Some(v) = defending_slots {
        s.defending_qualifier_slots = v.max(0);
    }
    if let Some(v) = qualified_count {
        s.qualified_team_count = v.max(2);
    }
    if let Some(v) = phase1_minutes {
        s.attacking_phase1_minutes = v.max(1);
    }
    if let Some(v) = phase2_minutes {
        s.attacking_phase2_minutes = v.max(1);
    }
    if let Some(stages) = no_ban_stages {
        s.no_ban_stages = stages
            .split(',')
            .map(|x| x.trim().to_lowercase())
            .filter(|x| !x.is_empty())
            .collect();
    }
    if let Some(raw_hits) = custom_district_hits {
        s.custom_district_hits =
            sqlx::types::Json(parse_custom_district_hits(&raw_hits).map_err(BotError::Validation)?);
    }

    sqlx::query(
        "UPDATE tournament_settings
         SET peak_hits = $1,
             max_hits_per_player = $2,
             peak_last_hit_exempt = $3,
             normal_base_deadline_hours = $4,
             weekend_base_deadline_hours = $5,
             pre_match_dispatch_minutes = $6,
             prep_penalty_thousandths = $7,
             disconnect_penalty_thousandths = $8,
             disconnect_star_cap = $9,
             attacking_qualifier_slots = $10,
             defending_qualifier_slots = $11,
             qualified_team_count = $12,
             attacking_phase1_minutes = $13,
             attacking_phase2_minutes = $14,
             no_ban_stages = $15,
             custom_district_hits = $16,
             updated_at = NOW()
         WHERE tournament_id = $17",
    )
    .bind(s.peak_hits)
    .bind(s.max_hits_per_player)
    .bind(s.peak_last_hit_exempt)
    .bind(s.normal_base_deadline_hours)
    .bind(s.weekend_base_deadline_hours)
    .bind(s.pre_match_dispatch_minutes)
    .bind(s.prep_penalty_thousandths)
    .bind(s.disconnect_penalty_thousandths)
    .bind(s.disconnect_star_cap)
    .bind(s.attacking_qualifier_slots)
    .bind(s.defending_qualifier_slots)
    .bind(s.qualified_team_count)
    .bind(s.attacking_phase1_minutes)
    .bind(s.attacking_phase2_minutes)
    .bind(&s.no_ban_stages)
    .bind(&s.custom_district_hits)
    .bind(t.id)
    .execute(&ctx.data().pool)
    .await?;

    let embed = ok_embed(
        format!("Rules Updated — {}", t.name),
        format!(
            "• **Peak Hits:** {} | **Max Hits/Player:** {} (Peak last hit exempt: `{}`)\n\
             • **Deadlines:** RW `{}h` prior | Normal `{}h` prior | Dispatch `T-{}m`\n\
             • **Penalties:** Prep `-{}` | Disconnect `-{}` (cap `{}`★)\n\
             • **Qualifiers:** Atk Top {} + Def Top {} → **{} Teams** | Timers `{}`m / `{}`m",
            s.peak_hits,
            s.max_hits_per_player
                .map(|v| v.to_string())
                .unwrap_or("∞".into()),
            s.peak_last_hit_exempt,
            s.weekend_base_deadline_hours,
            s.normal_base_deadline_hours,
            s.pre_match_dispatch_minutes,
            crate::domain::scoring::format_thousandths(s.prep_penalty_thousandths),
            crate::domain::scoring::format_thousandths(s.disconnect_penalty_thousandths),
            s.disconnect_star_cap,
            s.attacking_qualifier_slots,
            s.defending_qualifier_slots,
            s.qualified_team_count,
            s.attacking_phase1_minutes,
            s.attacking_phase2_minutes,
        ),
    );
    send_embed(ctx, embed, true).await
}

/// Configure district lists for matches, qualifiers, or order (Super Admin)
#[poise::command(slash_command)]
pub async fn set_districts(
    ctx: Context<'_>,
    #[description = "Tournament name or initials"]
    #[autocomplete = "ac_tournament"]
    tournament: String,
    #[description = "Which district set to update"] scope: DistrictScopeArg,
    #[description = "Comma-separated district IDs or names (e.g. '0,2' or 'Peak,WV')"]
    districts: String,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    require_super_admin(ctx).await?;
    let guild_id = require_guild(ctx)?;
    let t = tournaments::get_tournament_by_name_or_initials(
        &ctx.data().pool,
        &tournament,
        Some(guild_id.get() as i64),
    )
    .await?;

    let parsed = if matches!(
        scope,
        DistrictScopeArg::MandatoryOrder | DistrictScopeArg::DefaultOrder
    ) {
        // Preserve explicit order for order-based lists
        let mut out = Vec::new();
        for tok in districts
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let d = crate::domain::districts::resolve_district(tok)
                .ok_or_else(|| BotError::Validation(format!("Unknown district `{tok}`.")))?;
            if !out.contains(&d) {
                out.push(d);
            }
        }
        out
    } else {
        parse_district_list(&districts).map_err(BotError::Validation)?
    };

    let (col, label) = match scope {
        DistrictScopeArg::Enabled => ("enabled_districts", "Enabled Districts"),
        DistrictScopeArg::Qualifier => ("qualifier_districts", "Offensive Qualifier Districts"),
        DistrictScopeArg::AttackingQual => (
            "attacking_qualifier_districts",
            "Attacking Qualifier Districts",
        ),
        DistrictScopeArg::DefendingQual => (
            "defending_qualifier_districts",
            "Defending Qualifier Districts",
        ),
        DistrictScopeArg::QualPhase1 => {
            ("attacking_phase1_districts", "Attacking Phase 1 Districts")
        }
        DistrictScopeArg::QualPhase2 => {
            ("attacking_phase2_districts", "Attacking Phase 2 Districts")
        }
        DistrictScopeArg::MandatoryOrder => ("mandatory_district_order", "Mandatory Opening Order"),
        DistrictScopeArg::DefaultOrder => ("default_district_order", "Default Fallback Order"),
    };

    let sql = format!(
        "UPDATE tournament_settings SET {col} = $1, updated_at = NOW() WHERE tournament_id = $2"
    );
    sqlx::query(&sql)
        .bind(&parsed)
        .bind(t.id)
        .execute(&ctx.data().pool)
        .await?;

    let names = parsed
        .iter()
        .map(|&d| format!("{d} ({})", district_name(d)))
        .collect::<Vec<_>>()
        .join(", ");
    send_embed(
        ctx,
        ok_embed(format!("{label} Updated — {}", t.name), names),
        true,
    )
    .await
}

/// Configure qualifier and Raid Weekend UTC schedules (Super Admin)
#[allow(clippy::too_many_arguments)]
#[poise::command(slash_command)]
pub async fn set_windows(
    ctx: Context<'_>,
    #[description = "Tournament name or initials"]
    #[autocomplete = "ac_tournament"]
    tournament: String,
    #[description = "Attacking qualifier start (<t:epoch:F> or unix seconds)"]
    attacking_start: Option<String>,
    #[description = "Attacking qualifier end (<t:epoch:F> or unix seconds)"] attacking_end: Option<
        String,
    >,
    #[description = "Defending qualifier start (<t:epoch:F> or unix seconds)"]
    defending_start: Option<String>,
    #[description = "Defending qualifier end (<t:epoch:F> or unix seconds)"] defending_end: Option<
        String,
    >,
    #[description = "RW start weekday (0=Mon .. 4=Fri .. 6=Sun)"] rw_start_weekday: Option<i32>,
    #[description = "RW start UTC hour (0-23, default 7)"] rw_start_utc_hour: Option<i32>,
    #[description = "RW start UTC minute (0-59, default 0)"] rw_start_utc_minute: Option<i32>,
    #[description = "RW duration in hours (default 72)"] rw_duration_hours: Option<i32>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    require_super_admin(ctx).await?;
    let guild_id = require_guild(ctx)?;
    let t = tournaments::get_tournament_by_name_or_initials(
        &ctx.data().pool,
        &tournament,
        Some(guild_id.get() as i64),
    )
    .await?;
    let mut s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    if let Some(v) = attacking_start {
        s.attacking_qualifier_start = Some(parse_hammer_time(&v).map_err(BotError::Validation)?);
    }
    if let Some(v) = attacking_end {
        s.attacking_qualifier_end = Some(parse_hammer_time(&v).map_err(BotError::Validation)?);
    }
    if let Some(v) = defending_start {
        s.defending_qualifier_start = Some(parse_hammer_time(&v).map_err(BotError::Validation)?);
    }
    if let Some(v) = defending_end {
        s.defending_qualifier_end = Some(parse_hammer_time(&v).map_err(BotError::Validation)?);
    }
    if let Some(v) = rw_start_weekday {
        s.rw_start_weekday = v.rem_euclid(7);
    }
    if let Some(v) = rw_start_utc_hour {
        s.rw_start_utc_hour = v.clamp(0, 23);
    }
    if let Some(v) = rw_start_utc_minute {
        s.rw_start_utc_minute = v.clamp(0, 59);
    }
    if let Some(v) = rw_duration_hours {
        s.rw_duration_hours = v.max(1);
    }

    sqlx::query(
        "UPDATE tournament_settings
         SET attacking_qualifier_start = $1,
             attacking_qualifier_end = $2,
             defending_qualifier_start = $3,
             defending_qualifier_end = $4,
             rw_start_weekday = $5,
             rw_start_utc_hour = $6,
             rw_start_utc_minute = $7,
             rw_duration_hours = $8,
             updated_at = NOW()
         WHERE tournament_id = $9",
    )
    .bind(s.attacking_qualifier_start)
    .bind(s.attacking_qualifier_end)
    .bind(s.defending_qualifier_start)
    .bind(s.defending_qualifier_end)
    .bind(s.rw_start_weekday)
    .bind(s.rw_start_utc_hour)
    .bind(s.rw_start_utc_minute)
    .bind(s.rw_duration_hours)
    .bind(t.id)
    .execute(&ctx.data().pool)
    .await?;

    let fmt_opt = |dt: Option<chrono::DateTime<chrono::Utc>>| {
        dt.map(|d| format!("<t:{}:F>", d.timestamp()))
            .unwrap_or_else(|| "Unset".into())
    };
    send_embed(
        ctx,
        ok_embed(
            format!("Schedule Windows Updated — {}", t.name),
            format!(
                "• **Attacking Qualifier:** {} → {}\n\
                 • **Defending Qualifier:** {} → {}\n\
                 • **Raid Weekend:** Weekday `{}` at `{:02}:{:02} UTC` for `{}h`",
                fmt_opt(s.attacking_qualifier_start),
                fmt_opt(s.attacking_qualifier_end),
                fmt_opt(s.defending_qualifier_start),
                fmt_opt(s.defending_qualifier_end),
                s.rw_start_weekday,
                s.rw_start_utc_hour,
                s.rw_start_utc_minute,
                s.rw_duration_hours,
            ),
        ),
        true,
    )
    .await
}

/// Update tournament lifecycle status (Super Admin)
#[poise::command(slash_command)]
pub async fn set_status(
    ctx: Context<'_>,
    #[description = "Tournament name or initials"]
    #[autocomplete = "ac_tournament"]
    tournament: String,
    #[description = "New status"] status: TournamentStatusArg,
    #[description = "Show response publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(false);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    require_super_admin(ctx).await?;
    let guild_id = require_guild(ctx)?;
    let t = tournaments::get_tournament_by_name_or_initials(
        &ctx.data().pool,
        &tournament,
        Some(guild_id.get() as i64),
    )
    .await?;

    let new_status = status.as_str();
    sqlx::query("UPDATE tournaments SET status = $1 WHERE id = $2")
        .bind(new_status)
        .bind(t.id)
        .execute(&ctx.data().pool)
        .await?;
    ctx.data().caches.invalidate_autocomplete().await;

    send_embed(
        ctx,
        ok_embed(
            "Status Updated",
            format!("**{}**: `{}` → `{}`", t.name, t.status, new_status),
        ),
        eph,
    )
    .await
}

/// Assign a tournament admin (Super Admin)
#[poise::command(slash_command)]
pub async fn add_admin(
    ctx: Context<'_>,
    #[description = "Tournament name or initials"]
    #[autocomplete = "ac_tournament"]
    tournament: String,
    #[description = "Discord user to grant tournament admin"] user: User,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    require_super_admin(ctx).await?;
    let guild_id = require_guild(ctx)?;
    let t = tournaments::get_tournament_by_name_or_initials(
        &ctx.data().pool,
        &tournament,
        Some(guild_id.get() as i64),
    )
    .await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    sqlx::query(
        "INSERT INTO tournament_admins (tournament_id, user_id, assigned_by)
         VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
    )
    .bind(t.id)
    .bind(user.id.get() as i64)
    .bind(ctx.author().id.get() as i64)
    .execute(&ctx.data().pool)
    .await?;

    if let Some(rid) = s.admin_role_id {
        let _ = ctx
            .http()
            .add_member_role(
                guild_id,
                user.id,
                RoleId::new(rid as u64),
                Some("Assigned tournament admin"),
            )
            .await;
    }

    send_embed(
        ctx,
        ok_embed(
            "Admin Assigned",
            format!("<@{}> is now an admin of **{}**.", user.id.get(), t.name),
        ),
        true,
    )
    .await
}

/// Remove a tournament admin (Super Admin)
#[poise::command(slash_command)]
pub async fn remove_admin(
    ctx: Context<'_>,
    #[description = "Tournament name or initials"]
    #[autocomplete = "ac_tournament"]
    tournament: String,
    #[description = "User to remove"] user: User,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    require_super_admin(ctx).await?;
    let guild_id = require_guild(ctx)?;
    let t = tournaments::get_tournament_by_name_or_initials(
        &ctx.data().pool,
        &tournament,
        Some(guild_id.get() as i64),
    )
    .await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    sqlx::query("DELETE FROM tournament_admins WHERE tournament_id = $1 AND user_id = $2")
        .bind(t.id)
        .bind(user.id.get() as i64)
        .execute(&ctx.data().pool)
        .await?;

    if let Some(rid) = s.admin_role_id {
        let _ = ctx
            .http()
            .remove_member_role(
                guild_id,
                user.id,
                RoleId::new(rid as u64),
                Some("Removed tournament admin"),
            )
            .await;
    }

    send_embed(
        ctx,
        ok_embed(
            "Admin Removed",
            format!(
                "<@{}> is no longer an admin of **{}**.",
                user.id.get(),
                t.name
            ),
        ),
        true,
    )
    .await
}

/// List tournament admins
#[poise::command(slash_command)]
pub async fn admins(
    ctx: Context<'_>,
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

    let rows: Vec<(i64, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT user_id, assigned_at FROM tournament_admins WHERE tournament_id = $1 ORDER BY assigned_at DESC",
    )
    .bind(t.id)
    .fetch_all(&ctx.data().pool)
    .await?;

    if rows.is_empty() {
        return send_embed(
            ctx,
            info_embed(
                format!("Admins — {}", t.name),
                "No tournament admins assigned yet.",
            ),
            eph,
        )
        .await;
    }

    let mut lines = Vec::new();
    for (uid, dt) in rows {
        let link = ctx
            .data()
            .caches
            .fetch_player_link(ctx.serenity_context(), uid, Some(guild_id))
            .await;
        lines.push(format!("🛡️ {link} — assigned <t:{}:d>", dt.timestamp()));
    }
    send_embed(
        ctx,
        info_embed(format!("Admins — {}", t.name), lines.join("\n")),
        eph,
    )
    .await
}

/// List all tournaments in this server
#[poise::command(slash_command)]
pub async fn list(
    ctx: Context<'_>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(false);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let guild_id = require_guild(ctx)?;
    let list =
        tournaments::list_tournaments_in_server(&ctx.data().pool, guild_id.get() as i64).await?;

    if list.is_empty() {
        return send_embed(
            ctx,
            info_embed("Tournaments", "No tournaments found in this server."),
            eph,
        )
        .await;
    }

    let lines: Vec<String> = list
        .into_iter()
        .map(|t| {
            let icon = match t.status.as_str() {
                "active" => "🔴",
                "qualifier" => "🎯",
                "registration" => "📝",
                "paused" => "⏸️",
                "completed" => "✅",
                _ => "⚙️",
            };
            let mode = if t.tournament_type == "defensive" {
                "Defensive"
            } else {
                "Offensive"
            };
            format!(
                "{icon} **{}** (`{}`) — `{}` • `{}`",
                t.name, t.initials, mode, t.status
            )
        })
        .collect();

    send_embed(
        ctx,
        info_embed("🏆 Server Tournaments", lines.join("\n")),
        eph,
    )
    .await
}

async fn send_tournament_info(
    ctx: Context<'_>,
    tournament: Option<String>,
    eph: bool,
) -> BotResult<()> {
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
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    let (team_cnt, admin_cnt, match_cnt): (i64, i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT COUNT(*) FROM teams WHERE tournament_id = $1 AND approval_status <> 'rejected'),
            (SELECT COUNT(*) FROM tournament_admins WHERE tournament_id = $1),
            (SELECT COUNT(*) FROM matches WHERE tournament_id = $1)",
    )
    .bind(t.id)
    .fetch_one(&ctx.data().pool)
    .await?;

    let embed = CreateEmbed::new()
        .title(format!("🏆 {} ({})", t.name, t.initials))
        .description(
            t.description
                .clone()
                .unwrap_or_else(|| "Clan Capital Tournament".into()),
        )
        .color(Colour::GOLD)
        .field("Mode", t.kind().display_label(), true)
        .field("Status", t.status.to_uppercase(), true)
        .field(
            "Teams / Matches / Admins",
            format!("{team_cnt} / {match_cnt} / {admin_cnt}"),
            true,
        )
        .field(
            "Combat Rules",
            format!(
                "Peak: {} hits | Max/player: {} | Bans: {} ({}h)",
                s.peak_hits,
                s.max_hits_per_player
                    .map(|v| v.to_string())
                    .unwrap_or("∞".into()),
                if s.bans_enabled { "On" } else { "Off" },
                s.ban_window_hours
            ),
            false,
        )
        .field(
            "Deadlines",
            format!(
                "RW: {}h before RW | Normal: {}h before match | Dispatch: T-{}m",
                s.weekend_base_deadline_hours,
                s.normal_base_deadline_hours,
                s.pre_match_dispatch_minutes
            ),
            false,
        );

    send_embed(ctx, embed, eph).await
}

/// Show detailed configuration & summary of a tournament
#[poise::command(slash_command)]
pub async fn info(
    ctx: Context<'_>,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    send_tournament_info(ctx, tournament, !public.unwrap_or(false)).await
}

/// Show the active tournament in this server
#[poise::command(slash_command)]
pub async fn current(
    ctx: Context<'_>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    send_tournament_info(ctx, None, !public.unwrap_or(true)).await
}

/// View qualified seeds, matches, and rendered Double-Elimination bracket PNG
#[poise::command(slash_command)]
pub async fn bracket(
    ctx: Context<'_>,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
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

    let seeded = sqlx::query_as::<_, Team>(
        "SELECT * FROM teams WHERE tournament_id = $1 AND qualifier_seed IS NOT NULL ORDER BY qualifier_seed ASC",
    )
    .bind(t.id)
    .fetch_all(&ctx.data().pool)
    .await?;

    let matches_rows = sqlx::query_as::<_, crate::db::models::MatchRow>(
        "SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
         FROM matches m
         JOIN teams t1 ON m.team1_id = t1.id
         JOIN teams t2 ON m.team2_id = t2.id
         WHERE m.tournament_id = $1
         ORDER BY m.id ASC",
    )
    .bind(t.id)
    .fetch_all(&ctx.data().pool)
    .await?;

    let mut embed = info_embed(format!("🗂️ Bracket & Seeds — {}", t.name), "");
    if !seeded.is_empty() {
        let seed_str = seeded
            .iter()
            .map(|tm| {
                format!(
                    "`#{}` **{}** ({})",
                    tm.qualifier_seed.unwrap_or(0),
                    tm.name,
                    tm.qualified_via.as_deref().unwrap_or("seed")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        embed = embed.field("Qualified Seeds", seed_str, false);
    }

    let mut cards = Vec::new();
    if matches_rows.is_empty() {
        embed = embed.description("No bracket matches created yet.");
    } else {
        let mut m_lines = Vec::new();
        for m in &matches_rows {
            if let Some(ref slot) = m.bracket_slot {
                let (mut s1, mut s2) = ("—".to_string(), "—".to_string());
                if m.status == "active" || m.status == "completed" {
                    let scores = attacks::get_district_scores_map(&ctx.data().pool, m.id)
                        .await
                        .unwrap_or_default();
                    let st1: i32 = scores
                        .iter()
                        .filter(|((tid, _), _)| *tid == m.team1_id)
                        .map(|(_, v)| v.current_stars)
                        .sum();
                    let st2: i32 = scores
                        .iter()
                        .filter(|((tid, _), _)| *tid == m.team2_id)
                        .map(|(_, v)| v.current_stars)
                        .sum();
                    s1 = format!("{st1}★");
                    s2 = format!("{st2}★");
                }
                cards.push(BracketMatchCard {
                    slot: slot.clone(),
                    match_id: Some(m.id),
                    team1_name: m.team1_name.clone(),
                    team2_name: m.team2_name.clone(),
                    score1: s1,
                    score2: s2,
                    winner_side: m
                        .winner_team_id
                        .map(|w| if w == m.team1_id { 1 } else { 2 }),
                    status: m.status.clone(),
                });
            }
            let slot = m
                .bracket_slot
                .as_deref()
                .map(|s| format!("[{s}] "))
                .unwrap_or_default();
            let win = m
                .winner_team_id
                .map(|wid| {
                    let wname = if wid == m.team1_id {
                        &m.team1_name
                    } else {
                        &m.team2_name
                    };
                    format!(" → 🏆 **{wname}**")
                })
                .unwrap_or_default();
            m_lines.push(format!(
                "{slot}**#{}** {} vs {} — *{}* (`{}`){win}",
                m.id,
                m.team1_name,
                m.team2_name,
                stage_label(&m.stage),
                m.status
            ));
        }
        embed = embed.field("Matches", m_lines.join("\n"), false);
    }

    if cards.is_empty() {
        return send_embed(ctx, embed, eph).await;
    }

    let png = render_bracket_png(&t.name, &cards)?;
    ctx.send(
        CreateReply::default()
            .embed(embed)
            .attachment(CreateAttachment::bytes(png, "bracket.png"))
            .ephemeral(eph),
    )
    .await?;
    Ok(())
}

/// Seed top 8 qualified teams (#1v8, #4v5, #2v7, #3v6) — omit `teams` to auto-use finalized seeds
#[allow(clippy::too_many_arguments)]
#[poise::command(slash_command)]
pub async fn seed_bracket(
    ctx: Context<'_>,
    #[description = "Comma-separated 8 team names in seed order (omit to auto-use finalized qualifier seeds)"]
    teams: Option<String>,
    #[description = "Auto-create the 4 Winners Quarterfinal matches? (default: true)"]
    create_matches: Option<bool>,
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

    let mut team_ids = Vec::with_capacity(8);
    let mut resolved_names = Vec::with_capacity(8);

    if let Some(raw_list) = teams.filter(|x| !x.trim().is_empty()) {
        let names: Vec<String> = raw_list
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if names.len() != 8 {
            return Err(BotError::Validation(format!(
                "Expected 8 comma-separated team names (got {}). Omit `teams` to auto-seed top 8 from `/qualifier finalize`.",
                names.len()
            )));
        }
        for (idx, n) in names.iter().enumerate() {
            let tm = crate::db::queries::teams::get_team_by_name(&ctx.data().pool, t.id, n).await?;
            if !tm.is_approved {
                return Err(BotError::Validation(format!(
                    "Team **{}** is not approved yet.",
                    tm.name
                )));
            }
            if team_ids.contains(&tm.id) {
                return Err(BotError::Validation(format!(
                    "Duplicate team `{}` in seeds.",
                    tm.name
                )));
            }
            sqlx::query("UPDATE teams SET qualifier_seed = $1 WHERE id = $2")
                .bind((idx + 1) as i32)
                .bind(tm.id)
                .execute(&ctx.data().pool)
                .await?;
            team_ids.push(tm.id);
            resolved_names.push(tm.name);
        }
    } else {
        let auto_seeded = sqlx::query_as::<_, Team>(
            "SELECT * FROM teams
             WHERE tournament_id = $1 AND is_approved = TRUE AND qualifier_seed IS NOT NULL
             ORDER BY qualifier_seed ASC
             LIMIT 8",
        )
        .bind(t.id)
        .fetch_all(&ctx.data().pool)
        .await?;
        if auto_seeded.len() != 8 {
            return Err(BotError::Validation(format!(
                "Zero-typing auto-seeding requires 8 finalized qualifier seeds (found {}). Run `/qualifier finalize` first or pass `teams` explicitly.",
                auto_seeded.len()
            )));
        }
        for tm in auto_seeded {
            team_ids.push(tm.id);
            resolved_names.push(tm.name);
        }
    }

    let pairings = generate_8_team_qf_pairings(&team_ids).map_err(BotError::Validation)?;
    let mut created_lines = Vec::new();
    if create_matches.unwrap_or(true) {
        for (t1, t2, slot) in pairings {
            let (m, _) = create_and_provision_match(
                ctx.http(),
                &ctx.data().pool,
                &ctx.data().caches,
                guild_id,
                &t,
                &s,
                t1,
                t2,
                "winners_qf",
                Some(slot),
            )
            .await?;
            created_lines.push(format!(
                "`{slot}` Match **#{}**: {} vs {}",
                m.id, m.team1_name, m.team2_name
            ));
        }
    }

    let seed_summary = resolved_names
        .iter()
        .enumerate()
        .map(|(i, n)| format!("`#{}` {n}", i + 1))
        .collect::<Vec<_>>()
        .join(" • ");

    let mut embed = ok_embed(
        format!("8-Team Bracket Seeded — {}", t.name),
        format!("**Seeds:** {seed_summary}"),
    );
    if !created_lines.is_empty() {
        embed = embed.field(
            "Winners Quarterfinals Created",
            created_lines.join("\n"),
            false,
        );
    }
    send_embed(ctx, embed, true).await
}

/// Automatically create all ready next-round Double Elimination matches (Tournament Admin)
#[poise::command(slash_command)]
pub async fn advance_bracket(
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

    let created = advance_ready_bracket_matches(
        ctx.http(),
        &ctx.data().pool,
        &ctx.data().caches,
        guild_id,
        &t,
        &s,
    )
    .await?;
    if created.is_empty() {
        return send_embed(
            ctx,
            info_embed(
                format!("Bracket Up To Date — {}", t.name),
                "No additional next-round matchups have both feeder matches finished yet.",
            ),
            true,
        )
        .await;
    }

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
    send_embed(
        ctx,
        ok_embed("Next Bracket Matchups Created", lines.join("\n")),
        true,
    )
    .await
}

/// Clone an existing tournament's full rules, districts & settings into a new tournament (Super Admin)
#[poise::command(slash_command)]
pub async fn clone(
    ctx: Context<'_>,
    #[description = "Source tournament to clone rules/settings from"]
    #[autocomplete = "ac_tournament"]
    source: String,
    #[description = "New tournament name (3-50 chars)"] name: String,
    #[description = "New short initials (2-6 chars)"] initials: String,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    require_super_admin(ctx).await?;
    let guild_id = require_guild(ctx)?;
    let src = tournaments::get_tournament_by_name_or_initials(
        &ctx.data().pool,
        &source,
        Some(guild_id.get() as i64),
    )
    .await?;

    if !(3..=50).contains(&name.trim().len()) || !(2..=6).contains(&initials.trim().len()) {
        return Err(BotError::Validation(
            "Name must be 3–50 chars and initials 2–6 chars.".into(),
        ));
    }

    let caller = ctx.author().id.get() as i64;
    let (new_t, _) = tournaments::create_tournament_with_settings(
        &ctx.data().pool,
        &name,
        &initials,
        src.kind(),
        "setup",
        guild_id.get() as i64,
        caller,
        src.description.as_deref(),
    )
    .await?;

    let _cloned_settings =
        tournaments::clone_tournament_settings(&ctx.data().pool, src.id, new_t.id).await?;
    let _infra = create_tournament_infrastructure(
        ctx.http(),
        &ctx.data().pool,
        guild_id,
        new_t.id,
        &new_t.name,
        &new_t.initials,
    )
    .await?;
    ctx.data().caches.invalidate_autocomplete().await;

    send_embed(
        ctx,
        ok_embed(
            format!("Cloned Tournament — {}", new_t.name),
            format!(
                "Created **{}** (`{}`) with all custom rules, district orders, and settings copied from **{}**.\nFresh Discord roles & categories provisioned.",
                new_t.name, new_t.initials, src.name
            ),
        ),
        true,
    )
    .await
}

/// Audit a tournament's Discord channels, roles, permissions, and DB readiness (Admin)
#[poise::command(slash_command)]
pub async fn health(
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

    let guild_chs = guild_id.channels(ctx.http()).await.unwrap_or_default();
    let guild_roles = guild_id.roles(ctx.http()).await.unwrap_or_default();

    let ch_check = |label: &str, cid: Option<i64>| -> String {
        match cid {
            Some(id) if guild_chs.contains_key(&serenity::all::ChannelId::new(id as u64)) => {
                format!("✅ {label}: <#{id}>")
            }
            Some(id) => format!("❌ {label}: missing Discord channel `{id}`"),
            None => format!("⚠️ {label}: not configured"),
        }
    };
    let role_check = |label: &str, rid: Option<i64>| -> String {
        match rid {
            Some(id) if guild_roles.contains_key(&RoleId::new(id as u64)) => {
                format!("✅ {label}: <@&{id}>")
            }
            Some(id) => format!("❌ {label}: missing Discord role `{id}`"),
            None => format!("⚠️ {label}: not configured"),
        }
    };

    let channels_report = [
        ch_check("admin-log", s.admin_log_channel_id),
        ch_check("admin-images", s.admin_image_channel_id),
        ch_check("announcements", s.announcements_channel_id),
        ch_check("results", s.results_channel_id),
        ch_check("teams", s.teams_channel_id),
    ]
    .join("\n");
    let roles_report = [
        role_check("Admin Role", s.admin_role_id),
        role_check("Participant Role", s.participant_role_id),
    ]
    .join("\n");

    let cld = if ctx.data().config.cloudinary_creds().is_some() {
        "✅ Cloudinary configured"
    } else {
        "⚠️ Cloudinary unset (using `#admin-images` Discord CDN fallback)"
    };
    let active_timers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM match_timers WHERE tournament_id = $1 AND completed = FALSE",
    )
    .bind(t.id)
    .fetch_one(&ctx.data().pool)
    .await
    .unwrap_or(0);

    let embed = info_embed(
        format!("🩺 Tournament Health Audit — {}", t.name),
        format!("**Active DB Timers:** {active_timers}\n**Image Host:** {cld}"),
    )
    .field("Channels", channels_report, false)
    .field("Roles", roles_report, false);
    send_embed(ctx, embed, true).await
}

/// Lock tournament team/match channels read-only into an Archive category (Super Admin)
#[poise::command(slash_command)]
pub async fn archive(
    ctx: Context<'_>,
    #[description = "Tournament name or initials"]
    #[autocomplete = "ac_tournament"]
    tournament: String,
    #[description = "Type 'yes' to lock channels & archive"] confirm: String,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    require_super_admin(ctx).await?;
    let guild_id = require_guild(ctx)?;
    if !confirm.eq_ignore_ascii_case("yes") {
        return send_embed(
            ctx,
            err_embed("Cancelled", "Pass `confirm: yes` to archive channels."),
            true,
        )
        .await;
    }
    let t = tournaments::get_tournament_by_name_or_initials(
        &ctx.data().pool,
        &tournament,
        Some(guild_id.get() as i64),
    )
    .await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    let (cnt, warnings) =
        archive_tournament_channels(ctx.http(), &ctx.data().pool, guild_id, &t, &s).await?;
    sqlx::query("UPDATE tournaments SET status = 'completed' WHERE id = $1")
        .bind(t.id)
        .execute(&ctx.data().pool)
        .await?;
    ctx.data().caches.invalidate_autocomplete().await;

    let warn_note = if warnings.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n{}",
            warnings.into_iter().take(5).collect::<Vec<_>>().join("\n")
        )
    };
    send_embed(
        ctx,
        ok_embed(
            format!("Archived — {}", t.name),
            format!("Locked & archived **{cnt}** team/match channels and set status to `completed`.{warn_note}"),
        ),
        true,
    )
    .await
}

/// Soft-delete a tournament (Super Admin)
#[poise::command(slash_command)]
pub async fn delete(
    ctx: Context<'_>,
    #[description = "Tournament name or initials"]
    #[autocomplete = "ac_tournament"]
    tournament: String,
    #[description = "Type 'yes' to confirm"] confirm: String,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    require_super_admin(ctx).await?;
    let guild_id = require_guild(ctx)?;
    if !confirm.eq_ignore_ascii_case("yes") {
        return send_embed(
            ctx,
            err_embed(
                "Cancelled",
                "Pass `confirm: yes` to soft-delete this tournament.",
            ),
            true,
        )
        .await;
    }

    let t = tournaments::get_tournament_by_name_or_initials(
        &ctx.data().pool,
        &tournament,
        Some(guild_id.get() as i64),
    )
    .await?;
    sqlx::query("UPDATE tournaments SET is_deleted = TRUE WHERE id = $1")
        .bind(t.id)
        .execute(&ctx.data().pool)
        .await?;
    ctx.data().caches.invalidate_autocomplete().await;

    send_embed(
        ctx,
        ok_embed(
            "Tournament Deleted",
            format!(
                "**{}** (`{}`) has been soft-deleted (historical data preserved).",
                t.name, t.initials
            ),
        ),
        true,
    )
    .await
}
