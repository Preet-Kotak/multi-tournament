use sqlx::PgPool;

use crate::db::models::{Team, TeamMember, TournamentSettings};
use crate::error::{BotError, BotResult};

pub async fn get_team_by_name(pool: &PgPool, tournament_id: i32, name: &str) -> BotResult<Team> {
    sqlx::query_as::<_, Team>(
        "SELECT * FROM teams WHERE tournament_id = $1 AND LOWER(name) = LOWER($2)",
    )
    .bind(tournament_id)
    .bind(name.trim())
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| BotError::TeamNotFound(name.to_string()))
}

pub async fn get_team_by_id(pool: &PgPool, team_id: i32) -> BotResult<Team> {
    sqlx::query_as::<_, Team>("SELECT * FROM teams WHERE id = $1")
        .bind(team_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| BotError::TeamNotFound(format!("#{team_id}")))
}

pub async fn list_team_members(pool: &PgPool, team_id: i32) -> BotResult<Vec<TeamMember>> {
    sqlx::query_as::<_, TeamMember>(
        "SELECT * FROM team_members
         WHERE team_id = $1
         ORDER BY CASE role WHEN 'leader' THEN 1 WHEN 'sudo' THEN 2 ELSE 3 END, id ASC",
    )
    .bind(team_id)
    .fetch_all(pool)
    .await
    .map_err(BotError::from)
}

pub async fn get_member_role_in_team(
    pool: &PgPool,
    team_id: i32,
    user_id: i64,
) -> BotResult<Option<String>> {
    let role: Option<String> =
        sqlx::query_scalar("SELECT role FROM team_members WHERE team_id = $1 AND user_id = $2")
            .bind(team_id)
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
    Ok(role)
}

/// Phase 1 of 2-phase team registration: team leader submits team + initial roster for admin approval.
#[allow(clippy::too_many_arguments)]
pub async fn submit_team_registration(
    pool: &PgPool,
    tournament_id: i32,
    settings: &TournamentSettings,
    team_name: &str,
    leader_id: i64,
    extra_member_ids: &[i64],
    clan_tag: Option<&str>,
    submitted_by: i64,
) -> BotResult<(Team, Vec<i64>)> {
    let trimmed_name = team_name.trim();
    if trimmed_name.len() < 2 || trimmed_name.len() > 60 {
        return Err(BotError::Validation(
            "Team name must be between 2 and 60 characters.".into(),
        ));
    }

    let mut all_ids = vec![leader_id];
    for &uid in extra_member_ids {
        if all_ids.contains(&uid) {
            return Err(BotError::Validation(
                "Duplicate Discord user found in roster.".into(),
            ));
        }
        all_ids.push(uid);
    }

    let size = all_ids.len() as i32;
    let min_req = settings.min_team_members.unwrap_or(1);
    let max_req = settings.max_team_members.unwrap_or(100);
    if size < min_req || size > max_req {
        let msg = if min_req == max_req {
            format!("This tournament requires exactly **{min_req}** members per team (got {size}).")
        } else {
            format!(
                "This tournament requires **{min_req}–{max_req}** members per team (got {size})."
            )
        };
        return Err(BotError::Validation(msg));
    }

    let mut tx = pool.begin().await?;

    let existing_name: Option<i32> = sqlx::query_scalar(
        "SELECT id FROM teams WHERE tournament_id = $1 AND LOWER(name) = LOWER($2)",
    )
    .bind(tournament_id)
    .bind(trimmed_name)
    .fetch_optional(&mut *tx)
    .await?;
    if existing_name.is_some() {
        return Err(BotError::Validation(format!(
            "A team named `{trimmed_name}` is already registered in this tournament."
        )));
    }

    // Batch check whether any member is already registered on another team in this tournament.
    let conflicts: Vec<(i64, String)> = sqlx::query_as(
        "SELECT tm.user_id, t.name
         FROM team_members tm
         JOIN teams t ON t.id = tm.team_id
         WHERE t.tournament_id = $1
           AND t.approval_status <> 'rejected'
           AND tm.user_id = ANY($2)",
    )
    .bind(tournament_id)
    .bind(&all_ids)
    .fetch_all(&mut *tx)
    .await?;

    if let Some((uid, tname)) = conflicts.first() {
        return Err(BotError::Validation(format!(
            "<@{uid}> is already registered on team **{tname}** in this tournament."
        )));
    }

    let team = sqlx::query_as::<_, Team>(
        "INSERT INTO teams (name, tournament_id, is_approved, approval_status, clan_tag, submitted_by)
         VALUES ($1, $2, FALSE, 'pending', $3, $4)
         RETURNING *",
    )
    .bind(trimmed_name)
    .bind(tournament_id)
    .bind(clan_tag.map(str::trim).filter(|s| !s.is_empty()))
    .bind(submitted_by)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query("INSERT INTO team_members (team_id, user_id, role) VALUES ($1, $2, 'leader')")
        .bind(team.id)
        .bind(leader_id)
        .execute(&mut *tx)
        .await?;

    for &uid in extra_member_ids {
        sqlx::query("INSERT INTO team_members (team_id, user_id, role) VALUES ($1, $2, 'member')")
            .bind(team.id)
            .bind(uid)
            .execute(&mut *tx)
            .await?;
    }

    tx.commit().await?;
    Ok((team, all_ids))
}

