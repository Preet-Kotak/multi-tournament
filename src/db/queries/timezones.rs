use std::collections::HashMap;

use sqlx::PgPool;

use crate::db::models::PlayerTimezoneRow;
use crate::error::BotResult;

pub async fn upsert_timezone(
    pool: &PgPool,
    user_id: i64,
    offset_minutes: i32,
    display: &str,
    iana_tz: Option<&str>,
) -> BotResult<()> {
    sqlx::query(
        "INSERT INTO player_timezones (user_id, timezone_offset_minutes, timezone_display, iana_tz, updated_at)
         VALUES ($1, $2, $3, $4, NOW())
         ON CONFLICT (user_id)
         DO UPDATE SET timezone_offset_minutes = $2,
                       timezone_display = $3,
                       iana_tz = $4,
                       updated_at = NOW()",
    )
    .bind(user_id)
    .bind(offset_minutes)
    .bind(display)
    .bind(iana_tz)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_timezone(pool: &PgPool, user_id: i64) -> BotResult<Option<PlayerTimezoneRow>> {
    sqlx::query_as::<_, PlayerTimezoneRow>("SELECT * FROM player_timezones WHERE user_id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .map_err(Into::into)
}

/// Batch fetch timezones for a roster of user IDs in ONE query (fixes Python N+1 loop!).
pub async fn get_timezones_batch(
    pool: &PgPool,
    user_ids: &[i64],
) -> BotResult<HashMap<i64, PlayerTimezoneRow>> {
    if user_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query_as::<_, PlayerTimezoneRow>(
        "SELECT * FROM player_timezones WHERE user_id = ANY($1)",
    )
    .bind(user_ids)
    .fetch_all(pool)
    .await?;

    Ok(rows.into_iter().map(|r| (r.user_id, r)).collect())
}
