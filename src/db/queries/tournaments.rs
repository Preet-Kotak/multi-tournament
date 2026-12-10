use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::db::models::{Tournament, TournamentSettings, TournamentType};
use crate::error::{BotError, BotResult};

pub async fn is_super_admin(pool: &PgPool, user_id: i64) -> BotResult<bool> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM super_admins WHERE user_id = $1)")
            .bind(user_id)
            .fetch_one(pool)
            .await?;
    Ok(exists)
}

pub async fn is_tournament_admin(
    pool: &PgPool,
    user_id: i64,
    tournament_id: i32,
) -> BotResult<bool> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tournament_admins WHERE tournament_id = $1 AND user_id = $2)",
    )
    .bind(tournament_id)
    .bind(user_id)
    .fetch_one(pool)
    .await?;
    Ok(exists)
}

pub async fn is_admin_or_super(pool: &PgPool, user_id: i64, tournament_id: i32) -> BotResult<bool> {
    if is_super_admin(pool, user_id).await? {
        return Ok(true);
    }
    is_tournament_admin(pool, user_id, tournament_id).await
}

pub async fn get_tournament_by_name_or_initials(
    pool: &PgPool,
    name_or_initials: &str,
    server_id: Option<i64>,
) -> BotResult<Tournament> {
    let row = if let Some(sid) = server_id {
        sqlx::query_as::<_, Tournament>(
            "SELECT * FROM tournaments
             WHERE (LOWER(name) = LOWER($1) OR LOWER(initials) = LOWER($1))
               AND server_id = $2
               AND is_deleted = FALSE
             LIMIT 1",
        )
        .bind(name_or_initials.trim())
        .bind(sid)
        .fetch_optional(pool)
        .await?
    } else {
        sqlx::query_as::<_, Tournament>(
            "SELECT * FROM tournaments
             WHERE (LOWER(name) = LOWER($1) OR LOWER(initials) = LOWER($1))
               AND is_deleted = FALSE
             LIMIT 1",
        )
        .bind(name_or_initials.trim())
        .fetch_optional(pool)
        .await?
    };

    row.ok_or_else(|| BotError::TournamentNotFound(name_or_initials.to_string()))
}

pub async fn get_active_tournament_in_server(
    pool: &PgPool,
    server_id: i64,
) -> BotResult<Tournament> {
    let row = sqlx::query_as::<_, Tournament>(
        "SELECT * FROM tournaments
         WHERE server_id = $1 AND is_deleted = FALSE
         ORDER BY CASE status
             WHEN 'active'       THEN 1
             WHEN 'qualifier'    THEN 2
             WHEN 'registration' THEN 3
             WHEN 'paused'       THEN 4
             WHEN 'setup'        THEN 5
             WHEN 'completed'    THEN 6
             ELSE 7
         END ASC, created_at DESC
         LIMIT 1",
    )
    .bind(server_id)
    .fetch_optional(pool)
    .await?;

    row.ok_or(BotError::NoActiveTournament)
}

pub async fn resolve_tournament(
    pool: &PgPool,
    tournament: Option<&str>,
    server_id: Option<i64>,
    allow_cross_server_named: bool,
) -> BotResult<Tournament> {
    if let Some(name) = tournament.map(str::trim).filter(|s| !s.is_empty()) {
        let sid = if allow_cross_server_named {
            None
        } else {
            server_id
        };
        get_tournament_by_name_or_initials(pool, name, sid).await
    } else {
        let sid = server_id.ok_or(BotError::NoActiveTournament)?;
        get_active_tournament_in_server(pool, sid).await
    }
}

pub async fn get_settings(pool: &PgPool, tournament_id: i32) -> BotResult<TournamentSettings> {
    sqlx::query_as::<_, TournamentSettings>(
        "SELECT * FROM tournament_settings WHERE tournament_id = $1",
    )
    .bind(tournament_id)
    .fetch_one(pool)
    .await
    .map_err(BotError::from)
}

