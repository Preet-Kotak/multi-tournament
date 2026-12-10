use std::collections::{HashMap, HashSet};

use serenity::all::{
    ChannelId, Colour, CreateEmbed, CreateEmbedFooter, CreateMessage, EditMessage, Http, MessageId,
};
use sqlx::PgPool;
use tracing::warn;

use crate::db::models::{MatchRow, Tournament, TournamentSettings};
use crate::db::queries::{attacks, matches};
use crate::domain::districts::district_name;
use crate::domain::scoring::{compute_team_match_score, format_thousandths};
use crate::domain::text::{to_sans_serif_bold, truncate_chars};
use crate::error::BotResult;

pub async fn build_scoreboard_embed(
    pool: &PgPool,
    tournament: &Tournament,
    settings: &TournamentSettings,
    match_row: &MatchRow,
    winner_name: Option<&str>,
) -> BotResult<CreateEmbed> {
    let scores = attacks::get_district_scores_map(pool, match_row.id).await?;
    let penalties = attacks::get_penalty_totals_by_team(pool, match_row.id).await?;
    let (active_districts, banned_districts) =
        matches::get_active_districts_for_match(pool, match_row.id, settings).await?;
    let banned_set: HashSet<i32> = banned_districts.iter().copied().collect();

    let mut t1_map = HashMap::new();
    let mut t2_map = HashMap::new();
    for &d in &active_districts {
        if let Some(s) = scores.get(&(match_row.team1_id, d)) {
            t1_map.insert(d, (s.current_stars, s.current_percent));
        }
        if let Some(s) = scores.get(&(match_row.team2_id, d)) {
            t2_map.insert(d, (s.current_stars, s.current_percent));
        }
    }

    let p1 = penalties.get(&match_row.team1_id).copied().unwrap_or(0);
    let p2 = penalties.get(&match_row.team2_id).copied().unwrap_or(0);
    let tot1 = compute_team_match_score(&active_districts, &t1_map, p1);
    let tot2 = compute_team_match_score(&active_districts, &t2_map, p2);

    const DIST_COL: usize = 20;
    const TEAM_COL: usize = 13;

    let t1_hdr = truncate_chars(&match_row.team1_name, 11);
    let t2_hdr = truncate_chars(&match_row.team2_name, 11);

    let mut lines = Vec::with_capacity(16);
    lines.push(format!(
        "{:<DIST_COL$} {:<TEAM_COL$} {:<TEAM_COL$}",
        "District", t1_hdr, t2_hdr
    ));
    lines.push("-".repeat(DIST_COL + TEAM_COL * 2 + 2));

    let mut ordered_rows =
        matches::effective_district_order(match_row, settings, &active_districts);
    let mut sorted_banned = banned_districts.clone();
    sorted_banned.sort_unstable();
    for b in sorted_banned {
        if !ordered_rows.contains(&b) {
            ordered_rows.push(b);
        }
    }

    let fmt_cell = |d: i32, tid: i32| -> String {
        if banned_set.contains(&d) {
            return "BANNED".to_string();
        }
        let max_hits = settings.expected_hits_for_district(d);
        if let Some(row) = scores.get(&(tid, d)) {
            let cap_mark = if row.disconnect_capped { "*" } else { "" };
            if row.hits_done > 0 && !row.is_completed {
                format!(
                    "{}★ {}% ({}/{}){}",
                    row.current_stars, row.current_percent, row.hits_done, max_hits, cap_mark
                )
            } else {
                format!(
                    "{}★ {}%{}",
                    row.current_stars, row.current_percent, cap_mark
                )
            }
        } else {
            "0★ 0%".to_string()
        }
    };

    for d in ordered_rows {
        let exp = settings.expected_hits_for_district(d);
        let name = if d == 0 && exp != settings.default_district_hits {
            format!("Capital Peak ({exp}h)")
        } else if exp != settings.default_district_hits {
            format!("{} ({exp}h)", district_name(d))
        } else {
            district_name(d).to_string()
        };
        let c1 = fmt_cell(d, match_row.team1_id);
        let c2 = fmt_cell(d, match_row.team2_id);
        lines.push(format!(
            "{:<DIST_COL$} {:<TEAM_COL$} {:<TEAM_COL$}",
            truncate_chars(&name, DIST_COL),
            c1,
            c2
        ));
    }

    lines.push("-".repeat(DIST_COL + TEAM_COL * 2 + 2));
    let raw1 = format!("{}★ {}%", tot1.raw_stars, tot1.raw_percent);
    let raw2 = format!("{}★ {}%", tot2.raw_stars, tot2.raw_percent);
    lines.push(format!(
        "{:<DIST_COL$} {:<TEAM_COL$} {:<TEAM_COL$}",
        "Raw Score", raw1, raw2
    ));

    if p1 > 0 || p2 > 0 {
        let pen1 = format!("-{}", format_thousandths(p1));
        let pen2 = format!("-{}", format_thousandths(p2));
        lines.push(format!(
            "{:<DIST_COL$} {:<TEAM_COL$} {:<TEAM_COL$}",
            "Penalties", pen1, pen2
        ));
    }

    if tournament.is_defensive() || p1 > 0 || p2 > 0 {
        lines.push(format!(
            "{:<DIST_COL$} {:<TEAM_COL$} {:<TEAM_COL$}",
            "Net Total",
            format_thousandths(tot1.net_thousandths),
            format_thousandths(tot2.net_thousandths),
        ));
    }

    let color = match match_row.status.as_str() {
        "completed" if winner_name.is_some() => Colour::GOLD,
        "completed" => Colour::LIGHT_GREY,
        "active" => Colour::RED,
        _ => Colour::BLURPLE,
    };

    let mut embed = CreateEmbed::new()
        .title(format!(
            "⚔️ {} vs {}",
            to_sans_serif_bold(&match_row.team1_name),
            to_sans_serif_bold(&match_row.team2_name)
        ))
        .description(format!("```\n{}\n```", lines.join("\n")))
        .color(color)
        .field("Match", format!("#{}", match_row.id), true)
        .field("Tournament", &tournament.name, true)
        .field("Mode", tournament.kind().display_label(), true);

    if match_row.stage != "standard" {
        embed = embed.field("Stage", &match_row.stage, true);
    }
    if let Some(fid) = match_row.first_attacker_team_id {
        let first_name = if fid == match_row.team1_id {
            &match_row.team1_name
        } else {
            &match_row.team2_name
        };
        embed = embed.field("First Attacker", first_name, true);
    }

    if match_row.status == "active" || match_row.status == "scheduled" {
        let t1_next = match_row
            .team1_next_district
            .map(district_name)
            .unwrap_or("Auto (order)");
        let t2_next = match_row
            .team2_next_district
            .map(district_name)
            .unwrap_or("Auto (order)");
        embed = embed.field(
            "Next Target",
            format!(
                "**{}:** {t1_next} • **{}:** {t2_next}",
                truncate_chars(&match_row.team1_name, 14),
                truncate_chars(&match_row.team2_name, 14)
            ),
            false,
        );
    }

    if let Some(w) = winner_name {
        embed = embed.footer(CreateEmbedFooter::new(format!(
            "🏆 {w} won! | Final: {} vs {}",
            format_thousandths(tot1.net_thousandths),
            format_thousandths(tot2.net_thousandths),
        )));
    } else if match_row.status == "completed" {
        embed = embed.footer(CreateEmbedFooter::new("🤝 Match ended in a tie"));
    } else if tournament.is_defensive() {
        embed = embed.footer(CreateEmbedFooter::new(
            "* = disconnect 2★ cap applied | Peak = 3 hits (CH9)",
        ));
    }

    Ok(embed)
}

