use std::collections::HashMap;

use poise::CreateReply;
use serenity::all::{
    ButtonStyle, Colour, CreateActionRow, CreateAttachment, CreateButton, CreateEmbed,
    CreateSelectMenu, CreateSelectMenuKind, CreateSelectMenuOption, User,
};
use sqlx::PgPool;

use crate::db::queries::{attacks, matches, stats, teams, tournaments};
use crate::discord::messages::{err_embed, info_embed, rank_badge};
use crate::discord::{
    Context, ac_district, ac_match_completed_global, ac_team_approved, ac_tournament,
    ac_tournament_global, require_guild, send_embed,
};
use crate::domain::districts::{DISTRICT_COUNT, district_name, resolve_district};
use crate::domain::scoring::{compute_team_match_score, format_thousandths};
use crate::domain::text::to_sans_serif_bold;
use crate::error::{BotError, BotResult};

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum ExportScopeArg {
    #[name = "Attack Logs (CSV/JSON)"]
    Attacks,
    #[name = "Player Rankings (CSV/JSON)"]
    Players,
    #[name = "Team Rankings (CSV/JSON)"]
    Teams,
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum ExportFormatArg {
    #[name = "CSV (.csv)"]
    Csv,
    #[name = "JSON (.json)"]
    Json,
}

#[poise::command(
    slash_command,
    subcommands(
        "district_team",
        "district_log",
        "district_player",
        "tournament",
        "player",
        "player_log",
        "team",
        "team_log",
        "match_detail",
        "global_player",
        "global_team",
        "export"
    ),
    subcommand_required
)]
pub async fn stats(_ctx: Context<'_>) -> BotResult<()> {
    Ok(())
}

/// Render a stateless paginated embed page from persisted `mt_page:{token}` state (#21).
pub async fn build_paginated_page(
    pool: &PgPool,
    token: &str,
    page: usize,
) -> Option<(CreateEmbed, Vec<CreateActionRow>)> {
    #[derive(serde::Deserialize)]
    struct StoredPages {
        title: String,
        pages: Vec<String>,
    }
    let key = format!("mt_page:{token}");
    let raw: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = $1")
        .bind(&key)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    let stored = serde_json::from_str::<StoredPages>(&raw?).ok()?;
    let total = stored.pages.len().max(1);
    let cur = page.min(total - 1);
    let embed = CreateEmbed::new()
        .title(if total > 1 {
            format!("{} (Page {}/{total})", stored.title, cur + 1)
        } else {
            stored.title.clone()
        })
        .description(stored.pages.get(cur).cloned().unwrap_or_default())
        .color(Colour::BLURPLE);

    let prev_idx = cur.saturating_sub(1);
    let next_idx = (cur + 1).min(total - 1);
    let rows = if total > 1 {
        vec![CreateActionRow::Buttons(vec![
            CreateButton::new(format!("mt:pg:{token}:{prev_idx}:p"))
                .label("◀ Previous")
                .style(ButtonStyle::Secondary)
                .disabled(cur == 0),
            CreateButton::new(format!("mt:pg:{token}:{cur}:c"))
                .label(format!("{} / {}", cur + 1, total))
                .style(ButtonStyle::Secondary)
                .disabled(true),
            CreateButton::new(format!("mt:pg:{token}:{next_idx}:n"))
                .label("Next ▶")
                .style(ButtonStyle::Secondary)
                .disabled(cur + 1 >= total),
        ])]
    } else {
        Vec::new()
    };
    Some((embed, rows))
}

async fn send_paginated(
    ctx: Context<'_>,
    title: String,
    lines: Vec<String>,
    per_page: usize,
    eph: bool,
) -> BotResult<()> {
    let pages: Vec<String> = lines
        .chunks(per_page.max(1))
        .map(|c| c.join("\n\n"))
        .collect();
    let total = pages.len().max(1);
    let first_embed = CreateEmbed::new()
        .title(if total > 1 {
            format!("{title} (Page 1/{total})")
        } else {
            title.clone()
        })
        .description(pages.first().cloned().unwrap_or_default())
        .color(Colour::BLURPLE);

    if total <= 1 {
        return send_embed(ctx, first_embed, eph).await;
    }

    let token = format!(
        "{:x}",
        (chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64) ^ (ctx.author().id.get())
    );
    let payload = serde_json::json!({
        "title": title,
        "pages": pages,
    })
    .to_string();
    sqlx::query(
        "INSERT INTO settings (key, value) VALUES ($1, $2)
         ON CONFLICT (key) DO UPDATE SET value = $2, updated_at = NOW()",
    )
    .bind(format!("mt_page:{token}"))
    .bind(payload)
    .execute(&ctx.data().pool)
    .await?;

    let rows = vec![CreateActionRow::Buttons(vec![
        CreateButton::new(format!("mt:pg:{token}:0:p"))
            .label("◀ Previous")
            .style(ButtonStyle::Secondary)
            .disabled(true),
        CreateButton::new(format!("mt:pg:{token}:0:c"))
            .label(format!("1 / {total}"))
            .style(ButtonStyle::Secondary)
            .disabled(true),
        CreateButton::new(format!("mt:pg:{token}:1:n"))
            .label("Next ▶")
            .style(ButtonStyle::Secondary),
    ])];

    ctx.send(
        CreateReply::default()
            .embed(first_embed)
            .components(rows)
            .ephemeral(eph),
    )
    .await?;
    Ok(())
}

