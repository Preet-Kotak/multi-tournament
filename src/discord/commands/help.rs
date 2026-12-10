use poise::CreateReply;
use serenity::all::{
    Colour, CreateEmbed, CreateSelectMenu, CreateSelectMenuKind, CreateSelectMenuOption,
};

use crate::db::queries::tournaments;
use crate::discord::{Context, send_embed};
use crate::error::BotResult;

pub fn help_embed_for_key(key: &str) -> CreateEmbed {
    match key {
        "super" => CreateEmbed::new()
            .title("👑 Super Admin Commands")
            .description("Tournament lifecycle & rulebook configuration.")
            .field(
                "/tournament",
                "`create` • `configure` • `set-rules` • `set-districts` • `set-windows`\n\
                 `set-status` • `add-admin` • `remove-admin` • `seed-bracket` • `advance-bracket`\n\
                 `clone` • `health` • `archive` • `delete`",
                false,
            )
            .color(Colour::RED),
        "admin" => CreateEmbed::new()
            .title("🛡️ Tournament Admin Commands")
            .field(
                "/match",
                "`create` • `schedule` • `start` • `set-order` • `end` • `set-first-attacker` • `timer` • `delete`",
                false,
            )
            .field(
                "/attack",
                "`log-hit` (auto team) • `log-district` • `edit` • `undo` • `set-attacker` • `warn` • `penalty`",
                false,
            )
            .field("/base", "`send` • `status` (full PNG matrix) • `remind` • `reset-reminder`", false)
            .field("/team", "`approve` • `reject` • `edit` • `set-role` • `announce` • `delete`", false)
            .field(
                "/qualifier",
                "`queue` • `set-bases` • `session-start` (15m/25m) • `submit` (Atk/Def modal) • `resolve-tie` • `finalize`",
                false,
            )
            .color(Colour::GOLD),
        "leader" => CreateEmbed::new()
            .title("🏅 Team Leader & Co-Leader Commands")
            .field("/team", "`create` • `edit` • `set-role` • `roster-add` • `roster-remove` • `logo`", false)
            .field("/match", "`ban` • `propose` (interactive schedule) • `next-district` • `report`", false)
            .field("/base", "`submit` • `submit-bulk` • `save-vault` • `reuse` • `view` • `status`", false)
            .field("/qualifier", "`ready` (clan tag & preferred slot registration)", false)
            .color(Colour::TEAL),
        "participant" => CreateEmbed::new()
            .title("🎮 Participant Commands")
            .field("/match & /base", "`/match list` • `/match next-district` • `/match report` • `/attack hits` • `/base status` • `/base view`", false)
            .field("/qualifier", "`/qualifier leaderboard` • `/qualifier team-info` • `/qualifier district-lb`", false)
            .field("/timezone", "`/timezone set` (IANA/IST/EST/DST) • `/timezone get` • `/timezone match-grid`", false)
            .color(Colour::DARK_GREEN),
        "defensive" => CreateEmbed::new()
            .title("🛡️ Defensive Mode Rulebook Quick-Ref")
            .description("How Defensive Clan Capital tournaments operate:")
            .field(
                "Qualifiers (Top 8 Advance)",
                "• **Attacking (Top 5):** Organizer bases (CH9 WV+Peak 15m -> BL/GQ/SP/GM 25m). Ranked highest score.\n\
                 • **Defending (Top 3):** Team bases (BC, BW, DC) attacked by organizers. Ranked lowest score.\n\
                 • Dual participants keep only their higher-ranking leaderboard track (exact rank ties resolved by admin discretion).",
                false,
            )
            .field(
                "Bans, Deadlines & Attack Order",
                "• **Bans:** 1 district ban within 24h of match creation (supports blind bans & no consecutive repeats; Finals have all 9 districts).\n\
                 • **Deadlines:** 5h before RW start (RW matches) or 2h prior (normal). Later submitter attacks first.\n\
                 • **Match Play:** CH9 Peak (3 hits, 3rd exempt from 6-hit cap) -> CH9 WV -> Team order (default BC->GM). Disconnect cap: 2★ max - 0.025 (2.075 max).",
                false,
            )
            .color(Colour::ORANGE),
        _ => CreateEmbed::new()
            .title("📖 Public Commands")
            .field("/tournament", "`list` • `info` • `current` • `admins` • `bracket` (with PNG)", false)
            .field("/team", "`list` • `info` • `roster`", false)
            .field(
                "/stats",
                "`district-team` • `district-log` • `district-player` • `tournament`\n\
                 `player` • `player-log` • `team` • `team-log` • `match-detail`\n\
                 `global-player` • `global-team` • `export` (CSV/JSON)",
                false,
            )
            .color(Colour::BLURPLE),
    }
}