pub async fn post_initial_scoreboard(
    http: &Http,
    pool: &PgPool,
    channel_id: ChannelId,
    tournament: &Tournament,
    settings: &TournamentSettings,
    match_row: &MatchRow,
) -> BotResult<Option<i64>> {
    let (active_districts, _) =
        matches::get_active_districts_for_match(pool, match_row.id, settings).await?;

    for tid in [match_row.team1_id, match_row.team2_id] {
        for &d in &active_districts {
            sqlx::query(
                "INSERT INTO district_scores
                     (match_id, team_id, district, current_stars, current_percent,
                      attack1_done, attack2_done, hits_done, is_completed, tournament_id)
                 VALUES ($1, $2, $3, 0, 0, FALSE, FALSE, 0, FALSE, $4)
                 ON CONFLICT (match_id, team_id, district) DO NOTHING",
            )
            .bind(match_row.id)
            .bind(tid)
            .bind(d)
            .bind(tournament.id)
            .execute(pool)
            .await?;
        }
    }

    let embed = build_scoreboard_embed(pool, tournament, settings, match_row, None).await?;
    match channel_id
        .send_message(http, CreateMessage::new().embed(embed))
        .await
    {
        Ok(msg) => Ok(Some(msg.id.get() as i64)),
        Err(e) => {
            warn!(error = %e, match_id = match_row.id, "Failed to post initial scoreboard");
            Ok(None)
        }
    }
}

pub async fn refresh_scoreboard_message(
    http: &Http,
    pool: &PgPool,
    tournament: &Tournament,
    settings: &TournamentSettings,
    match_row: &MatchRow,
    winner_name: Option<&str>,
) {
    let (Some(ch_id), Some(msg_id)) = (
        match_row.scoreboard_channel_id,
        match_row.scoreboard_message_id,
    ) else {
        return;
    };

    let Ok(embed) =
        build_scoreboard_embed(pool, tournament, settings, match_row, winner_name).await
    else {
        return;
    };

    let ch = ChannelId::new(ch_id as u64);
    let mid = MessageId::new(msg_id as u64);
    if let Err(e) = ch
        .edit_message(http, mid, EditMessage::new().embed(embed))
        .await
    {
        warn!(error = %e, match_id = match_row.id, "Failed to edit live scoreboard");
    }
}