#[allow(clippy::too_many_arguments)]
pub async fn create_tournament_with_settings(
    pool: &PgPool,
    name: &str,
    initials: &str,
    tournament_type: TournamentType,
    status: &str,
    server_id: i64,
    created_by: i64,
    description: Option<&str>,
) -> BotResult<(Tournament, TournamentSettings)> {
    let mut tx = pool.begin().await?;

    let dup: Option<i32> = sqlx::query_scalar(
        "SELECT id FROM tournaments
         WHERE is_deleted = FALSE AND (LOWER(name) = LOWER($1) OR LOWER(initials) = LOWER($2))",
    )
    .bind(name.trim())
    .bind(initials.trim())
    .fetch_optional(&mut *tx)
    .await?;

    if dup.is_some() {
        return Err(BotError::Validation(format!(
            "A tournament named `{name}` or with initials `{}` already exists.",
            initials.to_uppercase()
        )));
    }

    let tournament = sqlx::query_as::<_, Tournament>(
        "INSERT INTO tournaments (name, initials, tournament_type, status, server_id, created_by, description)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING *",
    )
    .bind(name.trim())
    .bind(initials.trim().to_uppercase())
    .bind(tournament_type.as_str())
    .bind(status)
    .bind(server_id)
    .bind(created_by)
    .bind(description)
    .fetch_one(&mut *tx)
    .await?;

    // Type-specific defaults, all fully configurable afterward via /tournament configure & /tournament set-rules
    let (
        bans_enabled,
        weekend_deadline_h,
        peak_hits,
        max_hits_per_player,
        peak_last_hit_exempt,
        mandatory_order,
    ): (bool, i32, i32, Option<i32>, bool, Vec<i32>) = match tournament_type {
        TournamentType::Defensive => (true, 5, 3, Some(6), true, vec![0, 2]),
        TournamentType::Offensive => (false, 12, 2, None, false, vec![]),
    };

    let settings = sqlx::query_as::<_, TournamentSettings>(
        "INSERT INTO tournament_settings (
             tournament_id,
             bans_enabled,
             weekend_base_deadline_hours,
             peak_hits,
             max_hits_per_player,
             peak_last_hit_exempt,
             mandatory_district_order
         ) VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING *",
    )
    .bind(tournament.id)
    .bind(bans_enabled)
    .bind(weekend_deadline_h)
    .bind(peak_hits)
    .bind(max_hits_per_player)
    .bind(peak_last_hit_exempt)
    .bind(&mandatory_order)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok((tournament, settings))
}

pub async fn can_view_qualifier_scores(
    pool: &PgPool,
    user_id: i64,
    tournament: &Tournament,
) -> BotResult<bool> {
    if matches!(
        tournament.status.as_str(),
        "active" | "completed" | "paused"
    ) {
        return Ok(true);
    }
    if tournament.status == "qualifier" {
        return is_admin_or_super(pool, user_id, tournament.id).await;
    }
    Ok(false)
}

#[allow(dead_code)]
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TournamentSummaryRow {
    pub id: i32,
    pub name: String,
    pub initials: String,
    pub tournament_type: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
}

pub async fn list_tournaments_in_server(
    pool: &PgPool,
    server_id: i64,
) -> BotResult<Vec<TournamentSummaryRow>> {
    sqlx::query_as::<_, TournamentSummaryRow>(
        "SELECT id, name, initials, tournament_type, status, created_at
         FROM tournaments
         WHERE server_id = $1 AND is_deleted = FALSE
         ORDER BY created_at DESC",
    )
    .bind(server_id)
    .fetch_all(pool)
    .await
    .map_err(BotError::from)
}

pub async fn autocomplete_tournaments(
    pool: &PgPool,
    server_id: Option<i64>,
    query: &str,
) -> Vec<(String, String)> {
    let pattern = format!("%{}%", query.trim().to_lowercase());
    let rows = if let Some(sid) = server_id {
        sqlx::query_as::<_, (String, String)>(
            "SELECT name, initials FROM tournaments
             WHERE server_id = $1 AND is_deleted = FALSE
               AND (LOWER(name) LIKE $2 OR LOWER(initials) LIKE $2)
             ORDER BY CASE status
                 WHEN 'active' THEN 1
                 WHEN 'qualifier' THEN 2
                 WHEN 'registration' THEN 3
                 WHEN 'paused' THEN 4
                 WHEN 'setup' THEN 5
                 ELSE 6
             END ASC, created_at DESC
             LIMIT 25",
        )
        .bind(sid)
        .bind(pattern)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query_as::<_, (String, String)>(
            "SELECT name, initials FROM tournaments
             WHERE is_deleted = FALSE
               AND (LOWER(name) LIKE $1 OR LOWER(initials) LIKE $1)
             ORDER BY CASE status
                 WHEN 'active' THEN 1
                 WHEN 'qualifier' THEN 2
                 WHEN 'registration' THEN 3
                 WHEN 'paused' THEN 4
                 WHEN 'setup' THEN 5
                 ELSE 6
             END ASC, created_at DESC
             LIMIT 25",
        )
        .bind(pattern)
        .fetch_all(pool)
        .await
    };

    rows.unwrap_or_default()
}