pub async fn add_roster_member(
    pool: &PgPool,
    tournament_id: i32,
    settings: &TournamentSettings,
    team_id: i32,
    user_id: i64,
    role: &str,
) -> BotResult<()> {
    let mut tx = pool.begin().await?;

    let current_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM team_members WHERE team_id = $1")
            .bind(team_id)
            .fetch_one(&mut *tx)
            .await?;

    if let Some(max) = settings.max_team_members
        && current_count >= max as i64
    {
        return Err(BotError::Validation(format!(
            "Team already reached the maximum roster limit of **{max}** members."
        )));
    }

    let existing_in_tournament: Option<String> = sqlx::query_scalar(
        "SELECT t.name
         FROM team_members tm
         JOIN teams t ON t.id = tm.team_id
         WHERE t.tournament_id = $1
           AND t.approval_status <> 'rejected'
           AND tm.user_id = $2
         LIMIT 1",
    )
    .bind(tournament_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;

    if let Some(tname) = existing_in_tournament {
        return Err(BotError::Validation(format!(
            "<@{user_id}> is already on team **{tname}** in this tournament."
        )));
    }

    sqlx::query("INSERT INTO team_members (team_id, user_id, role) VALUES ($1, $2, $3)")
        .bind(team_id)
        .bind(user_id)
        .bind(role)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(())
}

pub async fn resolve_user_team_in_tournament(
    pool: &PgPool,
    tournament_id: i32,
    user_id: i64,
) -> BotResult<Option<Team>> {
    sqlx::query_as::<_, Team>(
        "SELECT t.* FROM teams t
         JOIN team_members tm ON tm.team_id = t.id
         WHERE t.tournament_id = $1 AND tm.user_id = $2
           AND t.approval_status <> 'rejected'
         ORDER BY t.is_approved DESC, t.id DESC
         LIMIT 1",
    )
    .bind(tournament_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(Into::into)
}

/// Context-scoped & disambiguated team autocomplete (`Team Name [INITIALS]` when multi-tournament).
pub async fn autocomplete_teams_scoped(
    pool: &PgPool,
    server_id: i64,
    query: &str,
    approved_only: bool,
    tournament_filter: Option<&str>,
    match_id_filter: Option<i32>,
) -> Vec<(String, String)> {
    let pattern = format!("%{}%", query.trim().to_lowercase());
    let tour_filter = tournament_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase());

    if let Some(mid) = match_id_filter {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT te.name, tr.initials
             FROM matches m
             JOIN tournaments tr ON tr.id = m.tournament_id
             JOIN teams te ON te.id IN (m.team1_id, m.team2_id)
             WHERE m.id = $1
               AND tr.server_id = $2
               AND tr.is_deleted = FALSE
               AND LOWER(te.name) LIKE $3
             ORDER BY te.name ASC
             LIMIT 25",
        )
        .bind(mid)
        .bind(server_id)
        .bind(&pattern)
        .fetch_all(pool)
        .await
        .unwrap_or_default();

        if !rows.is_empty() {
            return rows
                .into_iter()
                .map(|(n, init)| (format!("{n} [{init}]"), n))
                .collect();
        }
    }

    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT te.name, tr.initials
         FROM teams te
         JOIN tournaments tr ON tr.id = te.tournament_id
         WHERE tr.server_id = $1
           AND tr.is_deleted = FALSE
           AND ($2::bool = FALSE OR te.is_approved = TRUE)
           AND ($3::text IS NULL OR LOWER(tr.name) = $3 OR LOWER(tr.initials) = $3)
           AND LOWER(te.name) LIKE $4
         ORDER BY te.name ASC, tr.created_at DESC
         LIMIT 25",
    )
    .bind(server_id)
    .bind(approved_only)
    .bind(tour_filter)
    .bind(pattern)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    // Count duplicate names across tournaments to disambiguate cleanly.
    let mut name_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for (n, _) in &rows {
        *name_counts.entry(n.to_lowercase()).or_default() += 1;
    }

    rows.into_iter()
        .map(|(name, init)| {
            let label = if name_counts.get(&name.to_lowercase()).copied().unwrap_or(0) > 1 {
                format!("{name} [{init}]")
            } else {
                name.clone()
            };
            (label, name)
        })
        .collect()
}

pub async fn set_member_role(
    pool: &PgPool,
    team_id: i32,
    user_id: i64,
    new_role: &str,
) -> BotResult<()> {
    let mut tx = pool.begin().await?;

    let existing: Option<String> =
        sqlx::query_scalar("SELECT role FROM team_members WHERE team_id = $1 AND user_id = $2")
            .bind(team_id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;

    if existing.is_none() {
        return Err(BotError::Validation(format!(
            "<@{user_id}> is not on this team's roster."
        )));
    }

    if new_role == "leader" {
        sqlx::query(
            "UPDATE team_members SET role = 'sudo'
             WHERE team_id = $1 AND role = 'leader' AND user_id <> $2",
        )
        .bind(team_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query("UPDATE team_members SET role = $1 WHERE team_id = $2 AND user_id = $3")
        .bind(new_role)
        .bind(team_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(())
}
