use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;

use crate::db::models::{MatchBan, MatchProposalRow, MatchReportRow, MatchRow, TournamentSettings};
use crate::domain::districts::{
    compute_active_districts, compute_match_district_order, validate_ban_request,
};
use crate::error::{BotError, BotResult};

pub fn parse_match_id(raw: &str) -> BotResult<i32> {
    let digits: String = raw
        .trim()
        .trim_start_matches('#')
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<i32>().map_err(|_| {
        BotError::Validation(format!(
            "Could not parse a numeric match ID from `{raw}`. Use autocomplete or `#<id>`."
        ))
    })
}

pub async fn get_match(
    pool: &PgPool,
    match_id: i32,
    tournament_id: Option<i32>,
) -> BotResult<MatchRow> {
    let row = if let Some(tid) = tournament_id {
        sqlx::query_as::<_, MatchRow>(
            "SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
             FROM matches m
             JOIN teams t1 ON m.team1_id = t1.id
             JOIN teams t2 ON m.team2_id = t2.id
             WHERE m.id = $1 AND m.tournament_id = $2",
        )
        .bind(match_id)
        .bind(tid)
        .fetch_optional(pool)
        .await?
    } else {
        sqlx::query_as::<_, MatchRow>(
            "SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
             FROM matches m
             JOIN teams t1 ON m.team1_id = t1.id
             JOIN teams t2 ON m.team2_id = t2.id
             WHERE m.id = $1",
        )
        .bind(match_id)
        .fetch_optional(pool)
        .await?
    };

    row.ok_or(BotError::MatchNotFound(match_id))
}

pub async fn create_match_record(
    pool: &PgPool,
    tournament_id: i32,
    settings: &TournamentSettings,
    team1_id: i32,
    team2_id: i32,
    stage: &str,
    bracket_slot: Option<&str>,
) -> BotResult<MatchRow> {
    let bans_allowed = settings.bans_enabled && !settings.stage_forbids_bans(stage);
    let ban_deadline = if bans_allowed {
        Some(Utc::now() + Duration::hours(settings.ban_window_hours.max(1) as i64))
    } else {
        None
    };

    let match_id: i32 = sqlx::query_scalar(
        "INSERT INTO matches (tournament_id, team1_id, team2_id, status, stage, bracket_slot, bans_allowed, ban_deadline)
         VALUES ($1, $2, $3, 'pending', $4, $5, $6, $7)
         RETURNING id",
    )
    .bind(tournament_id)
    .bind(team1_id)
    .bind(team2_id)
    .bind(stage)
    .bind(bracket_slot)
    .bind(bans_allowed)
    .bind(ban_deadline)
    .fetch_one(pool)
    .await?;

    get_match(pool, match_id, Some(tournament_id)).await
}

pub async fn get_match_bans(pool: &PgPool, match_id: i32) -> BotResult<Vec<MatchBan>> {
    sqlx::query_as::<_, MatchBan>("SELECT * FROM match_bans WHERE match_id = $1 ORDER BY id ASC")
        .bind(match_id)
        .fetch_all(pool)
        .await
        .map_err(BotError::from)
}

/// Find the district a team banned in its immediately preceding match in this tournament (if any).
pub async fn get_previous_match_ban(
    pool: &PgPool,
    tournament_id: i32,
    team_id: i32,
    current_match_id: i32,
) -> BotResult<Option<i32>> {
    let prev_match_id: Option<i32> = sqlx::query_scalar(
        "SELECT id FROM matches
         WHERE tournament_id = $1
           AND id < $2
           AND (team1_id = $3 OR team2_id = $3)
         ORDER BY id DESC
         LIMIT 1",
    )
    .bind(tournament_id)
    .bind(current_match_id)
    .bind(team_id)
    .fetch_optional(pool)
    .await?;

    let Some(pmid) = prev_match_id else {
        return Ok(None);
    };

    let banned: Option<Option<i32>> = sqlx::query_scalar(
        "SELECT banned_district FROM match_bans WHERE match_id = $1 AND team_id = $2",
    )
    .bind(pmid)
    .bind(team_id)
    .fetch_optional(pool)
    .await?;

    Ok(banned.flatten())
}