/// Team rankings for a district
#[poise::command(slash_command)]
pub async fn district_team(
    ctx: Context<'_>,
    #[description = "District"]
    #[autocomplete = "ac_district"]
    district: String,
    #[description = "Optional team filter"]
    #[autocomplete = "ac_team_approved"]
    team: Option<String>,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament_global"]
    tournament: Option<String>,
    #[description = "Show publicly? (default: true)"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        ctx.guild_id().map(|g| g.get() as i64),
        true,
    )
    .await?;
    let d_num = resolve_district(&district)
        .ok_or_else(|| BotError::Validation(format!("Unknown district `{district}`.")))?;
    let rows = stats::district_team_leaderboard(&ctx.data().pool, t.id, d_num).await?;

    if rows.is_empty() {
        return send_embed(
            ctx,
            info_embed(
                "District Leaderboard",
                format!(
                    "No completed matches for **{}** in {}.",
                    district_name(d_num),
                    t.name
                ),
            ),
            eph,
        )
        .await;
    }

    let mut lines: Vec<String> = rows
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            format!(
                "{} **{}** — {:.1}★ {:.1}% ({} matches)",
                rank_badge(i + 1),
                r.team_name,
                r.avg_stars,
                r.avg_percent,
                r.match_count
            )
        })
        .collect();

    if let Some(tf) = team {
        let q = tf.to_lowercase();
        lines.retain(|l| l.to_lowercase().contains(&q));
        if lines.is_empty() {
            return send_embed(
                ctx,
                err_embed(
                    "No Data",
                    format!("No stats for **{tf}** in **{}**.", district_name(d_num)),
                ),
                eph,
            )
            .await;
        }
    }

    send_embed(
        ctx,
        info_embed(
            format!(
                "{} Leaderboard | Teams — {}",
                district_name(d_num),
                t.initials
            ),
            lines.join("\n"),
        ),
        eph,
    )
    .await
}

/// Score history for a district (newest first)
#[poise::command(slash_command)]
pub async fn district_log(
    ctx: Context<'_>,
    #[description = "District"]
    #[autocomplete = "ac_district"]
    district: String,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament_global"]
    tournament: Option<String>,
    #[description = "Show publicly? (default: true)"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        ctx.guild_id().map(|g| g.get() as i64),
        true,
    )
    .await?;
    let d_num = resolve_district(&district)
        .ok_or_else(|| BotError::Validation(format!("Unknown district `{district}`.")))?;
    let rows = stats::district_score_log(&ctx.data().pool, t.id, d_num).await?;
    if rows.is_empty() {
        return send_embed(
            ctx,
            info_embed(
                "District Score Log",
                format!("No completed scores for **{}**.", district_name(d_num)),
            ),
            eph,
        )
        .await;
    }

    let lines: Vec<String> = rows
        .into_iter()
        .map(|r| {
            format!(
                "Match #{} — **{}** — {}★ {}%",
                r.match_id, r.team_name, r.current_stars, r.current_percent
            )
        })
        .collect();
    send_paginated(
        ctx,
        format!("District Log: {} — {}", district_name(d_num), t.initials),
        lines,
        12,
        eph,
    )
    .await
}

/// Player rankings for a district (same-player completed districts)
#[poise::command(slash_command)]
pub async fn district_player(
    ctx: Context<'_>,
    #[description = "District"]
    #[autocomplete = "ac_district"]
    district: String,
    #[description = "Optional player filter"] player: Option<User>,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament_global"]
    tournament: Option<String>,
    #[description = "Show publicly? (default: true)"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        ctx.guild_id().map(|g| g.get() as i64),
        true,
    )
    .await?;
    let d_num = resolve_district(&district)
        .ok_or_else(|| BotError::Validation(format!("Unknown district `{district}`.")))?;
    let rows = stats::district_player_leaderboard(&ctx.data().pool, t.id, d_num).await?;
    if rows.is_empty() {
        return send_embed(
            ctx,
            info_embed(
                "District Player Stats",
                format!(
                    "No same-player completed data for **{}**.",
                    district_name(d_num)
                ),
            ),
            eph,
        )
        .await;
    }

    let gid = ctx.guild_id();
    let mut lines = Vec::with_capacity(rows.len());
    let mut player_line = None;
    for (i, r) in rows.into_iter().enumerate() {
        let link = ctx
            .data()
            .caches
            .fetch_player_link(ctx.serenity_context(), r.player_id, gid)
            .await;
        let line = format!(
            "{} {} — {:.1}★ {:.1}% ({} matches)",
            rank_badge(i + 1),
            link,
            r.avg_stars,
            r.avg_percent,
            r.match_count
        );
        if player
            .as_ref()
            .is_some_and(|p| p.id.get() as i64 == r.player_id)
        {
            player_line = Some(line.clone());
        }
        lines.push(line);
    }

    if let Some(p) = player {
        let found = player_line.ok_or_else(|| {
            BotError::Validation(format!(
                "<@{}> has no completed data in **{}**.",
                p.id.get(),
                district_name(d_num)
            ))
        })?;
        return send_embed(
            ctx,
            info_embed(format!("{} Rank | {}", district_name(d_num), p.name), found),
            eph,
        )
        .await;
    }

    send_paginated(
        ctx,
        format!(
            "{} Leaderboard | Players — {}",
            district_name(d_num),
            t.initials
        ),
        lines,
        12,
        eph,
    )
    .await
}

