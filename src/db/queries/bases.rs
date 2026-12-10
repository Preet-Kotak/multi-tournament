use std::collections::{HashMap, HashSet};

use chrono::Utc;
use sqlx::PgPool;

use crate::db::models::{BaseRow, MatchRow, TeamBaseVaultRow, TournamentSettings};
use crate::domain::schedule::determine_first_attacker;
use crate::error::{BotError, BotResult};

pub struct BaseSaveOutcome {
    pub submitted_active_count: usize,
    pub total_active_count: usize,
    pub missing_districts: Vec<i32>,
    pub screenshot_missing_districts: Vec<i32>,
    pub team_completed_now: bool,
    pub first_attacker_team_id: Option<i32>,
}

/// Upsert a base submission, recalculate whether the team completed all active districts,
/// and automatically update `first_attacker_team_id` if configured (`late_base_submitter`).
#[allow(clippy::too_many_arguments)]
pub async fn save_base_and_recompute_order(
    pool: &PgPool,
    match_row: &MatchRow,
    settings: &TournamentSettings,
    team_id: i32,
    district: i32,
    link: &str,
    screenshot_url: &str,
    submitted_by: i64,
    active_districts: &[i32],
) -> BotResult<BaseSaveOutcome> {
    let mut tx = pool.begin().await?;

    sqlx::query(
        "INSERT INTO bases (team_id, match_id, district, link, screenshot_url, submitted_by, tournament_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (team_id, match_id, district)
         DO UPDATE SET link = $4, screenshot_url = $5, submitted_by = $6, updated_at = NOW()",
    )
    .bind(team_id)
    .bind(match_row.id)
    .bind(district)
    .bind(link)
    .bind(screenshot_url)
    .bind(submitted_by)
    .bind(match_row.tournament_id)
    .execute(&mut *tx)
    .await?;

    let rows: Vec<(i32, String)> = sqlx::query_as(
        "SELECT district, screenshot_url FROM bases WHERE team_id = $1 AND match_id = $2",
    )
    .bind(team_id)
    .bind(match_row.id)
    .fetch_all(&mut *tx)
    .await?;

    let map: HashMap<i32, String> = rows.into_iter().collect();
    let missing_districts: Vec<i32> = active_districts
        .iter()
        .copied()
        .filter(|d| !map.contains_key(d))
        .collect();
    let screenshot_missing_districts: Vec<i32> = active_districts
        .iter()
        .copied()
        .filter(|d| map.get(d).is_none_or(|url| url.trim().is_empty()))
        .collect();

    let submitted_active_count = active_districts
        .len()
        .saturating_sub(missing_districts.len());
    let all_links_present = missing_districts.is_empty() && !active_districts.is_empty();
    let all_screenshots_present =
        screenshot_missing_districts.is_empty() && !active_districts.is_empty();
    let all_done = all_links_present && all_screenshots_present;

    let _ = settings;

    let mut t1_comp = match_row.team1_bases_completed_at;
    let mut t2_comp = match_row.team2_bases_completed_at;

    let mut team_completed_now = false;
    if all_done {
        let now = Utc::now();
        team_completed_now = true;
        if team_id == match_row.team1_id {
            t1_comp = Some(now);
            sqlx::query("UPDATE matches SET team1_bases_completed_at = $1 WHERE id = $2")
                .bind(now)
                .bind(match_row.id)
                .execute(&mut *tx)
                .await?;
        } else if team_id == match_row.team2_id {
            t2_comp = Some(now);
            sqlx::query("UPDATE matches SET team2_bases_completed_at = $1 WHERE id = $2")
                .bind(now)
                .bind(match_row.id)
                .execute(&mut *tx)
                .await?;
        }
    }

    let first_attacker_team_id = if settings.first_attacker_rule == "late_base_submitter"
        && t1_comp.is_some()
        && t2_comp.is_some()
    {
        let first_id =
            determine_first_attacker(match_row.team1_id, t1_comp, match_row.team2_id, t2_comp);
        if let Some(fid) = first_id {
            sqlx::query("UPDATE matches SET first_attacker_team_id = $1 WHERE id = $2")
                .bind(fid)
                .bind(match_row.id)
                .execute(&mut *tx)
                .await?;
        }
        first_id
    } else {
        match_row.first_attacker_team_id
    };

    tx.commit().await?;

    Ok(BaseSaveOutcome {
        submitted_active_count,
        total_active_count: active_districts.len(),
        missing_districts,
        screenshot_missing_districts,
        team_completed_now,
        first_attacker_team_id,
    })
}

