use std::collections::HashSet;

use serenity::all::{
    ChannelId, ChannelType, Colour, CreateAttachment, CreateChannel, CreateEmbed, CreateMessage,
    EditRole, GuildId, Http, PermissionOverwrite, PermissionOverwriteType, Permissions, RoleId,
    UserId,
};
use sqlx::PgPool;
use tracing::{info, warn};

use crate::db::models::{MatchRow, Team, Tournament, TournamentSettings};
use crate::db::queries::{bases, matches, teams};
use crate::domain::districts::{district_abbr, district_name};
use crate::domain::text::{to_bold_serif, to_sans_serif_bold};
use crate::error::{BotError, BotResult};
use crate::services::cloudinary::{detect_image_mime_and_ext, download_image_bytes};

/// Translate Discord REST permission / role hierarchy failures into actionable admin guidance.
pub fn explain_discord_perm_error(action: &str, err: &serenity::Error) -> String {
    let msg = err.to_string();
    if msg.contains("50013") || msg.contains("Missing Permissions") || msg.contains("403") {
        format!(
            "⚠️ **{action}**: Discord denied permissions (`50013`). Verify the bot role has `Manage Roles` & `Manage Channels` and is positioned **above** tournament/team roles in **Server Settings → Roles**."
        )
    } else if msg.contains("50001") || msg.contains("Missing Access") {
        format!(
            "⚠️ **{action}**: Bot lacks access (`50001`). Ensure the bot can view the category/channel."
        )
    } else {
        format!("⚠️ **{action}**: `{msg}`")
    }
}

#[derive(Debug, Default)]
pub struct InfraIds {
    pub admin_category_id: i64,
    pub matches_category_id: i64,
    pub teams_category_id: i64,
    pub updates_category_id: i64,
    pub admin_log_channel_id: i64,
    pub admin_image_channel_id: i64,
    pub admin_chat_channel_id: i64,
    pub announcements_channel_id: i64,
    pub results_channel_id: i64,
    pub teams_channel_id: i64,
    pub admin_role_id: i64,
    pub participant_role_id: i64,
}