/// Copy all configurable `tournament_settings` rules/parameters from `source_tid` onto `target_tid`
/// (preserving server-specific infrastructure channels/roles created for `target_tid`).
pub async fn clone_tournament_settings(
    pool: &PgPool,
    source_tid: i32,
    target_tid: i32,
) -> BotResult<TournamentSettings> {
    let src = sqlx::query_as::<_, TournamentSettings>(
        "SELECT * FROM tournament_settings WHERE tournament_id = $1",
    )
    .bind(source_tid)
    .fetch_one(pool)
    .await?;

    sqlx::query_as::<_, TournamentSettings>(
        "UPDATE tournament_settings SET
            enabled_districts = $2,
            qualifier_districts = $3,
            has_qualifiers = $4,
            attacking_qualifier_districts = $5,
            defending_qualifier_districts = $6,
            attacking_phase1_districts = $7,
            attacking_phase1_minutes = $8,
            attacking_phase2_districts = $9,
            attacking_phase2_minutes = $10,
            attacking_qualifier_slots = $11,
            defending_qualifier_slots = $12,
            qualified_team_count = $13,
            attacking_qualifier_start = $14,
            attacking_qualifier_end = $15,
            defending_qualifier_start = $16,
            defending_qualifier_end = $17,
            min_team_members = $18,
            max_team_members = $19,
            bans_enabled = $20,
            bans_per_team = $21,
            ban_window_hours = $22,
            no_consecutive_same_ban = $23,
            no_ban_stages = $24,
            blind_bans = $25,
            rw_start_weekday = $26,
            rw_start_utc_hour = $27,
            rw_start_utc_minute = $28,
            rw_duration_hours = $29,
            normal_base_deadline_hours = $30,
            weekend_base_deadline_hours = $31,
            base_reminder_hours_before_normal = $32,
            base_reminder_hours_before_rw = $33,
            pre_match_dispatch_minutes = $34,
            screenshot_delivery_target = $35,
            first_attacker_rule = $36,
            peak_hits = $37,
            default_district_hits = $38,
            max_hits_per_player = $39,
            peak_last_hit_exempt = $40,
            mandatory_district_order = $41,
            default_district_order = $42,
            fc_prep_minutes = $43,
            next_hit_prep_minutes = $44,
            auto_prep_timers = $45,
            prep_penalty_thousandths = $46,
            disconnect_penalty_thousandths = $47,
            disconnect_star_cap = $48,
            disconnect_min_troop_space = $49,
            disconnect_min_spell_space = $50,
            allow_base_reuse = $51,
            optimal_window_start_hour = $52,
            optimal_window_end_hour = $53,
            qualifier_base_notes_phase1 = $54,
            qualifier_base_notes_phase2 = $55,
            custom_district_hits = $56
         WHERE tournament_id = $1
         RETURNING *",
    )
    .bind(target_tid)
    .bind(&src.enabled_districts)
    .bind(&src.qualifier_districts)
    .bind(src.has_qualifiers)
    .bind(&src.attacking_qualifier_districts)
    .bind(&src.defending_qualifier_districts)
    .bind(&src.attacking_phase1_districts)
    .bind(src.attacking_phase1_minutes)
    .bind(&src.attacking_phase2_districts)
    .bind(src.attacking_phase2_minutes)
    .bind(src.attacking_qualifier_slots)
    .bind(src.defending_qualifier_slots)
    .bind(src.qualified_team_count)
    .bind(src.attacking_qualifier_start)
    .bind(src.attacking_qualifier_end)
    .bind(src.defending_qualifier_start)
    .bind(src.defending_qualifier_end)
    .bind(src.min_team_members)
    .bind(src.max_team_members)
    .bind(src.bans_enabled)
    .bind(src.bans_per_team)
    .bind(src.ban_window_hours)
    .bind(src.no_consecutive_same_ban)
    .bind(&src.no_ban_stages)
    .bind(src.blind_bans)
    .bind(src.rw_start_weekday)
    .bind(src.rw_start_utc_hour)
    .bind(src.rw_start_utc_minute)
    .bind(src.rw_duration_hours)
    .bind(src.normal_base_deadline_hours)
    .bind(src.weekend_base_deadline_hours)
    .bind(src.base_reminder_hours_before_normal)
    .bind(src.base_reminder_hours_before_rw)
    .bind(src.pre_match_dispatch_minutes)
    .bind(&src.screenshot_delivery_target)
    .bind(&src.first_attacker_rule)
    .bind(src.peak_hits)
    .bind(src.default_district_hits)
    .bind(src.max_hits_per_player)
    .bind(src.peak_last_hit_exempt)
    .bind(&src.mandatory_district_order)
    .bind(&src.default_district_order)
    .bind(src.fc_prep_minutes)
    .bind(src.next_hit_prep_minutes)
    .bind(src.auto_prep_timers)
    .bind(src.prep_penalty_thousandths)
    .bind(src.disconnect_penalty_thousandths)
    .bind(src.disconnect_star_cap)
    .bind(src.disconnect_min_troop_space)
    .bind(src.disconnect_min_spell_space)
    .bind(src.allow_base_reuse)
    .bind(src.optimal_window_start_hour)
    .bind(src.optimal_window_end_hour)
    .bind(&src.qualifier_base_notes_phase1)
    .bind(&src.qualifier_base_notes_phase2)
    .bind(&src.custom_district_hits)
    .fetch_one(pool)
    .await
    .map_err(Into::into)
}