/// Interactive command reference tailored to your role
#[poise::command(slash_command)]
pub async fn help(
    ctx: Context<'_>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(false);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }

    let uid = ctx.author().id.get() as i64;
    let is_super = tournaments::is_super_admin(&ctx.data().pool, uid)
        .await
        .unwrap_or(false);
    let mut is_t_admin = false;
    let mut is_leader = false;
    let mut is_participant = false;

    if let Some(gid) = ctx.guild_id() {
        let g64 = gid.get() as i64;
        is_t_admin = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(
                SELECT 1 FROM tournament_admins ta
                JOIN tournaments t ON t.id = ta.tournament_id
                WHERE ta.user_id = $1 AND t.server_id = $2 AND t.is_deleted = FALSE
             )",
        )
        .bind(uid)
        .bind(g64)
        .fetch_one(&ctx.data().pool)
        .await
        .unwrap_or(false);

        is_leader = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(
                SELECT 1 FROM team_members tm
                JOIN teams te ON te.id = tm.team_id
                JOIN tournaments t ON t.id = te.tournament_id
                WHERE tm.user_id = $1 AND t.server_id = $2 AND t.is_deleted = FALSE
                  AND tm.role IN ('leader', 'sudo')
             )",
        )
        .bind(uid)
        .bind(g64)
        .fetch_one(&ctx.data().pool)
        .await
        .unwrap_or(false);

        is_participant = is_leader
            || sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(
                    SELECT 1 FROM team_members tm
                    JOIN teams te ON te.id = tm.team_id
                    JOIN tournaments t ON t.id = te.tournament_id
                    WHERE tm.user_id = $1 AND t.server_id = $2 AND t.is_deleted = FALSE
                 )",
            )
            .bind(uid)
            .bind(g64)
            .fetch_one(&ctx.data().pool)
            .await
            .unwrap_or(false);
    }

    let mut pages = vec![
        ("public", "Public Commands", '📖'),
        ("defensive", "Defensive Mode Rules", '🛡'),
    ];
    if is_participant || is_t_admin || is_super {
        pages.push(("participant", "Participant Commands", '🎮'));
    }
    if is_leader || is_t_admin || is_super {
        pages.push(("leader", "Team Leader Commands", '🏅'));
    }
    if is_t_admin || is_super {
        pages.push(("admin", "Tournament Admin", '⚙'));
    }
    if is_super {
        pages.push(("super", "Super Admin", '👑'));
    }

    let default_key = pages.last().map(|p| p.0).unwrap_or("public");
    let embed = help_embed_for_key(default_key);

    if pages.len() <= 1 {
        return send_embed(ctx, embed, eph).await;
    }

    let opts: Vec<CreateSelectMenuOption> = pages
        .into_iter()
        .map(|(k, lbl, em)| CreateSelectMenuOption::new(lbl, k).emoji(em))
        .collect();
    let menu = CreateSelectMenu::new(
        "mt:help:select",
        CreateSelectMenuKind::String { options: opts },
    )
    .placeholder("Choose a help section…");

    ctx.send(
        CreateReply::default()
            .embed(embed)
            .components(vec![serenity::all::CreateActionRow::SelectMenu(menu)])
            .ephemeral(eph),
    )
    .await?;

    Ok(())
}