/// Create Discord roles, categories, and channels for a newly created tournament.
pub async fn create_tournament_infrastructure(
    http: &Http,
    pool: &PgPool,
    guild_id: GuildId,
    tournament_id: i32,
    tournament_name: &str,
    initials: &str,
) -> BotResult<InfraIds> {
    let bold_initials = to_bold_serif(initials);
    let everyone = RoleId::new(guild_id.get());

    let admin_role = guild_id
        .create_role(
            http,
            EditRole::new()
                .name(format!("{bold_initials}-admin"))
                .colour(Colour::RED),
        )
        .await?;

    let participant_role = guild_id
        .create_role(
            http,
            EditRole::new()
                .name(format!("{bold_initials}-participant"))
                .colour(Colour::BLUE),
        )
        .await?;

    // 1. Admin Category
    let admin_cat = guild_id
        .create_channel(
            http,
            CreateChannel::new(format!("{bold_initials}-admin"))
                .kind(ChannelType::Category)
                .permissions(vec![
                    PermissionOverwrite {
                        allow: Permissions::empty(),
                        deny: Permissions::VIEW_CHANNEL,
                        kind: PermissionOverwriteType::Role(everyone),
                    },
                    PermissionOverwrite {
                        allow: Permissions::VIEW_CHANNEL
                            | Permissions::SEND_MESSAGES
                            | Permissions::MANAGE_MESSAGES,
                        deny: Permissions::empty(),
                        kind: PermissionOverwriteType::Role(admin_role.id),
                    },
                ]),
        )
        .await?;

    let admin_log = create_text_ch(http, guild_id, "admin-log", admin_cat.id, vec![]).await?;
    let admin_images = create_text_ch(http, guild_id, "admin-images", admin_cat.id, vec![]).await?;
    let admin_chat = create_text_ch(http, guild_id, "admin-chat", admin_cat.id, vec![]).await?;

    // 2. Matches Category
    let matches_cat = guild_id
        .create_channel(
            http,
            CreateChannel::new(format!("{bold_initials}-matches"))
                .kind(ChannelType::Category)
                .permissions(vec![
                    PermissionOverwrite {
                        allow: Permissions::empty(),
                        deny: Permissions::VIEW_CHANNEL,
                        kind: PermissionOverwriteType::Role(everyone),
                    },
                    PermissionOverwrite {
                        allow: Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES,
                        deny: Permissions::empty(),
                        kind: PermissionOverwriteType::Role(participant_role.id),
                    },
                    PermissionOverwrite {
                        allow: Permissions::VIEW_CHANNEL
                            | Permissions::SEND_MESSAGES
                            | Permissions::MANAGE_MESSAGES
                            | Permissions::MANAGE_CHANNELS,
                        deny: Permissions::empty(),
                        kind: PermissionOverwriteType::Role(admin_role.id),
                    },
                ]),
        )
        .await?;

    // 3. Teams Category
    let teams_cat = guild_id
        .create_channel(
            http,
            CreateChannel::new(format!("{bold_initials}-teams"))
                .kind(ChannelType::Category)
                .permissions(vec![
                    PermissionOverwrite {
                        allow: Permissions::empty(),
                        deny: Permissions::VIEW_CHANNEL,
                        kind: PermissionOverwriteType::Role(everyone),
                    },
                    PermissionOverwrite {
                        allow: Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES,
                        deny: Permissions::empty(),
                        kind: PermissionOverwriteType::Role(participant_role.id),
                    },
                    PermissionOverwrite {
                        allow: Permissions::VIEW_CHANNEL
                            | Permissions::SEND_MESSAGES
                            | Permissions::MANAGE_MESSAGES
                            | Permissions::MANAGE_CHANNELS,
                        deny: Permissions::empty(),
                        kind: PermissionOverwriteType::Role(admin_role.id),
                    },
                ]),
        )
        .await?;

    // 4. Updates Category (publicly readable, admin-only write)
    let updates_cat = guild_id
        .create_channel(
            http,
            CreateChannel::new(format!("{bold_initials}-updates"))
                .kind(ChannelType::Category)
                .permissions(vec![
                    PermissionOverwrite {
                        allow: Permissions::VIEW_CHANNEL,
                        deny: Permissions::SEND_MESSAGES,
                        kind: PermissionOverwriteType::Role(everyone),
                    },
                    PermissionOverwrite {
                        allow: Permissions::VIEW_CHANNEL
                            | Permissions::SEND_MESSAGES
                            | Permissions::MANAGE_MESSAGES,
                        deny: Permissions::empty(),
                        kind: PermissionOverwriteType::Role(admin_role.id),
                    },
                ]),
        )
        .await?;

    let matches_ch = create_text_ch(http, guild_id, "matches", updates_cat.id, vec![]).await?;
    let results_ch = create_text_ch(http, guild_id, "results", updates_cat.id, vec![]).await?;
    let teams_ch = create_text_ch(http, guild_id, "teams", updates_cat.id, vec![]).await?;

    let ids = InfraIds {
        admin_category_id: admin_cat.id.get() as i64,
        matches_category_id: matches_cat.id.get() as i64,
        teams_category_id: teams_cat.id.get() as i64,
        updates_category_id: updates_cat.id.get() as i64,
        admin_log_channel_id: admin_log.get() as i64,
        admin_image_channel_id: admin_images.get() as i64,
        admin_chat_channel_id: admin_chat.get() as i64,
        announcements_channel_id: matches_ch.get() as i64,
        results_channel_id: results_ch.get() as i64,
        teams_channel_id: teams_ch.get() as i64,
        admin_role_id: admin_role.id.get() as i64,
        participant_role_id: participant_role.id.get() as i64,
    };

    sqlx::query(
        "UPDATE tournament_settings
         SET admin_category_id = $1,
             admin_log_channel_id = $2,
             admin_image_channel_id = $3,
             admin_chat_channel_id = $4,
             matches_category_id = $5,
             teams_category_id = $6,
             updates_category_id = $7,
             admin_role_id = $8,
             participant_role_id = $9,
             teams_channel_id = $10,
             announcements_channel_id = $11,
             results_channel_id = $12,
             updated_at = NOW()
         WHERE tournament_id = $13",
    )
    .bind(ids.admin_category_id)
    .bind(ids.admin_log_channel_id)
    .bind(ids.admin_image_channel_id)
    .bind(ids.admin_chat_channel_id)
    .bind(ids.matches_category_id)
    .bind(ids.teams_category_id)
    .bind(ids.updates_category_id)
    .bind(ids.admin_role_id)
    .bind(ids.participant_role_id)
    .bind(ids.teams_channel_id)
    .bind(ids.announcements_channel_id)
    .bind(ids.results_channel_id)
    .bind(tournament_id)
    .execute(pool)
    .await?;

    info!(
        tournament_name,
        tournament_id, "Discord infrastructure created"
    );
    Ok(ids)
}