/// Average scores across all districts in a tournament
#[poise::command(slash_command)]
pub async fn tournament(
    ctx: Context<'_>,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament_global"]
    tournament: Option<String>,
    #[description = "Show publicly? (default: true)"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        ctx.guild_id().map(|g| g.get() as i64),
        true,
    )
    .await?;
    let rows = stats::tournament_district_averages(&ctx.data().pool, t.id).await?;
    let map: HashMap<i32, (f64, f64, i64)> = rows
        .into_iter()
        .map(|r| (r.district, (r.avg_stars, r.avg_percent, r.attempts)))
        .collect();

    let lines: Vec<String> = (0..DISTRICT_COUNT as i32)
        .map(|d| match map.get(&d) {
            Some(&(s, p, cnt)) => {
                format!("**{}** — {s:.1}★ {p:.1}% ({cnt} clears)", district_name(d))
            }
            None => format!("**{}** — No data", district_name(d)),
        })
        .collect();

    send_embed(
        ctx,
        info_embed(
            format!("📊 Tournament Averages — {}", t.name),
            lines.join("\n"),
        ),
        eph,
    )
    .await
}

/// Per-district averages for a player in a tournament
#[poise::command(slash_command)]
pub async fn player(
    ctx: Context<'_>,
    #[description = "Player"] player: User,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament_global"]
    tournament: Option<String>,
    #[description = "Show publicly? (default: true)"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        ctx.guild_id().map(|g| g.get() as i64),
        true,
    )
    .await?;
    let pid = player.id.get() as i64;

    let rows: Vec<(i32, f64, f64)> = sqlx::query_as(
        "SELECT pds.district, AVG(pds.final_stars)::float8, AVG(pds.final_percent)::float8
         FROM player_district_stats pds
         JOIN matches m ON pds.match_id = m.id
         WHERE pds.player_id = $1 AND m.tournament_id = $2
           AND m.status = 'completed' AND pds.completed = TRUE
           AND NOT (pds.final_stars = 0 AND pds.final_percent = 0)
         GROUP BY pds.district
         ORDER BY pds.district ASC",
    )
    .bind(pid)
    .bind(t.id)
    .fetch_all(&ctx.data().pool)
    .await?;

    if rows.is_empty() {
        return send_embed(
            ctx,
            info_embed(
                "Player Stats",
                format!("No completed district stats for <@{pid}> in {}.", t.name),
            ),
            eph,
        )
        .await;
    }

    let (three_cnt, one_cnt): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE pds.final_stars = 3),
                COUNT(*) FILTER (WHERE pds.final_stars = 1)
         FROM player_district_stats pds
         JOIN matches m ON pds.match_id = m.id
         WHERE pds.player_id = $1 AND m.tournament_id = $2
           AND m.status = 'completed' AND pds.completed = TRUE",
    )
    .bind(pid)
    .bind(t.id)
    .fetch_one(&ctx.data().pool)
    .await?;

    let lines: Vec<String> = rows
        .into_iter()
        .map(|(d, s, p)| format!("**{}** — {s:.1}★ {p:.1}%", district_name(d)))
        .collect();

    let embed = info_embed(
        format!("Player Stats: {} — {}", player.name, t.initials),
        lines.join("\n"),
    )
    .footer(serenity::all::CreateEmbedFooter::new(format!(
        "3★: {three_cnt}  •  1★: {one_cnt}"
    )));
    send_embed(ctx, embed, eph).await
}

