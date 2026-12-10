use sqlx::PgPool;

use crate::error::BotResult;

#[derive(Debug, sqlx::FromRow)]
pub struct DistrictTeamStatRow {
    pub team_name: String,
    pub avg_stars: f64,
    pub avg_percent: f64,
    pub match_count: i64,
}

pub async fn district_team_leaderboard(
    pool: &PgPool,
    tournament_id: i32,
    district: i32,
) -> BotResult<Vec<DistrictTeamStatRow>> {
    sqlx::query_as::<_, DistrictTeamStatRow>(
        "SELECT t.name AS team_name,
                AVG(ds.current_stars)::float8 AS avg_stars,
                AVG(ds.current_percent)::float8 AS avg_percent,
                COUNT(*) AS match_count
         FROM district_scores ds
         JOIN matches m ON ds.match_id = m.id
         JOIN teams t ON ds.team_id = t.id
         WHERE m.tournament_id = $1
           AND m.status = 'completed'
           AND ds.district = $2
           AND ds.is_completed = TRUE
           AND NOT (ds.current_stars = 0 AND ds.current_percent = 0)
         GROUP BY t.id, t.name
         ORDER BY avg_stars DESC, avg_percent DESC",
    )
    .bind(tournament_id)
    .bind(district)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

#[derive(Debug, sqlx::FromRow)]
pub struct DistrictLogRow {
    pub match_id: i32,
    pub team_name: String,
    pub current_stars: i32,
    pub current_percent: i32,
}

pub async fn district_score_log(
    pool: &PgPool,
    tournament_id: i32,
    district: i32,
) -> BotResult<Vec<DistrictLogRow>> {
    sqlx::query_as::<_, DistrictLogRow>(
        "SELECT m.id AS match_id, t.name AS team_name, ds.current_stars, ds.current_percent
         FROM district_scores ds
         JOIN matches m ON ds.match_id = m.id
         JOIN teams t ON ds.team_id = t.id
         WHERE m.tournament_id = $1
           AND m.status = 'completed'
           AND ds.district = $2
           AND ds.is_completed = TRUE
           AND NOT (ds.current_stars = 0 AND ds.current_percent = 0)
         ORDER BY m.id DESC",
    )
    .bind(tournament_id)
    .bind(district)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

#[derive(Debug, sqlx::FromRow)]
pub struct DistrictPlayerStatRow {
    pub player_id: i64,
    pub avg_stars: f64,
    pub avg_percent: f64,
    pub match_count: i64,
}

pub async fn district_player_leaderboard(
    pool: &PgPool,
    tournament_id: i32,
    district: i32,
) -> BotResult<Vec<DistrictPlayerStatRow>> {
    sqlx::query_as::<_, DistrictPlayerStatRow>(
        "SELECT pds.player_id,
                AVG(pds.final_stars)::float8 AS avg_stars,
                AVG(pds.final_percent)::float8 AS avg_percent,
                COUNT(*) AS match_count
         FROM player_district_stats pds
         JOIN matches m ON pds.match_id = m.id
         WHERE m.tournament_id = $1
           AND m.status = 'completed'
           AND pds.district = $2
           AND pds.completed = TRUE
           AND NOT (pds.final_stars = 0 AND pds.final_percent = 0)
         GROUP BY pds.player_id
         ORDER BY avg_stars DESC, avg_percent DESC",
    )
    .bind(tournament_id)
    .bind(district)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

#[derive(Debug, sqlx::FromRow)]
pub struct DistrictAvgRow {
    pub district: i32,
    pub avg_stars: f64,
    pub avg_percent: f64,
    pub attempts: i64,
}

pub async fn tournament_district_averages(
    pool: &PgPool,
    tournament_id: i32,
) -> BotResult<Vec<DistrictAvgRow>> {
    sqlx::query_as::<_, DistrictAvgRow>(
        "SELECT ds.district,
                AVG(ds.current_stars)::float8 AS avg_stars,
                AVG(ds.current_percent)::float8 AS avg_percent,
                COUNT(*) AS attempts
         FROM district_scores ds
         JOIN matches m ON ds.match_id = m.id
         WHERE m.tournament_id = $1
           AND m.status = 'completed'
           AND ds.is_completed = TRUE
           AND NOT (ds.current_stars = 0 AND ds.current_percent = 0)
         GROUP BY ds.district
         ORDER BY ds.district ASC",
    )
    .bind(tournament_id)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

#[derive(Debug, sqlx::FromRow)]
pub struct PlayerTournamentAggregateRow {
    pub id: i32,
    pub name: String,
    pub initials: String,
    pub status: String,
    pub tournament_type: String,
    pub matches: i64,
    pub attacks: i64,
    pub avg_stars: f64,
    pub avg_percent: f64,
    pub three_stars: i64,
}

pub async fn global_player_tournaments(
    pool: &PgPool,
    player_id: i64,
) -> BotResult<Vec<PlayerTournamentAggregateRow>> {
    sqlx::query_as::<_, PlayerTournamentAggregateRow>(
        "SELECT t.id, t.name, t.initials, t.status, t.tournament_type,
                COUNT(DISTINCT m.id) AS matches,
                COUNT(a.id) AS attacks,
                COALESCE(AVG(a.stars_after), 0)::float8 AS avg_stars,
                COALESCE(AVG(a.percent_after), 0)::float8 AS avg_percent,
                COALESCE(SUM(CASE WHEN a.stars_after = 3 THEN 1 ELSE 0 END), 0) AS three_stars
         FROM attacks a
         JOIN matches m ON a.match_id = m.id
         JOIN tournaments t ON m.tournament_id = t.id
         WHERE a.attacker_id = $1
           AND a.is_voided = FALSE
           AND m.status = 'completed'
           AND t.is_deleted = FALSE
         GROUP BY t.id, t.name, t.initials, t.status, t.tournament_type, t.created_at
         ORDER BY t.created_at ASC",
    )
    .bind(player_id)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

#[allow(dead_code)]
#[derive(Debug, sqlx::FromRow)]
pub struct TeamTournamentAggregateRow {
    pub team_id: i32,
    pub team_name: String,
    pub tournament_id: i32,
    pub tournament_name: String,
    pub initials: String,
    pub status: String,
    pub tournament_type: String,
    pub matches: i64,
    pub avg_stars: f64,
    pub avg_percent: f64,
    pub three_stars: i64,
}

/// Batched cross-tournament team stats in a single SQL query (replaces Python N+1 loop!).
pub async fn global_team_tournaments(
    pool: &PgPool,
    team_name: &str,
) -> BotResult<Vec<TeamTournamentAggregateRow>> {
    sqlx::query_as::<_, TeamTournamentAggregateRow>(
        "SELECT te.id AS team_id,
                te.name AS team_name,
                t.id AS tournament_id,
                t.name AS tournament_name,
                t.initials,
                t.status,
                t.tournament_type,
                COUNT(DISTINCT m.id) FILTER (WHERE m.id IS NOT NULL) AS matches,
                COALESCE(AVG(ds.current_stars), 0)::float8 AS avg_stars,
                COALESCE(AVG(ds.current_percent), 0)::float8 AS avg_percent,
                COALESCE(SUM(CASE WHEN ds.current_stars = 3 THEN 1 ELSE 0 END), 0) AS three_stars
         FROM teams te
         JOIN tournaments t ON te.tournament_id = t.id
         LEFT JOIN district_scores ds
                ON ds.team_id = te.id
               AND ds.is_completed = TRUE
               AND NOT (ds.current_stars = 0 AND ds.current_percent = 0)
         LEFT JOIN matches m
                ON m.id = ds.match_id
               AND m.status = 'completed'
         WHERE LOWER(te.name) = LOWER($1)
           AND t.is_deleted = FALSE
         GROUP BY te.id, te.name, t.id, t.name, t.initials, t.status, t.tournament_type, t.created_at
         ORDER BY t.created_at ASC",
    )
    .bind(team_name.trim())
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

#[derive(Debug, sqlx::FromRow)]
pub struct GlobalDistrictBreakdownRow {
    pub district: i32,
    pub avg_stars: f64,
    pub avg_percent: f64,
    pub attempts: i64,
}

pub async fn global_player_districts(
    pool: &PgPool,
    player_id: i64,
    tournament_id: i32,
) -> BotResult<Vec<GlobalDistrictBreakdownRow>> {
    sqlx::query_as::<_, GlobalDistrictBreakdownRow>(
        "SELECT pds.district,
                AVG(pds.final_stars)::float8 AS avg_stars,
                AVG(pds.final_percent)::float8 AS avg_percent,
                COUNT(*) AS attempts
         FROM player_district_stats pds
         JOIN matches m ON pds.match_id = m.id
         WHERE pds.player_id = $1
           AND m.tournament_id = $2
           AND m.status = 'completed'
           AND pds.completed = TRUE
           AND NOT (pds.final_stars = 0 AND pds.final_percent = 0)
         GROUP BY pds.district
         ORDER BY pds.district ASC",
    )
    .bind(player_id)
    .bind(tournament_id)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

pub async fn global_team_districts(
    pool: &PgPool,
    team_id: i32,
    tournament_id: i32,
) -> BotResult<Vec<GlobalDistrictBreakdownRow>> {
    sqlx::query_as::<_, GlobalDistrictBreakdownRow>(
        "SELECT ds.district,
                AVG(ds.current_stars)::float8 AS avg_stars,
                AVG(ds.current_percent)::float8 AS avg_percent,
                COUNT(*) AS attempts
         FROM district_scores ds
         JOIN matches m ON ds.match_id = m.id
         WHERE ds.team_id = $1
           AND m.tournament_id = $2
           AND m.status = 'completed'
           AND ds.is_completed = TRUE
           AND NOT (ds.current_stars = 0 AND ds.current_percent = 0)
         GROUP BY ds.district
         ORDER BY ds.district ASC",
    )
    .bind(team_id)
    .bind(tournament_id)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}