async fn create_text_ch(
    http: &Http,
    guild_id: GuildId,
    name: &str,
    category: ChannelId,
    overwrites: Vec<PermissionOverwrite>,
) -> BotResult<ChannelId> {
    let mut builder = CreateChannel::new(name)
        .kind(ChannelType::Text)
        .category(category);
    if !overwrites.is_empty() {
        builder = builder.permissions(overwrites);
    }
    let ch = guild_id.create_channel(http, builder).await?;
    Ok(ch.id)
}

/// Unified team approval (used identically by `/team approve` and the persistent Approve button).
/// Creates the team role, assigns roles to roster members, creates private team channel with overwrites,
/// updates DB, and posts a helpful CoC tournament onboarding embed.
pub async fn finalize_team_approval(
    http: &Http,
    pool: &PgPool,
    guild_id: GuildId,
    tournament: &Tournament,
    settings: &TournamentSettings,
    team: &Team,
    approved_by: i64,
) -> BotResult<(Option<ChannelId>, Option<RoleId>, Vec<String>)> {
    if team.is_approved {
        return Err(BotError::Validation(format!(
            "Team **{}** is already approved.",
            team.name
        )));
    }

    let mut perm_warnings = Vec::new();
    let members = teams::list_team_members(pool, team.id).await?;
    let raw_role_name: String = format!(
        "{}-team-{}",
        tournament.initials,
        team.name.replace(' ', "-")
    )
    .chars()
    .take(100)
    .collect();

    let team_role_id = match guild_id
        .create_role(
            http,
            EditRole::new().name(raw_role_name).colour(Colour::BLURPLE),
        )
        .await
    {
        Ok(r) => Some(r.id),
        Err(e) => {
            warn!(error = %e, team = %team.name, "Failed creating team role");
            perm_warnings.push(explain_discord_perm_error(
                &format!("Create role for `{}`", team.name),
                &e,
            ));
            None
        }
    };

    let participant_role_id = settings
        .participant_role_id
        .map(|id| RoleId::new(id as u64));

    for m in &members {
        let uid = UserId::new(m.user_id as u64);
        if let Some(tr) = team_role_id
            && let Err(e) = http
                .add_member_role(guild_id, uid, tr, Some("Team approved"))
                .await
        {
            perm_warnings.push(explain_discord_perm_error(
                &format!("Assign team role to <@{}>", m.user_id),
                &e,
            ));
        }
        if let Some(pr) = participant_role_id
            && let Err(e) = http
                .add_member_role(guild_id, uid, pr, Some("Tournament participant"))
                .await
        {
            perm_warnings.push(explain_discord_perm_error(
                &format!("Assign participant role to <@{}>", m.user_id),
                &e,
            ));
        }
    }

    let mut team_channel_id = None;
    if let Some(cat_id) = settings.teams_category_id {
        let raw_ch = format!("{}-{}", team.name.replace(' ', "-"), tournament.initials);
        let ch_name: String = to_bold_serif(&raw_ch).chars().take(100).collect();

        let mut overwrites = vec![PermissionOverwrite {
            allow: Permissions::empty(),
            deny: Permissions::VIEW_CHANNEL,
            kind: PermissionOverwriteType::Role(RoleId::new(guild_id.get())),
        }];
        if let Some(pr) = participant_role_id {
            overwrites.push(PermissionOverwrite {
                allow: Permissions::empty(),
                deny: Permissions::VIEW_CHANNEL,
                kind: PermissionOverwriteType::Role(pr),
            });
        }
        if let Some(tr) = team_role_id {
            overwrites.push(PermissionOverwrite {
                allow: Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES,
                deny: Permissions::empty(),
                kind: PermissionOverwriteType::Role(tr),
            });
        }
        if let Some(ar_id) = settings.admin_role_id {
            overwrites.push(PermissionOverwrite {
                allow: Permissions::VIEW_CHANNEL
                    | Permissions::SEND_MESSAGES
                    | Permissions::MANAGE_MESSAGES,
                deny: Permissions::empty(),
                kind: PermissionOverwriteType::Role(RoleId::new(ar_id as u64)),
            });
        }

        let ch = create_text_ch(
            http,
            guild_id,
            &ch_name,
            ChannelId::new(cat_id as u64),
            overwrites,
        )
        .await?;
        team_channel_id = Some(ch);

        let roster_lines: Vec<String> = members
            .iter()
            .map(|m| {
                let icon = match m.role.as_str() {
                    "leader" => "👑",
                    "sudo" => "⚡",
                    _ => "👤",
                };
                format!("{icon} <@{}> ({})", m.user_id, m.role)
            })
            .collect();

        let mode_note = if tournament.is_defensive() {
            format!(
                "• **Format:** Defensive Clan Capital ({}-hit Capital Peak, max {} hits/player)\n\
                 • **Qualifiers:** Attacking (Top {}) & Defending (Top {}) — {} teams qualify\n\
                 • **Bans:** Use `/match ban` within {}h of match creation (no consecutive repeats)\n\
                 • **Base Deadlines:** {}h before Raid Weekend start or {}h before normal matches",
                settings.peak_hits,
                settings.max_hits_per_player.unwrap_or(6),
                settings.attacking_qualifier_slots,
                settings.defending_qualifier_slots,
                settings.qualified_team_count,
                settings.ban_window_hours,
                settings.weekend_base_deadline_hours,
                settings.normal_base_deadline_hours,
            )
        } else {
            format!(
                "• **Format:** Offensive Clan Capital ({} hits/district)\n\
                 • **Base Deadlines:** {}h before Raid Weekend start or {}h before normal matches",
                settings.default_district_hits,
                settings.weekend_base_deadline_hours,
                settings.normal_base_deadline_hours,
            )
        };

        let mut welcome = CreateEmbed::new()
            .title(format!("🛡️ Welcome, {}!", to_sans_serif_bold(&team.name)))
            .description(format!(
                "Your registration for **{}** ({}) is **approved**!\nThis is your private team headquarters.",
                tournament.name,
                tournament.kind().display_label()
            ))
            .color(Colour::DARK_GREEN)
            .field("Roster", roster_lines.join("\n"), false)
            .field("Tournament Rules", mode_note, false)
            .field(
                "Quick Commands",
                "`/base submit` • `/base status` • `/match ban` • `/timezone set` • `/help`",
                false,
            );

        if let Some(tag) = &team.clan_tag {
            welcome = welcome.field("Clan Tag", tag, true);
        }

        let ping = team_role_id
            .map(|r| format!("<@&{}>", r.get()))
            .unwrap_or_default();
        if let Err(e) = ch
            .send_message(http, CreateMessage::new().content(ping).embed(welcome))
            .await
        {
            perm_warnings.push(explain_discord_perm_error("Post team welcome message", &e));
        }
    }

    sqlx::query(
        "UPDATE teams
         SET is_approved = TRUE,
             approval_status = 'approved',
             approved_by = $1,
             approved_at = NOW(),
             role_id = $2,
             channel_id = $3
         WHERE id = $4",
    )
    .bind(approved_by)
    .bind(team_role_id.map(|r| r.get() as i64))
    .bind(team_channel_id.map(|c| c.get() as i64))
    .bind(team.id)
    .execute(pool)
    .await?;

    Ok((team_channel_id, team_role_id, perm_warnings))
}