/// Full attack log for a player in a tournament
#[poise::command(slash_command)]
pub async fn player_log(
    ctx: Context<'_>,
    #[description = "Player"] player: User,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament_global"]
    tournament: Option<String>,
    #[description = "Show publicly? (default: true)"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        ctx.guild_id().map(|g| g.get() as i64),
        true,
    )
    .await?;
    let pid = player.id.get() as i64;

    #[derive(sqlx::FromRow)]
    struct Row {
        district: i32,
        stars_before: i32,
        percent_before: i32,
        stars_after: i32,
        percent_after: i32,
        team1_name: String,
        team2_name: String,
    }

    let rows = sqlx::query_as::<_, Row>(
        "SELECT a.district, a.stars_before, a.percent_before, a.stars_after, a.percent_after,
                t1.name AS team1_name, t2.name AS team2_name
         FROM attacks a
         JOIN matches m ON a.match_id = m.id
         JOIN teams t1 ON m.team1_id = t1.id
         JOIN teams t2 ON m.team2_id = t2.id
         WHERE a.attacker_id = $1 AND m.tournament_id = $2
           AND m.status = 'completed' AND a.is_voided = FALSE
         ORDER BY m.id DESC, a.district ASC, a.attack_num ASC",
    )
    .bind(pid)
    .bind(t.id)
    .fetch_all(&ctx.data().pool)
    .await?;

    if rows.is_empty() {
        return send_embed(
            ctx,
            info_embed(
                "Attack Log",
                format!("No completed attack logs for <@{pid}> in {}.", t.name),
            ),
            eph,
        )
        .await;
    }

    let lines: Vec<String> = rows
        .into_iter()
        .map(|r| {
            format!(
                "{} vs {} | **{}**\n{}★ {}% → {}★ {}%",
                r.team1_name,
                r.team2_name,
                district_name(r.district),
                r.stars_before,
                r.percent_before,
                r.stars_after,
                r.percent_after
            )
        })
        .collect();
    send_paginated(
        ctx,
        format!("Attack Log: {} — {}", player.name, t.initials),
        lines,
        10,
        eph,
    )
    .await
}

/// Per-district average stats for a team in a tournament
#[poise::command(slash_command)]
pub async fn team(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team_approved"]
    team: String,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament_global"]
    tournament: Option<String>,
    #[description = "Show publicly? (default: true)"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        ctx.guild_id().map(|g| g.get() as i64),
        true,
    )
    .await?;
    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;

    let rows: Vec<(i32, f64, f64)> = sqlx::query_as(
        "SELECT ds.district, AVG(ds.current_stars)::float8, AVG(ds.current_percent)::float8
         FROM district_scores ds
         JOIN matches m ON ds.match_id = m.id
         WHERE ds.team_id = $1 AND m.tournament_id = $2
           AND m.status = 'completed' AND ds.is_completed = TRUE
           AND NOT (ds.current_stars = 0 AND ds.current_percent = 0)
         GROUP BY ds.district
         ORDER BY ds.district ASC",
    )
    .bind(tm.id)
    .bind(t.id)
    .fetch_all(&ctx.data().pool)
    .await?;

    if rows.is_empty() {
        return send_embed(
            ctx,
            info_embed(
                "Team Stats",
                format!("No completed match data for **{}**.", tm.name),
            ),
            eph,
        )
        .await;
    }

    let lines: Vec<String> = rows
        .into_iter()
        .map(|(d, s, p)| format!("**{}** — {s:.1}★ {p:.1}%", district_name(d)))
        .collect();
    send_embed(
        ctx,
        info_embed(
            format!(
                "Team Stats: {} — {}",
                to_sans_serif_bold(&tm.name),
                t.initials
            ),
            lines.join("\n"),
        ),
        eph,
    )
    .await
}

/// Full attack history for a team in a tournament
#[poise::command(slash_command)]
pub async fn team_log(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team_approved"]
    team: String,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament_global"]
    tournament: Option<String>,
    #[description = "Show publicly? (default: true)"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        ctx.guild_id().map(|g| g.get() as i64),
        true,
    )
    .await?;
    let tm = teams::get_team_by_name(&ctx.data().pool, t.id, &team).await?;

    #[derive(sqlx::FromRow)]
    struct Row {
        district: i32,
        attacker_id: i64,
        stars_before: i32,
        percent_before: i32,
        stars_after: i32,
        percent_after: i32,
        team1_name: String,
        team2_name: String,
    }

    let rows = sqlx::query_as::<_, Row>(
        "SELECT a.district, a.attacker_id, a.stars_before, a.percent_before, a.stars_after, a.percent_after,
                t1.name AS team1_name, t2.name AS team2_name
         FROM attacks a
         JOIN matches m ON a.match_id = m.id
         JOIN teams t1 ON m.team1_id = t1.id
         JOIN teams t2 ON m.team2_id = t2.id
         WHERE a.team_id = $1 AND m.tournament_id = $2
           AND m.status = 'completed' AND a.is_voided = FALSE
         ORDER BY m.id DESC, a.district ASC, a.attack_num ASC",
    )
    .bind(tm.id)
    .bind(t.id)
    .fetch_all(&ctx.data().pool)
    .await?;

    if rows.is_empty() {
        return send_embed(
            ctx,
            info_embed(
                "Team Attack Log",
                format!("No completed attacks for **{}**.", tm.name),
            ),
            eph,
        )
        .await;
    }

    let gid = ctx.guild_id();
    let mut lines = Vec::with_capacity(rows.len());
    for r in rows {
        let link = ctx
            .data()
            .caches
            .fetch_player_link(ctx.serenity_context(), r.attacker_id, gid)
            .await;
        lines.push(format!(
            "{} vs {} | **{}**\n{} {}★ {}% → {}★ {}%",
            r.team1_name,
            r.team2_name,
            district_name(r.district),
            link,
            r.stars_before,
            r.percent_before,
            r.stars_after,
            r.percent_after
        ));
    }
    send_paginated(
        ctx,
        format!(
            "Team Attack Log: {} — {}",
            to_sans_serif_bold(&tm.name),
            t.initials
        ),
        lines,
        10,
        eph,
    )
    .await
}