pub async fn get_bases_for_team_match(
    pool: &PgPool,
    team_id: i32,
    match_id: i32,
) -> BotResult<Vec<BaseRow>> {
    sqlx::query_as::<_, BaseRow>(
        "SELECT * FROM bases WHERE team_id = $1 AND match_id = $2 ORDER BY district ASC",
    )
    .bind(team_id)
    .bind(match_id)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

/// Save/update a reusable base in a team's base vault (Item #6).
#[allow(clippy::too_many_arguments)]
pub async fn upsert_vault_base(
    pool: &PgPool,
    team_id: i32,
    tournament_id: i32,
    district: i32,
    label: &str,
    link: &str,
    screenshot_url: &str,
    created_by: i64,
) -> BotResult<TeamBaseVaultRow> {
    let slot = label.trim();
    if slot.is_empty() {
        return Err(BotError::Validation("Vault label cannot be empty.".into()));
    }
    sqlx::query_as::<_, TeamBaseVaultRow>(
        "INSERT INTO team_base_vault (team_id, tournament_id, district, label, link, screenshot_url, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (team_id, district, label)
         DO UPDATE SET link = $5, screenshot_url = $6, created_by = $7, created_at = NOW()
         RETURNING *",
    )
    .bind(team_id)
    .bind(tournament_id)
    .bind(district)
    .bind(slot)
    .bind(link)
    .bind(screenshot_url)
    .bind(created_by)
    .fetch_one(pool)
    .await
    .map_err(Into::into)
}

/// Fetch a vault base by team, district, and optional label (latest if omitted).
pub async fn get_vault_base(
    pool: &PgPool,
    team_id: i32,
    district: i32,
    label: Option<&str>,
) -> BotResult<Option<TeamBaseVaultRow>> {
    if let Some(slot) = label.map(str::trim).filter(|s| !s.is_empty()) {
        sqlx::query_as::<_, TeamBaseVaultRow>(
            "SELECT * FROM team_base_vault
             WHERE team_id = $1 AND district = $2 AND LOWER(label) = LOWER($3)
             LIMIT 1",
        )
        .bind(team_id)
        .bind(district)
        .bind(slot)
        .fetch_optional(pool)
        .await
        .map_err(Into::into)
    } else {
        sqlx::query_as::<_, TeamBaseVaultRow>(
            "SELECT * FROM team_base_vault
             WHERE team_id = $1 AND district = $2
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(team_id)
        .bind(district)
        .fetch_optional(pool)
        .await
        .map_err(Into::into)
    }
}

/// Mark a vault base as last used in a match (for base reuse enforcement / audit).
pub async fn mark_vault_base_used(pool: &PgPool, vault_id: i32, match_id: i32) -> BotResult<()> {
    sqlx::query("UPDATE team_base_vault SET last_used_match_id = $1 WHERE id = $2")
        .bind(match_id)
        .bind(vault_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Check if a team has already submitted an identical base link in another match in the tournament.
pub async fn has_used_link_before(
    pool: &PgPool,
    team_id: i32,
    current_match_id: i32,
    link: &str,
) -> BotResult<Option<i32>> {
    sqlx::query_scalar(
        "SELECT match_id FROM bases
         WHERE team_id = $1 AND match_id <> $2 AND link = $3
         LIMIT 1",
    )
    .bind(team_id)
    .bind(current_match_id)
    .bind(link.trim())
    .fetch_optional(pool)
    .await
    .map_err(Into::into)
}

/// List all vault bases for a team, optionally scoped to one district.
pub async fn list_team_vault_bases(
    pool: &PgPool,
    team_id: i32,
    district: Option<i32>,
) -> BotResult<Vec<TeamBaseVaultRow>> {
    sqlx::query_as::<_, TeamBaseVaultRow>(
        "SELECT * FROM team_base_vault
         WHERE team_id = $1 AND ($2::int IS NULL OR district = $2)
         ORDER BY district ASC, label ASC",
    )
    .bind(team_id)
    .bind(district)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

/// Autocomplete vault slot labels for a team.
pub async fn autocomplete_vault_slots(
    pool: &PgPool,
    team_id: i32,
    district: Option<i32>,
    query: &str,
) -> Vec<(String, String)> {
    let q = query.trim().to_lowercase();
    let rows = list_team_vault_bases(pool, team_id, district)
        .await
        .unwrap_or_default();
    rows.into_iter()
        .filter_map(|v| {
            let label = format!("{} (D{})", v.label, v.district);
            if q.is_empty() || label.to_lowercase().contains(&q) {
                Some((label.chars().take(100).collect(), v.label))
            } else {
                None
            }
        })
        .take(25)
        .collect()
}

/// Batch fetch submitted district sets for multiple matches in a single query (zero N+1 queries!).
pub async fn get_submitted_districts_for_matches(
    pool: &PgPool,
    match_ids: &[i32],
) -> BotResult<HashMap<(i32, i32), HashSet<i32>>> {
    if match_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(i32, i32, i32)> =
        sqlx::query_as("SELECT match_id, team_id, district FROM bases WHERE match_id = ANY($1)")
            .bind(match_ids)
            .fetch_all(pool)
            .await?;

    let mut map: HashMap<(i32, i32), HashSet<i32>> = HashMap::new();
    for (mid, tid, dist) in rows {
        map.entry((mid, tid)).or_default().insert(dist);
    }
    Ok(map)
}