pub async fn announce_team_in_updates(
    http: &Http,
    pool: &PgPool,
    tournament: &Tournament,
    settings: &TournamentSettings,
    team: &Team,
) -> BotResult<bool> {
    let Some(ch_id) = settings.teams_channel_id else {
        return Ok(false);
    };
    let members = teams::list_team_members(pool, team.id).await?;
    let roster_text: String = members
        .iter()
        .map(|m| {
            let icon = match m.role.as_str() {
                "leader" => "👑",
                "sudo" => "⚡",
                _ => "👤",
            };
            format!("{icon} <@{}>", m.user_id)
        })
        .collect::<Vec<_>>()
        .join("\n");

    let mut embed = CreateEmbed::new()
        .title(format!(
            "📣 Team Registered: {}",
            to_sans_serif_bold(&team.name)
        ))
        .description(format!(
            "**{}** has entered **{}** ({}).",
            team.name,
            tournament.name,
            tournament.kind().display_label()
        ))
        .color(Colour::DARK_GREEN)
        .field(
            "Roster",
            if roster_text.is_empty() {
                "No members listed".to_string()
            } else {
                roster_text
            },
            false,
        );

    if let Some(cid) = team.channel_id {
        embed = embed.field("Team HQ", format!("<#{cid}>"), true);
    }
    if let Some(tag) = &team.clan_tag {
        embed = embed.field("Clan Tag", tag, true);
    }
    if let Some(url) = &team.logo_url {
        embed = embed.image(url);
    }

    ChannelId::new(ch_id as u64)
        .send_message(http, CreateMessage::new().embed(embed))
        .await?;
    Ok(true)
}

