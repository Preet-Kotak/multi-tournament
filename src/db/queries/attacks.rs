use std::collections::{HashMap, HashSet};

use chrono::{Duration, Utc};
use sqlx::PgPool;

use crate::db::models::{AttackRow, DistrictScoreRow, MatchPenalty, MatchRow, TournamentSettings};
use crate::db::queries::matches::{effective_district_order, get_active_districts_for_match};
use crate::domain::scoring::{
    apply_disconnect_cap, counts_toward_hit_limit, validate_attack_values,
};
use crate::error::{BotError, BotResult};

#[derive(Debug, Clone)]
pub struct HitInput {
    pub attacker_id: i64,
    pub stars_after: i32,
    pub percent_after: i32,
    pub is_disconnect_retry: bool,
    pub is_voided: bool,
}

pub struct LoggedHitResult {
    pub attack_num: i32,
    pub effective_stars: i32,
    pub effective_percent: i32,
    pub was_disconnect_capped: bool,
    pub counts_toward_limit: bool,
    pub attacker_used_hits: i64,
    pub district_completed: bool,
}

/// Get counted hits per player across both teams in a match (1 query, zero N+1).
pub async fn get_all_player_hit_counts_in_match(
    pool: &PgPool,
    match_id: i32,
) -> BotResult<Vec<(i32, i64, i64, i64)>> {
    // Returns (team_id, player_id, counted_hits, exempt_hits)
    let rows: Vec<(i32, i64, i64, i64)> = sqlx::query_as(
        "SELECT team_id,
                attacker_id,
                COUNT(*) FILTER (WHERE counts_toward_limit = TRUE AND is_voided = FALSE) AS counted_hits,
                COUNT(*) FILTER (WHERE counts_toward_limit = FALSE AND is_voided = FALSE) AS exempt_hits
         FROM attacks
         WHERE match_id = $1
         GROUP BY team_id, attacker_id
         ORDER BY team_id, counted_hits DESC",
    )
    .bind(match_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Log the next sequential hit (1, 2, or 3 on Peak) for a district, enforcing hit limits & disconnect rules.
pub async fn log_single_hit(
    pool: &PgPool,
    match_row: &MatchRow,
    settings: &TournamentSettings,
    team_id: i32,
    district: i32,
    input: HitInput,
    reporter_id: i64,
) -> BotResult<LoggedHitResult> {
    let max_hits = settings.expected_hits_for_district(district);

    let mut tx = pool.begin().await?;

    let existing = sqlx::query_as::<_, AttackRow>(
        "SELECT * FROM attacks
         WHERE match_id = $1 AND team_id = $2 AND district = $3
         ORDER BY attack_num ASC",
    )
    .bind(match_row.id)
    .bind(team_id)
    .bind(district)
    .fetch_all(&mut *tx)
    .await?;

    let next_num = existing.len() as i32 + 1;
    if next_num > max_hits {
        return Err(BotError::Validation(format!(
            "District already has all {max_hits} hits logged. Use `/attack edit` to adjust."
        )));
    }

    let (stars_before, percent_before) = existing
        .last()
        .map(|a| (a.stars_after, a.percent_after))
        .unwrap_or((0, 0));

    if stars_before == 3 && !input.is_voided {
        return Err(BotError::Validation(
            "This district is already 3-starred (100%). No further hits needed.".into(),
        ));
    }

    let (eff_stars, eff_pct, was_capped) = if input.is_disconnect_retry {
        apply_disconnect_cap(
            input.stars_after,
            input.percent_after,
            settings.disconnect_star_cap,
        )
    } else {
        (input.stars_after, input.percent_after, false)
    };

    validate_attack_values(stars_before, percent_before, eff_stars, eff_pct)
        .map_err(BotError::Validation)?;

    let counts_limit = !input.is_voided
        && counts_toward_hit_limit(
            district,
            next_num,
            settings.peak_hits,
            settings.peak_last_hit_exempt,
        );

    let prior_player_hits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM attacks
         WHERE match_id = $1 AND team_id = $2 AND attacker_id = $3
           AND counts_toward_limit = TRUE AND is_voided = FALSE",
    )
    .bind(match_row.id)
    .bind(team_id)
    .bind(input.attacker_id)
    .fetch_one(&mut *tx)
    .await?;

    if counts_limit
        && let Some(limit) = settings.max_hits_per_player
        && prior_player_hits >= limit as i64
    {
        return Err(BotError::Validation(format!(
            "<@{}> has already used **{prior_player_hits}/{limit}** counted hits in Match #{}. Extra attacks do not count toward score (pass `void_extra_hit: true` only to record an uncounted violation).",
            input.attacker_id, match_row.id
        )));
    }

    sqlx::query(
        "INSERT INTO attacks
             (match_id, team_id, district, attack_num, attacker_id,
              stars_before, percent_before, stars_after, percent_after,
              counts_toward_limit, is_disconnect_retry, is_voided, tournament_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
    )
    .bind(match_row.id)
    .bind(team_id)
    .bind(district)
    .bind(next_num)
    .bind(input.attacker_id)
    .bind(stars_before)
    .bind(percent_before)
    .bind(eff_stars)
    .bind(eff_pct)
    .bind(counts_limit)
    .bind(input.is_disconnect_retry)
    .bind(input.is_voided)
    .bind(match_row.tournament_id)
    .execute(&mut *tx)
    .await?;

    if input.is_disconnect_retry {
        sqlx::query(
            "INSERT INTO match_penalties
                 (match_id, team_id, tournament_id, district, player_id, reason,
                  penalty_thousandths, notes, reported_by, issued_by)
             VALUES ($1, $2, $3, $4, $5, 'disconnect', $6, $7, $8, $8)",
        )
        .bind(match_row.id)
        .bind(team_id)
        .bind(match_row.tournament_id)
        .bind(district)
        .bind(input.attacker_id)
        .bind(settings.disconnect_penalty_thousandths)
        .bind(format!(
            "Disconnect retry on hit #{next_num} (capped at {}⭐)",
            settings.disconnect_star_cap
        ))
        .bind(reporter_id)
        .execute(&mut *tx)
        .await?;
    }

    let district_completed =
        recompute_district_and_player_stats(&mut tx, match_row, settings, team_id, district)
            .await?;

    let new_used = if counts_limit {
        prior_player_hits + 1
    } else {
        prior_player_hits
    };

    // Auto-advance declared/default next district when a district finishes.
    if district_completed {
        let completed_dists: Vec<i32> = sqlx::query_scalar(
            "SELECT district FROM district_scores
             WHERE match_id = $1 AND team_id = $2 AND is_completed = TRUE",
        )
        .bind(match_row.id)
        .bind(team_id)
        .fetch_all(&mut *tx)
        .await?;
        let comp_set: HashSet<i32> = completed_dists.into_iter().collect();

        let cur_next = if team_id == match_row.team1_id {
            match_row.team1_next_district
        } else {
            match_row.team2_next_district
        };

        let need_fallback = cur_next.is_none_or(|d| d == district || comp_set.contains(&d));
        if need_fallback
            && let Ok((active, _)) =
                get_active_districts_for_match(pool, match_row.id, settings).await
        {
            let order = effective_district_order(match_row, settings, &active);
            let next_d = order.into_iter().find(|d| !comp_set.contains(d));
            let col = if team_id == match_row.team1_id {
                "team1_next_district"
            } else {
                "team2_next_district"
            };
            let sql = format!("UPDATE matches SET {col} = $1 WHERE id = $2");
            sqlx::query(&sql)
                .bind(next_d)
                .bind(match_row.id)
                .execute(&mut *tx)
                .await?;
        }
    }

    // Optional automatic prep timer chaining (Item #12)
    if settings.auto_prep_timers && !input.is_voided {
        if district_completed {
            sqlx::query(
                "UPDATE match_timers SET completed = TRUE
                 WHERE match_id = $1 AND timer_kind IN ('fc_prep', 'next_hit_prep') AND completed = FALSE",
            )
            .bind(match_row.id)
            .execute(&mut *tx)
            .await?;
        } else if next_num == 1 {
            sqlx::query(
                "UPDATE match_timers SET completed = TRUE
                 WHERE match_id = $1 AND timer_kind = 'fc_prep' AND completed = FALSE",
            )
            .bind(match_row.id)
            .execute(&mut *tx)
            .await?;

            if let Some(ch_id) = match_row.match_channel_id {
                let now = Utc::now();
                let mins = settings.next_hit_prep_minutes.max(1);
                let expires = now + Duration::minutes(mins as i64);
                sqlx::query(
                    "INSERT INTO match_timers
                         (tournament_id, match_id, timer_kind, channel_id, duration_seconds, started_at, expires_at)
                     VALUES ($1, $2, 'next_hit_prep', $3, $4, $5, $6)",
                )
                .bind(match_row.tournament_id)
                .bind(match_row.id)
                .bind(ch_id)
                .bind(mins * 60)
                .bind(now)
                .bind(expires)
                .execute(&mut *tx)
                .await?;
            }
        }
    }

    tx.commit().await?;

    Ok(LoggedHitResult {
        attack_num: next_num,
        effective_stars: eff_stars,
        effective_percent: eff_pct,
        was_disconnect_capped: was_capped,
        counts_toward_limit: counts_limit,
        attacker_used_hits: new_used,
        district_completed,
    })
}

/// Undo (delete) the latest hit on a district and cleanly recompute scores + player stats.
pub async fn undo_last_hit(
    pool: &PgPool,
    match_row: &MatchRow,
    settings: &TournamentSettings,
    team_id: i32,
    district: i32,
) -> BotResult<AttackRow> {
    let mut tx = pool.begin().await?;

    let last = sqlx::query_as::<_, AttackRow>(
        "SELECT * FROM attacks
         WHERE match_id = $1 AND team_id = $2 AND district = $3
         ORDER BY attack_num DESC
         LIMIT 1",
    )
    .bind(match_row.id)
    .bind(team_id)
    .bind(district)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| BotError::Validation("No hits logged for that district yet.".into()))?;

    sqlx::query("DELETE FROM attacks WHERE id = $1")
        .bind(last.id)
        .execute(&mut *tx)
        .await?;

    recompute_district_and_player_stats(&mut tx, match_row, settings, team_id, district).await?;

    tx.commit().await?;
    Ok(last)
}

/// Recompute `district_scores` and `player_district_stats` deterministically from `attacks`.
pub async fn recompute_district_and_player_stats(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    match_row: &MatchRow,
    settings: &TournamentSettings,
    team_id: i32,
    district: i32,
) -> BotResult<bool> {
    let attacks = sqlx::query_as::<_, AttackRow>(
        "SELECT * FROM attacks
         WHERE match_id = $1 AND team_id = $2 AND district = $3 AND is_voided = FALSE
         ORDER BY attack_num ASC",
    )
    .bind(match_row.id)
    .bind(team_id)
    .bind(district)
    .fetch_all(&mut **tx)
    .await?;

    let max_hits = settings.expected_hits_for_district(district);
    let hits_done = attacks.len() as i32;
    let (final_stars, final_pct) = attacks
        .last()
        .map(|a| (a.stars_after, a.percent_after))
        .unwrap_or((0, 0));
    let any_disconnect_cap = attacks.iter().any(|a| a.is_disconnect_retry);
    let is_completed = hits_done >= max_hits || final_stars == 3;
    let a1_done = hits_done >= 1;
    let a2_done = is_completed;

    sqlx::query(
        "INSERT INTO district_scores
             (match_id, team_id, district, current_stars, current_percent,
              attack1_done, attack2_done, hits_done, is_completed, disconnect_capped, tournament_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
         ON CONFLICT (match_id, team_id, district)
         DO UPDATE SET current_stars = $4,
                       current_percent = $5,
                       attack1_done = $6,
                       attack2_done = $7,
                       hits_done = $8,
                       is_completed = $9,
                       disconnect_capped = $10",
    )
    .bind(match_row.id)
    .bind(team_id)
    .bind(district)
    .bind(final_stars)
    .bind(final_pct)
    .bind(a1_done)
    .bind(a2_done)
    .bind(hits_done)
    .bind(is_completed)
    .bind(any_disconnect_cap)
    .bind(match_row.tournament_id)
    .execute(&mut **tx)
    .await?;

    // Clear existing player_district_stats for any player involved on this district,
    // then insert only if the same player completed all logged hits on a completed district.
    let all_attackers: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT attacker_id FROM attacks
         WHERE match_id = $1 AND team_id = $2 AND district = $3",
    )
    .bind(match_row.id)
    .bind(team_id)
    .bind(district)
    .fetch_all(&mut **tx)
    .await?;

    if !all_attackers.is_empty() {
        sqlx::query(
            "DELETE FROM player_district_stats
             WHERE match_id = $1 AND district = $2 AND player_id = ANY($3)",
        )
        .bind(match_row.id)
        .bind(district)
        .bind(&all_attackers)
        .execute(&mut **tx)
        .await?;
    }

    if is_completed && !attacks.is_empty() {
        let first_player = attacks[0].attacker_id;
        let same_player = attacks.iter().all(|a| a.attacker_id == first_player);
        if same_player {
            sqlx::query(
                "INSERT INTO player_district_stats
                     (player_id, match_id, district, completed, final_stars, final_percent, tournament_id)
                 VALUES ($1, $2, $3, TRUE, $4, $5, $6)
                 ON CONFLICT (player_id, match_id, district)
                 DO UPDATE SET completed = TRUE, final_stars = $4, final_percent = $5",
            )
            .bind(first_player)
            .bind(match_row.id)
            .bind(district)
            .bind(final_stars)
            .bind(final_pct)
            .bind(match_row.tournament_id)
            .execute(&mut **tx)
            .await?;
        }
    }

    Ok(is_completed)
}

pub async fn get_district_scores_map(
    pool: &PgPool,
    match_id: i32,
) -> BotResult<HashMap<(i32, i32), DistrictScoreRow>> {
    let rows =
        sqlx::query_as::<_, DistrictScoreRow>("SELECT * FROM district_scores WHERE match_id = $1")
            .bind(match_id)
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|r| ((r.team_id, r.district), r))
        .collect())
}

pub async fn get_penalties_for_match(pool: &PgPool, match_id: i32) -> BotResult<Vec<MatchPenalty>> {
    sqlx::query_as::<_, MatchPenalty>(
        "SELECT * FROM match_penalties WHERE match_id = $1 ORDER BY created_at ASC",
    )
    .bind(match_id)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

pub async fn get_penalty_totals_by_team(
    pool: &PgPool,
    match_id: i32,
) -> BotResult<HashMap<i32, i32>> {
    let rows: Vec<(i32, i64)> = sqlx::query_as(
        "SELECT team_id, COALESCE(SUM(penalty_thousandths), 0) AS total
         FROM match_penalties
         WHERE match_id = $1
         GROUP BY team_id",
    )
    .bind(match_id)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|(tid, tot)| (tid, tot as i32))
        .collect())
}