/// Submit or update a district ban (or explicit `None` = No Ban) for a team in a match.
pub async fn submit_match_ban(
    pool: &PgPool,
    match_row: &MatchRow,
    settings: &TournamentSettings,
    team_id: i32,
    banned_district: Option<i32>,
    submitted_by: i64,
    is_admin_override: bool,
) -> BotResult<Vec<MatchBan>> {
    if !is_admin_override {
        if !matches!(match_row.status.as_str(), "pending" | "scheduled") {
            return Err(BotError::Validation(
                "Bans can only be submitted before the match starts.".into(),
            ));
        }
        if let Some(deadline) = match_row.ban_deadline
            && Utc::now() > deadline
        {
            return Err(BotError::Validation(format!(
                "The {}-hour ban window expired <t:{}:R>. Ask an admin if an override is needed.",
                settings.ban_window_hours,
                deadline.timestamp()
            )));
        }
    }

    let prev_ban =
        get_previous_match_ban(pool, match_row.tournament_id, team_id, match_row.id).await?;

    validate_ban_request(
        &settings.enabled_districts,
        match_row.bans_allowed,
        settings.no_consecutive_same_ban,
        prev_ban,
        banned_district,
    )
    .map_err(BotError::Validation)?;

    sqlx::query(
        "INSERT INTO match_bans (match_id, team_id, tournament_id, banned_district, submitted_by)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (match_id, team_id)
         DO UPDATE SET banned_district = $4, submitted_by = $5, created_at = NOW()",
    )
    .bind(match_row.id)
    .bind(team_id)
    .bind(match_row.tournament_id)
    .bind(banned_district)
    .bind(submitted_by)
    .execute(pool)
    .await?;

    let bans = get_match_bans(pool, match_row.id).await?;
    if bans.len() >= 2 && match_row.ban_locked_at.is_none() {
        sqlx::query("UPDATE matches SET ban_locked_at = NOW() WHERE id = $1")
            .bind(match_row.id)
            .execute(pool)
            .await?;
    }
    Ok(bans)
}

/// Compute active (non-banned) districts for a match.
pub async fn get_active_districts_for_match(
    pool: &PgPool,
    match_id: i32,
    settings: &TournamentSettings,
) -> BotResult<(Vec<i32>, Vec<i32>)> {
    let bans = get_match_bans(pool, match_id).await?;
    let banned: Vec<i32> = bans.into_iter().filter_map(|b| b.banned_district).collect();
    let active = compute_active_districts(&settings.enabled_districts, &banned);
    Ok((active, banned))
}

/// Compute the effective ordered active districts for a match.
/// Uses per-match `custom_district_order` if non-empty, otherwise builds from
/// `settings.mandatory_district_order` + `settings.default_district_order`.
pub fn effective_district_order(
    match_row: &MatchRow,
    settings: &TournamentSettings,
    active_districts: &[i32],
) -> Vec<i32> {
    if let Some(ref custom) = match_row.custom_district_order
        && !custom.is_empty()
    {
        let mut order: Vec<i32> = custom
            .iter()
            .copied()
            .filter(|d| active_districts.contains(d))
            .collect();
        for &d in active_districts {
            if !order.contains(&d) {
                order.push(d);
            }
        }
        return order;
    }
    compute_match_district_order(
        active_districts,
        &settings.mandatory_district_order,
        &settings.default_district_order,
    )
}