/// Deliver one team's submitted active-district base screenshots (without links!) to the opposing attacking team.
#[allow(clippy::too_many_arguments)]
pub async fn deliver_team_bases_screenshots(
    http: &Http,
    pool: &PgPool,
    client: &reqwest::Client,
    tournament: &Tournament,
    settings: &TournamentSettings,
    match_row: &MatchRow,
    defending_team: &Team,
    attacking_team: &Team,
    target_channel: ChannelId,
) -> BotResult<(usize, usize, Vec<i32>)> {
    let (active_districts, _) =
        matches::get_active_districts_for_match(pool, match_row.id, settings).await?;
    let active_set: HashSet<i32> = active_districts.iter().copied().collect();

    let all_bases = bases::get_bases_for_team_match(pool, defending_team.id, match_row.id).await?;
    let active_bases: Vec<_> = all_bases
        .into_iter()
        .filter(|b| active_set.contains(&b.district))
        .collect();

    if active_bases.is_empty() {
        return Ok((0, active_districts.len(), vec![]));
    }

    let ordered_districts =
        matches::effective_district_order(match_row, settings, &active_districts);
    let order_str = ordered_districts
        .iter()
        .map(|&d| district_abbr(d))
        .collect::<Vec<_>>()
        .join(" → ");

    let mut attachments = Vec::new();
    let mut failed = Vec::new();
    for b in &active_bases {
        if b.screenshot_url.trim().is_empty() {
            failed.push(b.district);
            continue;
        }
        match download_image_bytes(client, &b.screenshot_url).await {
            Ok(bytes) => {
                let (_, ext) = detect_image_mime_and_ext(&bytes, &b.screenshot_url);
                let fname = format!(
                    "{:02}_{}.{}",
                    b.district,
                    district_name(b.district)
                        .replace(' ', "_")
                        .replace('\'', ""),
                    ext
                );
                attachments.push(CreateAttachment::bytes(bytes, fname));
            }
            Err(e) => {
                warn!(error = %e, district = b.district, "Failed downloading base screenshot");
                failed.push(b.district);
            }
        }
    }

    if attachments.is_empty() {
        return Ok((0, active_bases.len(), failed));
    }

    let first_attacker_label = match match_row.first_attacker_team_id {
        Some(fid) if fid == attacking_team.id => "**Your team attacks FIRST.**",
        Some(_) => "**Opponent attacks FIRST.**",
        None => "First attacker: TBD by admin.",
    };

    let ping = attacking_team
        .role_id
        .map(|r| format!("<@&{r}> "))
        .unwrap_or_default();

    let header = if tournament.is_defensive() {
        format!(
            "{ping}🎯 **Match #{} Targets — {} Bases to Attack**\n\
             {first_attacker_label}\n\
             • **Attack Order:** `{order_str}` (CH9 Peak {} hits → CH9 WV → announce next district in clan chat before finishing current)\n\
             • **Prep Timers:** {}m initial FC • {}m follow-up hit (-{} penalty if late & reported)\n\
             • **Limits:** {} hits/player (Peak 3rd hit exempt) • Screenshots only",
            match_row.id,
            defending_team.name,
            settings.peak_hits,
            settings.fc_prep_minutes,
            settings.next_hit_prep_minutes,
            crate::domain::scoring::format_thousandths(settings.prep_penalty_thousandths),
            settings.max_hits_per_player.unwrap_or(6),
        )
    } else {
        format!(
            "{ping}🎯 **Match #{} Targets — {} Bases to Attack**\n\
             Active districts: `{order_str}`",
            match_row.id, defending_team.name
        )
    };

    // Discord allows up to 10 attachments per message (max 9 districts fits cleanly in 1 message).
    let mut msg = CreateMessage::new().content(header);
    for att in attachments.drain(..) {
        msg = msg.add_file(att);
    }
    target_channel.send_message(http, msg).await?;

    Ok((
        active_bases.len().saturating_sub(failed.len()),
        active_districts.len(),
        failed,
    ))
}

