use std::collections::HashMap;

use sqlx::PgPool;

use crate::db::models::{QualifierScoreRow, QualifierSessionRow, TournamentSettings};
use crate::domain::qualifiers::{
    QualificationResult, QualifierTrack, TrackAggregate, compute_dual_track_qualification,
};
use crate::error::BotResult;

pub async fn upsert_qualifier_scores(
    pool: &PgPool,
    tournament_id: i32,
    team_id: i32,
    track: QualifierTrack,
    scores: &HashMap<i32, (i32, i32)>,
    submitted_by: i64,
) -> BotResult<()> {
    let mut tx = pool.begin().await?;
    for (&district, &(stars, percent)) in scores {
        sqlx::query(
            "INSERT INTO qualifier_scores
                 (team_id, tournament_id, qualifier_type, district, stars, percent, submitted_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (team_id, qualifier_type, district)
             DO UPDATE SET stars = $5, percent = $6, submitted_by = $7, submitted_at = NOW()",
        )
        .bind(team_id)
        .bind(tournament_id)
        .bind(track.as_str())
        .bind(district)
        .bind(stars)
        .bind(percent)
        .bind(submitted_by)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn get_team_qualifier_scores(
    pool: &PgPool,
    tournament_id: i32,
    team_id: i32,
    track: QualifierTrack,
) -> BotResult<Vec<QualifierScoreRow>> {
    sqlx::query_as::<_, QualifierScoreRow>(
        "SELECT * FROM qualifier_scores
         WHERE tournament_id = $1 AND team_id = $2 AND qualifier_type = $3
         ORDER BY district ASC",
    )
    .bind(tournament_id)
    .bind(team_id)
    .bind(track.as_str())
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

#[derive(sqlx::FromRow)]
struct RawTrackRow {
    team_id: i32,
    team_name: String,
    qualifier_type: String,
    total_stars: i64,
    total_percent: i64,
    districts_submitted: i64,
}

pub async fn compute_tournament_qualification(
    pool: &PgPool,
    tournament_id: i32,
    settings: &TournamentSettings,
    is_defensive: bool,
) -> BotResult<QualificationResult> {
    let rows = sqlx::query_as::<_, RawTrackRow>(
        "SELECT t.id AS team_id,
                t.name AS team_name,
                qs.qualifier_type,
                COALESCE(SUM(qs.stars), 0) AS total_stars,
                COALESCE(SUM(qs.percent), 0) AS total_percent,
                COUNT(*) AS districts_submitted
         FROM qualifier_scores qs
         JOIN teams t ON t.id = qs.team_id
         WHERE qs.tournament_id = $1
         GROUP BY t.id, t.name, qs.qualifier_type",
    )
    .bind(tournament_id)
    .fetch_all(pool)
    .await?;

    let exp_atk = if is_defensive {
        settings.attacking_qualifier_districts.len() as i32
    } else {
        settings.qualifier_districts.len() as i32
    };
    let exp_def = settings.defending_qualifier_districts.len() as i32;

    let mut atk = Vec::new();
    let mut def = Vec::new();
    for r in rows {
        let track = QualifierTrack::parse(&r.qualifier_type);
        let agg = TrackAggregate {
            team_id: r.team_id,
            team_name: r.team_name,
            total_stars: r.total_stars as i32,
            total_percent: r.total_percent as i32,
            districts_submitted: r.districts_submitted as i32,
            expected_districts: if track == QualifierTrack::Attacking {
                exp_atk
            } else {
                exp_def
            },
        };
        match track {
            QualifierTrack::Attacking => atk.push(agg),
            QualifierTrack::Defending => def.push(agg),
        }
    }

    let ties: Vec<(i32, String)> = sqlx::query_as(
        "SELECT team_id, keep_track FROM qualifier_tie_resolutions WHERE tournament_id = $1",
    )
    .bind(tournament_id)
    .fetch_all(pool)
    .await?;

    let tie_map: HashMap<i32, QualifierTrack> = ties
        .into_iter()
        .map(|(tid, k)| (tid, QualifierTrack::parse(&k)))
        .collect();

    let (atk_slots, def_slots) = if is_defensive {
        (
            settings.attacking_qualifier_slots.max(0) as usize,
            settings.defending_qualifier_slots.max(0) as usize,
        )
    } else {
        (settings.qualified_team_count.max(1) as usize, 0usize)
    };

    Ok(compute_dual_track_qualification(
        atk, def, &tie_map, atk_slots, def_slots,
    ))
}

pub async fn get_or_create_session(
    pool: &PgPool,
    tournament_id: i32,
    team_id: i32,
    track: QualifierTrack,
) -> BotResult<Option<QualifierSessionRow>> {
    sqlx::query_as::<_, QualifierSessionRow>(
        "SELECT * FROM qualifier_sessions
         WHERE tournament_id = $1 AND team_id = $2 AND qualifier_type = $3",
    )
    .bind(tournament_id)
    .bind(team_id)
    .bind(track.as_str())
    .fetch_optional(pool)
    .await
    .map_err(Into::into)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct QualifierQueueRow {
    pub id: i32,
    pub team_id: i32,
    pub team_name: String,
    pub qualifier_type: String,
    pub status: String,
    pub scheduled_time: Option<chrono::DateTime<chrono::Utc>>,
    pub admin_id: Option<i64>,
    pub clan_name: Option<String>,
    pub clan_tag: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// List waiting/ready/in-progress qualifier sessions sorted oldest-first (Item #16).
pub async fn list_qualifier_queue(
    pool: &PgPool,
    tournament_id: i32,
) -> BotResult<Vec<QualifierQueueRow>> {
    sqlx::query_as::<_, QualifierQueueRow>(
        "SELECT qs.id, qs.team_id, t.name AS team_name, qs.qualifier_type, qs.status,
                qs.scheduled_time, qs.admin_id, qs.clan_name, qs.clan_tag, qs.created_at
         FROM qualifier_sessions qs
         JOIN teams t ON t.id = qs.team_id
         WHERE qs.tournament_id = $1
           AND qs.status IN ('ready', 'phase1_active', 'phase2_active')
         ORDER BY CASE qs.status
             WHEN 'phase1_active' THEN 1
             WHEN 'phase2_active' THEN 1
             ELSE 2
         END ASC, qs.scheduled_time ASC NULLS LAST, qs.created_at ASC, qs.id ASC",
    )
    .bind(tournament_id)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

pub async fn claim_qualifier_session(
    pool: &PgPool,
    session_id: i32,
    admin_id: i64,
) -> BotResult<Option<QualifierQueueRow>> {
    sqlx::query("UPDATE qualifier_sessions SET admin_id = $1 WHERE id = $2")
        .bind(admin_id)
        .bind(session_id)
        .execute(pool)
        .await?;

    sqlx::query_as::<_, QualifierQueueRow>(
        "SELECT qs.id, qs.team_id, t.name AS team_name, qs.qualifier_type, qs.status,
                qs.scheduled_time, qs.admin_id, qs.clan_name, qs.clan_tag, qs.created_at
         FROM qualifier_sessions qs
         JOIN teams t ON t.id = qs.team_id
         WHERE qs.id = $1",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await
    .map_err(Into::into)
}