/// Set or update a team's declared next district for a match.
pub async fn set_next_district(
    pool: &PgPool,
    match_row: &MatchRow,
    team_id: i32,
    district: i32,
) -> BotResult<()> {
    let col = if team_id == match_row.team1_id {
        "team1_next_district"
    } else if team_id == match_row.team2_id {
        "team2_next_district"
    } else {
        return Err(BotError::Validation(
            "Team is not part of this match.".into(),
        ));
    };
    let sql = format!("UPDATE matches SET {col} = $1 WHERE id = $2");
    sqlx::query(&sql)
        .bind(district)
        .bind(match_row.id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Resolve a `MatchRow` either from an explicit `match_id` string or from context
/// (`match_channel_id` -> `teams.channel_id` active single match -> user's single active match).
pub async fn resolve_match_from_context(
    pool: &PgPool,
    explicit_match_id: Option<&str>,
    channel_id: i64,
    user_id: i64,
    server_id: Option<i64>,
) -> BotResult<MatchRow> {
    if let Some(raw) = explicit_match_id
        && !raw.trim().is_empty()
    {
        let id = parse_match_id(raw)?;
        return get_match(pool, id, None).await;
    }

    if let Some(m) = sqlx::query_as::<_, MatchRow>(
        "SELECT m.*, t1.name AS team1_name, t2.name AS team2_name
         FROM matches m
         JOIN teams t1 ON m.team1_id = t1.id
         JOIN teams t2 ON m.team2_id = t2.id
         JOIN tournaments tr ON tr.id = m.tournament_id
         WHERE m.match_channel_id = $1 AND tr.is_deleted = FALSE
         ORDER BY m.id DESC LIMIT 1",
    )
    .bind(channel_id)
    .fetch_optional(pool)
    .await?
    {
        return Ok(m);
    }

    let channel_team_matches = sqlx::query_as::<_, MatchRow>(
        "SELECT DISTINCT m.*, t1.name AS team1_name, t2.name AS team2_name
         FROM matches m
         JOIN teams t1 ON m.team1_id = t1.id
         JOIN teams t2 ON m.team2_id = t2.id
         JOIN teams t ON t.id IN (m.team1_id, m.team2_id)
         JOIN tournaments tr ON tr.id = m.tournament_id
         WHERE t.channel_id = $1
           AND tr.is_deleted = FALSE
           AND m.status IN ('pending', 'scheduled', 'active')
         ORDER BY m.id DESC LIMIT 3",
    )
    .bind(channel_id)
    .fetch_all(pool)
    .await?;

    if channel_team_matches.len() == 1 {
        return Ok(channel_team_matches.into_iter().next().unwrap());
    }
    if channel_team_matches.len() > 1 {
        let list: Vec<String> = channel_team_matches
            .iter()
            .map(|m| format!("#{}", m.id))
            .collect();
        return Err(BotError::Validation(format!(
            "Multiple active matches found for this team channel ({}). Please pick `match_id` explicitly.",
            list.join(", ")
        )));
    }

    let user_matches = sqlx::query_as::<_, MatchRow>(
        "SELECT DISTINCT m.*, t1.name AS team1_name, t2.name AS team2_name
         FROM matches m
         JOIN teams t1 ON m.team1_id = t1.id
         JOIN teams t2 ON m.team2_id = t2.id
         JOIN team_members tm ON tm.team_id IN (m.team1_id, m.team2_id)
         JOIN tournaments tr ON tr.id = m.tournament_id
         WHERE tm.user_id = $1
           AND ($2::bigint IS NULL OR tr.server_id = $2)
           AND tr.is_deleted = FALSE
           AND m.status IN ('pending', 'scheduled', 'active')
         ORDER BY m.id DESC LIMIT 3",
    )
    .bind(user_id)
    .bind(server_id)
    .fetch_all(pool)
    .await?;

    if user_matches.len() == 1 {
        return Ok(user_matches.into_iter().next().unwrap());
    }
    if user_matches.len() > 1 {
        let list: Vec<String> = user_matches.iter().map(|m| format!("#{}", m.id)).collect();
        return Err(BotError::Validation(format!(
            "You are in multiple active matches ({}). Please specify `match_id` or run this command inside your match channel.",
            list.join(", ")
        )));
    }

    Err(BotError::Validation(
        "Could not infer a match from this channel or your active roster. Please specify `match_id`."
            .into(),
    ))
}

pub async fn create_match_proposal(
    pool: &PgPool,
    match_id: i32,
    tournament_id: i32,
    proposed_by_team_id: i32,
    proposed_by_user_id: i64,
    proposed_time: DateTime<Utc>,
) -> BotResult<MatchProposalRow> {
    sqlx::query("UPDATE match_proposals SET status = 'superseded' WHERE match_id = $1 AND status = 'pending'")
        .bind(match_id)
        .execute(pool)
        .await?;

    sqlx::query_as::<_, MatchProposalRow>(
        "INSERT INTO match_proposals (match_id, tournament_id, proposed_by_team_id, proposed_by_user_id, proposed_time)
         VALUES ($1, $2, $3, $4, $5)
         RETURNING *",
    )
    .bind(match_id)
    .bind(tournament_id)
    .bind(proposed_by_team_id)
    .bind(proposed_by_user_id)
    .bind(proposed_time)
    .fetch_one(pool)
    .await
    .map_err(Into::into)
}

pub async fn get_match_proposal(pool: &PgPool, id: i32) -> BotResult<MatchProposalRow> {
    sqlx::query_as::<_, MatchProposalRow>("SELECT * FROM match_proposals WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| BotError::Validation("Match time proposal no longer exists.".into()))
}

#[allow(clippy::too_many_arguments)]
pub async fn create_match_report(
    pool: &PgPool,
    match_id: i32,
    tournament_id: i32,
    reported_team_id: i32,
    reporting_team_id: i32,
    reporter_id: i64,
    category: &str,
    district: Option<i32>,
    details: Option<&str>,
) -> BotResult<MatchReportRow> {
    sqlx::query_as::<_, MatchReportRow>(
        "INSERT INTO match_reports
             (match_id, tournament_id, reported_team_id, reporting_team_id, reporter_id, category, district, details)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         RETURNING *",
    )
    .bind(match_id)
    .bind(tournament_id)
    .bind(reported_team_id)
    .bind(reporting_team_id)
    .bind(reporter_id)
    .bind(category)
    .bind(district)
    .bind(details)
    .fetch_one(pool)
    .await
    .map_err(Into::into)
}

pub async fn get_match_report(pool: &PgPool, id: i32) -> BotResult<MatchReportRow> {
    sqlx::query_as::<_, MatchReportRow>("SELECT * FROM match_reports WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| BotError::Validation("Match report not found.".into()))
}

/// Find the user's team within a specific match (filtering by member roles).
pub async fn get_user_team_in_match(
    pool: &PgPool,
    user_id: i64,
    match_row: &MatchRow,
    roles: &[&str],
) -> BotResult<Option<crate::db::models::Team>> {
    let role_list: Vec<String> = roles.iter().map(|s| (*s).to_string()).collect();
    sqlx::query_as::<_, crate::db::models::Team>(
        "SELECT t.*
         FROM teams t
         JOIN team_members tm ON tm.team_id = t.id
         WHERE tm.user_id = $1
           AND tm.role = ANY($2)
           AND t.id IN ($3, $4)
         LIMIT 1",
    )
    .bind(user_id)
    .bind(&role_list)
    .bind(match_row.team1_id)
    .bind(match_row.team2_id)
    .fetch_optional(pool)
    .await
    .map_err(BotError::from)
}

pub async fn autocomplete_matches(
    pool: &PgPool,
    server_id: Option<i64>,
    statuses: Option<&[&str]>,
    tournament_filter: Option<&str>,
    query: &str,
) -> Vec<(String, String)> {
    let q = query.trim().to_lowercase();
    let tf = tournament_filter
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let status_vec: Option<Vec<String>> =
        statuses.map(|s| s.iter().map(|v| (*v).to_string()).collect());

    #[derive(sqlx::FromRow)]
    struct Row {
        id: i32,
        status: String,
        team1: String,
        team2: String,
        initials: String,
        tname: String,
    }

    let rows = sqlx::query_as::<_, Row>(
        "SELECT m.id, m.status, t1.name AS team1, t2.name AS team2, tr.initials, tr.name AS tname
         FROM matches m
         JOIN teams t1 ON m.team1_id = t1.id
         JOIN teams t2 ON m.team2_id = t2.id
         JOIN tournaments tr ON m.tournament_id = tr.id
         WHERE tr.is_deleted = FALSE
           AND ($1::bigint IS NULL OR tr.server_id = $1)
           AND ($2::text[] IS NULL OR m.status = ANY($2))
           AND ($3::text IS NULL OR LOWER(tr.name) = $3 OR LOWER(tr.initials) = $3)
         ORDER BY m.id DESC
         LIMIT 30",
    )
    .bind(server_id)
    .bind(&status_vec)
    .bind(&tf)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    rows.into_iter()
        .filter_map(|r| {
            let label = format!(
                "#{} [{}] {} vs {} ({})",
                r.id, r.initials, r.team1, r.team2, r.status
            );
            if q.is_empty()
                || label.to_lowercase().contains(&q)
                || r.tname.to_lowercase().contains(&q)
            {
                Some((label.chars().take(100).collect(), r.id.to_string()))
            } else {
                None
            }
        })
        .take(25)
        .collect()
}

pub async fn update_scheduled_time(
    pool: &PgPool,
    match_id: i32,
    scheduled_utc: DateTime<Utc>,
) -> BotResult<()> {
    sqlx::query(
        "UPDATE matches
         SET scheduled_time = $1,
             status = CASE WHEN status = 'pending' THEN 'scheduled' ELSE status END,
             base_reminder_sent = FALSE,
             bases_dispatched_at = NULL
         WHERE id = $2",
    )
    .bind(scheduled_utc)
    .bind(match_id)
    .execute(pool)
    .await?;
    Ok(())
}