pub async fn send_admin_log(http: &Http, settings: &TournamentSettings, embed: CreateEmbed) {
    if let Some(cid) = settings.admin_log_channel_id
        && let Err(e) = ChannelId::new(cid as u64)
            .send_message(http, CreateMessage::new().embed(embed))
            .await
    {
        warn!(error = %e, channel_id = cid, "Failed posting to #admin-log");
    }
}

/// Lock tournament team/match channels read-only (and optionally move into an Archive category).
pub async fn archive_tournament_channels(
    http: &Http,
    pool: &PgPool,
    guild_id: GuildId,
    tournament: &Tournament,
    settings: &TournamentSettings,
) -> BotResult<(usize, Vec<String>)> {
    use serenity::all::EditChannel;

    let mut warnings = Vec::new();
    let everyone = RoleId::new(guild_id.get());
    let archive_cat = if let Some(cid) = settings.archive_category_id {
        Some(ChannelId::new(cid as u64))
    } else {
        let mut ows = vec![PermissionOverwrite {
            allow: Permissions::VIEW_CHANNEL,
            deny: Permissions::SEND_MESSAGES,
            kind: PermissionOverwriteType::Role(everyone),
        }];
        if let Some(ar) = settings.admin_role_id {
            ows.push(PermissionOverwrite {
                allow: Permissions::VIEW_CHANNEL
                    | Permissions::SEND_MESSAGES
                    | Permissions::MANAGE_CHANNELS,
                deny: Permissions::empty(),
                kind: PermissionOverwriteType::Role(RoleId::new(ar as u64)),
            });
        }
        match guild_id
            .create_channel(
                http,
                CreateChannel::new(format!("{}-archive", to_bold_serif(&tournament.initials)))
                    .kind(ChannelType::Category)
                    .permissions(ows),
            )
            .await
        {
            Ok(c) => {
                let _ = sqlx::query(
                    "UPDATE tournament_settings SET archive_category_id = $1 WHERE tournament_id = $2",
                )
                .bind(c.id.get() as i64)
                .bind(tournament.id)
                .execute(pool)
                .await;
                Some(c.id)
            }
            Err(e) => {
                warnings.push(explain_discord_perm_error("Create archive category", &e));
                None
            }
        }
    };

    let team_ch_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT channel_id FROM teams WHERE tournament_id = $1 AND channel_id IS NOT NULL",
    )
    .bind(tournament.id)
    .fetch_all(pool)
    .await?;

    let match_ch_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT match_channel_id FROM matches WHERE tournament_id = $1 AND match_channel_id IS NOT NULL",
    )
    .bind(tournament.id)
    .fetch_all(pool)
    .await?;

    let mut archived_count = 0usize;
    for raw_cid in team_ch_ids.into_iter().chain(match_ch_ids) {
        let ch = ChannelId::new(raw_cid as u64);
        let mut edit = EditChannel::new();
        if let Some(cat) = archive_cat {
            edit = edit.category(cat);
        }
        if let Some(pr) = settings.participant_role_id {
            edit = edit.permissions(vec![
                PermissionOverwrite {
                    allow: Permissions::empty(),
                    deny: Permissions::SEND_MESSAGES,
                    kind: PermissionOverwriteType::Role(RoleId::new(pr as u64)),
                },
                PermissionOverwrite {
                    allow: Permissions::empty(),
                    deny: Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES,
                    kind: PermissionOverwriteType::Role(everyone),
                },
            ]);
        }
        match ch.edit(http, edit).await {
            Ok(_) => archived_count += 1,
            Err(e) => warnings.push(explain_discord_perm_error(
                &format!("Archive <#{raw_cid}>"),
                &e,
            )),
        }
    }

    Ok((archived_count, warnings))
}