/// Detailed district & penalty breakdown for a completed match
#[poise::command(slash_command)]
pub async fn match_detail(
    ctx: Context<'_>,
    #[description = "Completed match ID"]
    #[autocomplete = "ac_match_completed_global"]
    match_id: String,
    #[description = "Show publicly? (default: true)"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let mid = matches::parse_match_id(&match_id)?;
    let m = matches::get_match(&ctx.data().pool, mid, None).await?;
    if m.status != "completed" {
        return Err(BotError::Validation(format!(
            "Match #{mid} is `{}` (not completed).",
            m.status
        )));
    }
    let t = sqlx::query_as::<_, crate::db::models::Tournament>(
        "SELECT * FROM tournaments WHERE id = $1",
    )
    .bind(m.tournament_id)
    .fetch_one(&ctx.data().pool)
    .await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let scores = attacks::get_district_scores_map(&ctx.data().pool, mid).await?;
    let penalties = attacks::get_penalty_totals_by_team(&ctx.data().pool, mid).await?;
    let penalty_rows = attacks::get_penalties_for_match(&ctx.data().pool, mid).await?;
    let (active, banned) =
        matches::get_active_districts_for_match(&ctx.data().pool, mid, &s).await?;

    let mut map1 = HashMap::new();
    let mut map2 = HashMap::new();
    let mut lines = Vec::new();
    for &d in &active {
        let s1 = scores
            .get(&(m.team1_id, d))
            .map(|x| (x.current_stars, x.current_percent))
            .unwrap_or((0, 0));
        let s2 = scores
            .get(&(m.team2_id, d))
            .map(|x| (x.current_stars, x.current_percent))
            .unwrap_or((0, 0));
        map1.insert(d, s1);
        map2.insert(d, s2);
        lines.push(format!(
            "{:<20} {}★ {:>3}% | {}★ {:>3}%",
            district_name(d),
            s1.0,
            s1.1,
            s2.0,
            s2.1
        ));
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

    let ban_str = if banned.is_empty() {
        String::new()
    } else {
        format!(
            "\nBanned: {}",
            banned
                .iter()
                .map(|&d| district_name(d))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let mut embed = CreateEmbed::new()
        .title(format!("📊 Match #{mid} — {}", t.initials))
        .description(format!(
            "**{}** vs **{}**{ban_str}\n```\n{}\n```\n\
             **Net:** `{}` vs `{}`",
            m.team1_name,
            m.team2_name,
            lines.join("\n"),
            format_thousandths(tot1.net_thousandths),
            format_thousandths(tot2.net_thousandths),
        ))
        .color(Colour::GOLD);

    if !penalty_rows.is_empty() {
        let p_lines: Vec<String> = penalty_rows
            .iter()
            .map(|p| {
                let tname = if p.team_id == m.team1_id {
                    &m.team1_name
                } else {
                    &m.team2_name
                };
                let dist = p.district.map(district_name).unwrap_or("Match");
                format!(
                    "• **{}** ({dist}): `{}` — `-{} `",
                    tname,
                    p.reason,
                    format_thousandths(p.penalty_thousandths)
                )
            })
            .collect();
        embed = embed.field("Penalties", p_lines.join("\n"), false);
    }

    send_embed(ctx, embed, eph).await
}

pub async fn build_global_player_view(
    pool: &PgPool,
    player_id: i64,
    player_name: &str,
    selected_tid: Option<i32>,
) -> BotResult<(CreateEmbed, Vec<CreateActionRow>)> {
    let rows = stats::global_player_tournaments(pool, player_id).await?;
    if rows.is_empty() {
        return Ok((
            info_embed(
                "Global Player Stats",
                format!("<@{player_id}> has no completed attack data in any tournament."),
            ),
            Vec::new(),
        ));
    }

    let embed = if let Some(target_id) = selected_tid
        && let Some(r) = rows.iter().find(|x| x.id == target_id)
    {
        let dists = stats::global_player_districts(pool, player_id, target_id).await?;
        let dist_text = if dists.is_empty() {
            "No completed district stats recorded.".to_string()
        } else {
            dists
                .into_iter()
                .map(|d| {
                    format!(
                        "**{}:** {:.2}★ {:.1}% ({} completed)",
                        district_name(d.district),
                        d.avg_stars,
                        d.avg_percent,
                        d.attempts
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        CreateEmbed::new()
            .title(format!("🌍 {player_name} — {}", r.initials))
            .description(format!(
                "**Tournament:** {} (`{}` • `{}`)\n**Matches:** {} • **Attacks:** {}\n**Avg:** {:.2}★ {:.2}% • **3★:** {}",
                r.name, r.tournament_type, r.status, r.matches, r.attacks, r.avg_stars, r.avg_percent, r.three_stars
            ))
            .field("Per-District Breakdown", dist_text, false)
            .color(Colour::BLURPLE)
    } else {
        let tot_m: i64 = rows.iter().map(|r| r.matches).sum();
        let tot_a: i64 = rows.iter().map(|r| r.attacks).sum();
        let tot_3: i64 = rows.iter().map(|r| r.three_stars).sum();
        let avg_s = rows.iter().map(|r| r.avg_stars).sum::<f64>() / rows.len() as f64;
        let avg_p = rows.iter().map(|r| r.avg_percent).sum::<f64>() / rows.len() as f64;
        let per_t = rows
            .iter()
            .map(|r| {
                format!(
                    "**{}** ({}) — {}m • {} atk • {:.2}★ {:.2}% • 3★: {}",
                    r.initials,
                    r.tournament_type,
                    r.matches,
                    r.attacks,
                    r.avg_stars,
                    r.avg_percent,
                    r.three_stars
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        CreateEmbed::new()
            .title(format!("🌍 Global Stats: {player_name}"))
            .description(format!(
                "**Tournaments:** {} • **Matches:** {tot_m} • **Attacks:** {tot_a}\n**Overall Avg:** {avg_s:.2}★ {avg_p:.2}% • **3★:** {tot_3}",
                rows.len()
            ))
            .field("Per Tournament (pick below for per-district breakdown)", per_t, false)
            .color(Colour::GOLD)
    };

    let mut opts =
        vec![CreateSelectMenuOption::new("All Tournaments (Overall)", "all").emoji('🌍')];
    for r in rows.iter().take(24) {
        opts.push(CreateSelectMenuOption::new(
            format!("{} — {}", r.initials, r.name),
            r.id.to_string(),
        ));
    }
    let menu = CreateSelectMenu::new(
        format!("mt:gs:p:{player_id}"),
        CreateSelectMenuKind::String { options: opts },
    )
    .placeholder("Switch tournament / per-district breakdown…");

    Ok((embed, vec![CreateActionRow::SelectMenu(menu)]))
}

pub async fn build_global_team_view(
    pool: &PgPool,
    team_name: &str,
    selected_tid: Option<i32>,
) -> BotResult<(CreateEmbed, Vec<CreateActionRow>)> {
    let rows = stats::global_team_tournaments(pool, team_name).await?;
    if rows.is_empty() {
        return Ok((
            info_embed(
                "Global Team Stats",
                format!("No team named **{team_name}** found in any tournament."),
            ),
            Vec::new(),
        ));
    }

    let tname = &rows[0].team_name;
    let anchor_team_id = rows[0].team_id;

    let embed = if let Some(target_tid) = selected_tid
        && let Some(r) = rows.iter().find(|x| x.tournament_id == target_tid)
    {
        let dists = stats::global_team_districts(pool, r.team_id, target_tid).await?;
        let dist_text = if dists.is_empty() {
            "No completed district stats recorded.".to_string()
        } else {
            dists
                .into_iter()
                .map(|d| {
                    format!(
                        "**{}:** {:.2}★ {:.1}% ({} cleared)",
                        district_name(d.district),
                        d.avg_stars,
                        d.avg_percent,
                        d.attempts
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        CreateEmbed::new()
            .title(format!("🌍 {} — {}", to_sans_serif_bold(tname), r.initials))
            .description(format!(
                "**Tournament:** {} (`{}` • `{}`)\n**Matches:** {} • **Avg:** {:.2}★ {:.2}% • **3★:** {}",
                r.tournament_name, r.tournament_type, r.status, r.matches, r.avg_stars, r.avg_percent, r.three_stars
            ))
            .field("Per-District Breakdown", dist_text, false)
            .color(Colour::BLURPLE)
    } else {
        let tot_m: i64 = rows.iter().map(|r| r.matches).sum();
        let tot_3: i64 = rows.iter().map(|r| r.three_stars).sum();
        let per_t = rows
            .iter()
            .map(|r| {
                format!(
                    "**{}** — {} ({}, `{}`) • {} matches • {:.2}★ {:.2}% • 3★: {}",
                    r.initials,
                    r.tournament_name,
                    r.tournament_type,
                    r.status,
                    r.matches,
                    r.avg_stars,
                    r.avg_percent,
                    r.three_stars
                )
            })
            .collect::<Vec<_>>()
            .join("\n");

        CreateEmbed::new()
            .title(format!(
                "🌍 Global Team Stats: {}",
                to_sans_serif_bold(tname)
            ))
            .description(format!(
                "**Tournaments:** {} • **Matches:** {tot_m} • **3★:** {tot_3}",
                rows.len()
            ))
            .field(
                "History (pick below for per-district breakdown)",
                per_t,
                false,
            )
            .color(Colour::GOLD)
    };

    let mut opts =
        vec![CreateSelectMenuOption::new("All Tournaments (Overall)", "all").emoji('🌍')];
    for r in rows.iter().take(24) {
        opts.push(CreateSelectMenuOption::new(
            format!("{} — {}", r.initials, r.tournament_name),
            r.tournament_id.to_string(),
        ));
    }
    let menu = CreateSelectMenu::new(
        format!("mt:gs:t:{anchor_team_id}"),
        CreateSelectMenuKind::String { options: opts },
    )
    .placeholder("Switch tournament / per-district breakdown…");

    Ok((embed, vec![CreateActionRow::SelectMenu(menu)]))
}

/// Cross-tournament player stats with stateless tournament & per-district switcher
#[poise::command(slash_command)]
pub async fn global_player(
    ctx: Context<'_>,
    #[description = "Player"] player: User,
    #[description = "(Optional) Jump directly to this tournament"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
    #[description = "Show publicly? (default: true)"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let pid = player.id.get() as i64;
    let focus_id = if let Some(tn) = tournament {
        Some(
            tournaments::get_tournament_by_name_or_initials(&ctx.data().pool, &tn, None)
                .await?
                .id,
        )
    } else {
        None
    };

    let (embed, components) =
        build_global_player_view(&ctx.data().pool, pid, &player.name, focus_id).await?;
    ctx.send(
        CreateReply::default()
            .embed(embed)
            .components(components)
            .ephemeral(eph),
    )
    .await?;
    Ok(())
}

/// Cross-tournament team stats with stateless tournament & per-district switcher
#[poise::command(slash_command)]
pub async fn global_team(
    ctx: Context<'_>,
    #[description = "Team name (searched across all tournaments)"] team: String,
    #[description = "(Optional) Jump directly to this tournament"]
    #[autocomplete = "ac_tournament_global"]
    tournament: Option<String>,
    #[description = "Show publicly? (default: true)"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let focus_id = if let Some(tn) = tournament {
        Some(
            tournaments::get_tournament_by_name_or_initials(&ctx.data().pool, &tn, None)
                .await?
                .id,
        )
    } else {
        None
    };

    let (embed, components) = build_global_team_view(&ctx.data().pool, &team, focus_id).await?;
    ctx.send(
        CreateReply::default()
            .embed(embed)
            .components(components)
            .ephemeral(eph),
    )
    .await?;
    Ok(())
}

/// Export tournament attack logs, player stats, or team standings as CSV or JSON
#[poise::command(slash_command)]
pub async fn export(
    ctx: Context<'_>,
    #[description = "Data to export"] scope: ExportScopeArg,
    #[description = "File format (defaults to CSV)"] format: Option<ExportFormatArg>,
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
    let fmt = format.unwrap_or(ExportFormatArg::Csv);
    let safe_init = t
        .initials
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect::<String>();

    let (filename, bytes): (String, Vec<u8>) = match scope {
        ExportScopeArg::Attacks => {
            #[derive(sqlx::FromRow, serde::Serialize)]
            struct Row {
                match_id: i32,
                stage: String,
                team: String,
                district: i32,
                attack_num: i32,
                attacker_id: i64,
                stars_before: i32,
                percent_before: i32,
                stars_after: i32,
                percent_after: i32,
                is_disconnect_retry: bool,
                is_voided: bool,
                counts_toward_limit: bool,
                created_at: chrono::DateTime<chrono::Utc>,
            }
            let rows = sqlx::query_as::<_, Row>(
                "SELECT a.match_id, m.stage, te.name AS team, a.district, a.attack_num, a.attacker_id,
                        a.stars_before, a.percent_before, a.stars_after, a.percent_after,
                        a.is_disconnect_retry, a.is_voided, a.counts_toward_limit, a.created_at
                 FROM attacks a
                 JOIN matches m ON a.match_id = m.id
                 JOIN teams te ON a.team_id = te.id
                 WHERE m.tournament_id = $1
                 ORDER BY a.match_id ASC, a.team_id ASC, a.district ASC, a.attack_num ASC",
            )
            .bind(t.id)
            .fetch_all(&ctx.data().pool)
            .await?;

            match fmt {
                ExportFormatArg::Json => (
                    format!("{safe_init}_attacks.json"),
                    serde_json::to_vec_pretty(&rows).unwrap_or_default(),
                ),
                ExportFormatArg::Csv => {
                    let mut out = String::from(
                        "match_id,stage,team,district_id,district_name,attack_num,attacker_id,stars_before,percent_before,stars_after,percent_after,is_disconnect_retry,is_voided,counts_toward_limit,created_at\n",
                    );
                    for r in rows {
                        let t_esc = r.team.replace('"', "\"\"");
                        out.push_str(&format!(
                            "{},{},\"{}\",{},{},{},{},{},{},{},{},{},{},{},{}\n",
                            r.match_id,
                            r.stage,
                            t_esc,
                            r.district,
                            district_name(r.district),
                            r.attack_num,
                            r.attacker_id,
                            r.stars_before,
                            r.percent_before,
                            r.stars_after,
                            r.percent_after,
                            r.is_disconnect_retry,
                            r.is_voided,
                            r.counts_toward_limit,
                            r.created_at.to_rfc3339()
                        ));
                    }
                    (format!("{safe_init}_attacks.csv"), out.into_bytes())
                }
            }
        }
        ExportScopeArg::Players => {
            #[derive(sqlx::FromRow, serde::Serialize)]
            struct Row {
                player_id: i64,
                matches_played: i64,
                total_attacks: i64,
                avg_stars: f64,
                avg_percent: f64,
                three_stars: i64,
            }
            let rows = sqlx::query_as::<_, Row>(
                "SELECT a.attacker_id AS player_id,
                        COUNT(DISTINCT a.match_id) AS matches_played,
                        COUNT(*) AS total_attacks,
                        AVG(a.stars_after)::float8 AS avg_stars,
                        AVG(a.percent_after)::float8 AS avg_percent,
                        SUM(CASE WHEN a.stars_after = 3 THEN 1 ELSE 0 END) AS three_stars
                 FROM attacks a
                 JOIN matches m ON a.match_id = m.id
                 WHERE m.tournament_id = $1 AND m.status = 'completed' AND a.is_voided = FALSE
                 GROUP BY a.attacker_id
                 ORDER BY avg_stars DESC, avg_percent DESC",
            )
            .bind(t.id)
            .fetch_all(&ctx.data().pool)
            .await?;

            match fmt {
                ExportFormatArg::Json => (
                    format!("{safe_init}_players.json"),
                    serde_json::to_vec_pretty(&rows).unwrap_or_default(),
                ),
                ExportFormatArg::Csv => {
                    let mut out = String::from(
                        "player_id,matches_played,total_attacks,avg_stars,avg_percent,three_stars\n",
                    );
                    for r in rows {
                        out.push_str(&format!(
                            "{},{},{},{:.2},{:.2},{}\n",
                            r.player_id,
                            r.matches_played,
                            r.total_attacks,
                            r.avg_stars,
                            r.avg_percent,
                            r.three_stars
                        ));
                    }
                    (format!("{safe_init}_players.csv"), out.into_bytes())
                }
            }
        }
        ExportScopeArg::Teams => {
            #[derive(sqlx::FromRow, serde::Serialize)]
            struct Row {
                team: String,
                qualifier_seed: Option<i32>,
                qualified_via: Option<String>,
                matches_played: i64,
                wins: i64,
                avg_stars: f64,
                avg_percent: f64,
            }
            let rows = sqlx::query_as::<_, Row>(
                "SELECT te.name AS team, te.qualifier_seed, te.qualified_via,
                        COUNT(DISTINCT m.id) AS matches_played,
                        COUNT(DISTINCT CASE WHEN m.winner_team_id = te.id THEN m.id END) AS wins,
                        COALESCE(AVG(ds.current_stars), 0)::float8 AS avg_stars,
                        COALESCE(AVG(ds.current_percent), 0)::float8 AS avg_percent
                 FROM teams te
                 LEFT JOIN matches m ON (m.team1_id = te.id OR m.team2_id = te.id) AND m.status = 'completed'
                 LEFT JOIN district_scores ds ON ds.team_id = te.id AND ds.match_id = m.id AND ds.is_completed = TRUE
                 WHERE te.tournament_id = $1 AND te.is_approved = TRUE
                 GROUP BY te.id, te.name, te.qualifier_seed, te.qualified_via
                 ORDER BY wins DESC, avg_stars DESC, avg_percent DESC",
            )
            .bind(t.id)
            .fetch_all(&ctx.data().pool)
            .await?;

            match fmt {
                ExportFormatArg::Json => (
                    format!("{safe_init}_teams.json"),
                    serde_json::to_vec_pretty(&rows).unwrap_or_default(),
                ),
                ExportFormatArg::Csv => {
                    let mut out = String::from(
                        "team,qualifier_seed,qualified_via,matches_played,wins,avg_stars,avg_percent\n",
                    );
                    for r in rows {
                        let t_esc = r.team.replace('"', "\"\"");
                        out.push_str(&format!(
                            "\"{}\",{},{},{},{},{:.2},{:.2}\n",
                            t_esc,
                            r.qualifier_seed.map(|v| v.to_string()).unwrap_or_default(),
                            r.qualified_via.unwrap_or_default(),
                            r.matches_played,
                            r.wins,
                            r.avg_stars,
                            r.avg_percent
                        ));
                    }
                    (format!("{safe_init}_teams.csv"), out.into_bytes())
                }
            }
        }
    };

    ctx.send(
        CreateReply::default()
            .content(format!("Exported **{filename}** for **{}**.", t.name))
            .attachment(CreateAttachment::bytes(bytes, filename))
            .ephemeral(true),
    )
    .await?;
    Ok(())
}
