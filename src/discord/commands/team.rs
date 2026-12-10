use serenity::all::{
    ButtonStyle, ChannelId, Colour, CreateActionRow, CreateButton, CreateEmbed, CreateMessage,
    EditChannel, EditRole, RoleId, User,
};

use crate::db::queries::{teams, tournaments};
use crate::discord::messages::{err_embed, info_embed, ok_embed};
use crate::discord::{
    Context, ac_team, ac_tournament, require_guild, require_tournament_admin, send_embed,
};
use crate::domain::text::{to_bold_serif, to_sans_serif_bold};
use crate::error::{BotError, BotResult};
use crate::services::cloudinary::{download_image_bytes, upload_bytes_to_cloudinary};
use crate::services::infrastructure::{
    announce_team_in_updates, explain_discord_perm_error, finalize_team_approval,
};

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum TeamStatusFilterArg {
    #[name = "all"]
    All,
    #[name = "pending"]
    Pending,
    #[name = "approved"]
    Approved,
    #[name = "rejected"]
    Rejected,
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum RosterRoleArg {
    #[name = "leader"]
    Leader,
    #[name = "sudo"]
    Sudo,
    #[name = "member"]
    Member,
}

impl RosterRoleArg {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Leader => "leader",
            Self::Sudo => "sudo",
            Self::Member => "member",
        }
    }
}

#[poise::command(
    slash_command,
    guild_only,
    subcommands(
        "create",
        "approve",
        "reject",
        "edit",
        "set_role",
        "roster_add",
        "roster_remove",
        "roster",
        "logo",
        "announce",
        "list",
        "info",
        "delete"
    ),
    subcommand_required
)]
pub async fn team(_ctx: Context<'_>) -> BotResult<()> {
    Ok(())
}

#[allow(clippy::too_many_arguments)]
/// Phase 1: Submit a team registration for admin approval (Leader or Admin)
#[poise::command(slash_command)]
pub async fn create(
    ctx: Context<'_>,
    #[description = "Team name"] name: String,
    #[description = "Team leader (defaults to you)"] leader: Option<User>,
    #[description = "Member 1"] member1: Option<User>,
    #[description = "Member 2"] member2: Option<User>,
    #[description = "Member 3"] member3: Option<User>,
    #[description = "Member 4"] member4: Option<User>,
    #[description = "Member 5"] member5: Option<User>,
    #[description = "Optional Clash of Clans clan tag (e.g. #2PP...)"] clan_tag: Option<String>,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(false);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }

    let guild_id = require_guild(ctx)?;
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        Some(guild_id.get() as i64),
        false,
    )
    .await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;

    let caller_id = ctx.author().id.get() as i64;
    let is_admin = tournaments::is_admin_or_super(&ctx.data().pool, caller_id, t.id).await?;
    if !is_admin && !matches!(t.status.as_str(), "registration" | "qualifier" | "setup") {
        return Err(BotError::Validation(format!(
            "Registration is closed while tournament is `{}` (admins can still register teams).",
            t.status
        )));
    }

    let leader_user = leader.as_ref().unwrap_or_else(|| ctx.author());
    let leader_id = leader_user.id.get() as i64;
    let extra_ids: Vec<i64> = [member1, member2, member3, member4, member5]
        .into_iter()
        .flatten()
        .map(|u| u.id.get() as i64)
        .collect();

    let (team, all_ids) = teams::submit_team_registration(
        &ctx.data().pool,
        t.id,
        &s,
        &name,
        leader_id,
        &extra_ids,
        clan_tag.as_deref(),
        caller_id,
    )
    .await?;

    ctx.data().caches.invalidate_autocomplete().await;

    let roster_lines: Vec<String> = all_ids
        .iter()
        .enumerate()
        .map(|(i, uid)| {
            if i == 0 {
                format!("👑 Leader: <@{uid}>")
            } else {
                format!("👤 Member {i}: <@{uid}>")
            }
        })
        .collect();

    // Post Phase 2 approval card to #admin-log with persistent Approve/Reject buttons
    if let Some(log_ch_id) = s.admin_log_channel_id {
        let mut log_embed = CreateEmbed::new()
            .title(format!("🆕 Team Pending Approval: {}", to_sans_serif_bold(&team.name)))
            .description(format!(
                "**Tournament:** {} (`{}`)\n**Submitted By:** <@{caller_id}>\n**Size:** {} player(s)",
                t.name,
                t.initials,
                all_ids.len()
            ))
            .field("Roster", roster_lines.join("\n"), false)
            .color(Colour::BLUE);
        if let Some(tag) = &team.clan_tag {
            log_embed = log_embed.field("Clan Tag", tag, true);
        }

        let buttons = vec![CreateActionRow::Buttons(vec![
            CreateButton::new(format!("mt:team_approve:{}", team.id))
                .label("✅ Approve Team")
                .style(ButtonStyle::Success),
            CreateButton::new(format!("mt:team_reject:{}", team.id))
                .label("❌ Reject")
                .style(ButtonStyle::Danger),
        ])];

        let _ = ChannelId::new(log_ch_id as u64)
            .send_message(
                ctx.http(),
                CreateMessage::new().embed(log_embed).components(buttons),
            )
            .await;
    }

    send_embed(
        ctx,
        ok_embed(
            format!("Team Submitted — {}", team.name),
            format!(
                "Your registration for **{}** is **pending admin approval**.\nOnce an admin approves it, your private team channel and roles will be created automatically.\n\n**Roster ({}):**\n{}",
                t.name,
                all_ids.len(),
                roster_lines.join("\n")
            ),
        ),
        eph,
    )
    .await
}

/// Phase 2: Approve a pending team registration (Tournament Admin)
#[poise::command(slash_command)]
pub async fn approve(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team"]
    team_name: String,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(false);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let guild_id = require_guild(ctx)?;
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        Some(guild_id.get() as i64),
        false,
    )
    .await?;
    require_tournament_admin(ctx, t.id, &t.name).await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let team = teams::get_team_by_name(&ctx.data().pool, t.id, &team_name).await?;

    let (ch_opt, role_opt, warnings) = finalize_team_approval(
        ctx.http(),
        &ctx.data().pool,
        guild_id,
        &t,
        &s,
        &team,
        ctx.author().id.get() as i64,
    )
    .await?;

    ctx.data().caches.invalidate_autocomplete().await;
    let ch_str = ch_opt
        .map(|c| format!("<#{}>", c.get()))
        .unwrap_or("Not created".into());
    let role_str = role_opt
        .map(|r| format!("<@&{}>", r.get()))
        .unwrap_or("Not created".into());
    let warn_note = if warnings.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", warnings.join("\n"))
    };
    send_embed(
        ctx,
        ok_embed(
            format!("Team Approved — {}", team.name),
            format!("**Channel:** {ch_str}\n**Role:** {role_str}\nMembers assigned team & participant roles.{warn_note}"),
        ),
        eph,
    )
    .await
}

/// Reject a pending team registration (Tournament Admin)
#[poise::command(slash_command)]
pub async fn reject(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team"]
    team_name: String,
    #[description = "Reason for rejection"] reason: Option<String>,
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
    require_tournament_admin(ctx, t.id, &t.name).await?;
    let team = teams::get_team_by_name(&ctx.data().pool, t.id, &team_name).await?;
    if team.is_approved {
        return Err(BotError::Validation(
            "Approved teams cannot be rejected — use `/team delete` instead.".into(),
        ));
    }

    sqlx::query("UPDATE teams SET approval_status = 'rejected' WHERE id = $1")
        .bind(team.id)
        .execute(&ctx.data().pool)
        .await?;
    ctx.data().caches.invalidate_autocomplete().await;

    send_embed(
        ctx,
        ok_embed(
            "Team Rejected",
            format!(
                "**{}** was rejected.{}",
                team.name,
                reason
                    .map(|r| format!("\n**Reason:** {r}"))
                    .unwrap_or_default()
            ),
        ),
        true,
    )
    .await
}

/// Add a player to a team roster (Team Leader or Admin)
#[poise::command(slash_command)]
pub async fn roster_add(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team"]
    team_name: String,
    #[description = "User to add"] user: User,
    #[description = "Role on the team"] role: RosterRoleArg,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(false);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let guild_id = require_guild(ctx)?;
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        Some(guild_id.get() as i64),
        false,
    )
    .await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let team = teams::get_team_by_name(&ctx.data().pool, t.id, &team_name).await?;

    let caller = ctx.author().id.get() as i64;
    let is_admin = tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id).await?;
    let caller_role = teams::get_member_role_in_team(&ctx.data().pool, team.id, caller).await?;
    let is_leader = matches!(caller_role.as_deref(), Some("leader") | Some("sudo"));
    if !is_admin && !is_leader {
        return Err(BotError::PermissionDenied(
            "Only a tournament admin or this team's leader/co-leader can edit its roster.".into(),
        ));
    }
    if !is_admin && matches!(role, RosterRoleArg::Leader) {
        return Err(BotError::PermissionDenied(
            "Only tournament admins can assign the primary `leader` role.".into(),
        ));
    }

    teams::add_roster_member(
        &ctx.data().pool,
        t.id,
        &s,
        team.id,
        user.id.get() as i64,
        role.as_str(),
    )
    .await?;

    if team.is_approved {
        if let Some(tr) = team.role_id {
            let _ = ctx
                .http()
                .add_member_role(
                    guild_id,
                    user.id,
                    RoleId::new(tr as u64),
                    Some("Added to team"),
                )
                .await;
        }
        if let Some(pr) = s.participant_role_id {
            let _ = ctx
                .http()
                .add_member_role(
                    guild_id,
                    user.id,
                    RoleId::new(pr as u64),
                    Some("Tournament participant"),
                )
                .await;
        }
    }

    send_embed(
        ctx,
        ok_embed(
            "Roster Updated",
            format!(
                "Added <@{}> to **{}** as **{}**.",
                user.id.get(),
                team.name,
                role.as_str()
            ),
        ),
        eph,
    )
    .await
}

/// Remove a player from a team roster (Team Leader or Admin)
#[poise::command(slash_command)]
pub async fn roster_remove(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team"]
    team_name: String,
    #[description = "User to remove"] user: User,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(false);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let guild_id = require_guild(ctx)?;
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        Some(guild_id.get() as i64),
        false,
    )
    .await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let team = teams::get_team_by_name(&ctx.data().pool, t.id, &team_name).await?;

    let caller = ctx.author().id.get() as i64;
    let is_admin = tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id).await?;
    let caller_role = teams::get_member_role_in_team(&ctx.data().pool, team.id, caller).await?;
    let is_leader = matches!(caller_role.as_deref(), Some("leader") | Some("sudo"));
    if !is_admin && !is_leader {
        return Err(BotError::PermissionDenied(
            "Only a tournament admin or this team's leader/co-leader can edit its roster.".into(),
        ));
    }

    let res = sqlx::query("DELETE FROM team_members WHERE team_id = $1 AND user_id = $2")
        .bind(team.id)
        .bind(user.id.get() as i64)
        .execute(&ctx.data().pool)
        .await?;

    if res.rows_affected() == 0 {
        return Err(BotError::Validation(format!(
            "<@{}> is not on **{}**.",
            user.id.get(),
            team.name
        )));
    }

    if let Some(tr) = team.role_id {
        let _ = ctx
            .http()
            .remove_member_role(
                guild_id,
                user.id,
                RoleId::new(tr as u64),
                Some("Removed from team"),
            )
            .await;
    }
    if let Some(pr) = s.participant_role_id {
        let _ = ctx
            .http()
            .remove_member_role(
                guild_id,
                user.id,
                RoleId::new(pr as u64),
                Some("Removed from team"),
            )
            .await;
    }

    send_embed(
        ctx,
        ok_embed(
            "Member Removed",
            format!(
                "Removed <@{}> from **{}** and stripped team roles.",
                user.id.get(),
                team.name
            ),
        ),
        eph,
    )
    .await
}

/// View a team's roster
#[poise::command(slash_command)]
pub async fn roster(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team"]
    team_name: String,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let guild_id = require_guild(ctx)?;
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        Some(guild_id.get() as i64),
        false,
    )
    .await?;
    let team = teams::get_team_by_name(&ctx.data().pool, t.id, &team_name).await?;
    let members = teams::list_team_members(&ctx.data().pool, team.id).await?;

    let mut lines = Vec::with_capacity(members.len());
    for m in members {
        let icon = match m.role.as_str() {
            "leader" => "👑",
            "sudo" => "⚡",
            _ => "👤",
        };
        let link = ctx
            .data()
            .caches
            .fetch_player_link(ctx.serenity_context(), m.user_id, Some(guild_id))
            .await;
        lines.push(format!("{icon} {link} — `{}`", m.role));
    }
    let desc = if lines.is_empty() {
        "No members registered yet.".to_string()
    } else {
        lines.join("\n")
    };
    send_embed(
        ctx,
        info_embed(format!("👥 Roster — {}", team.name), desc),
        eph,
    )
    .await
}

/// Upload or update a team's logo (Team Leader or Admin)
#[poise::command(slash_command)]
pub async fn logo(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team"]
    team_name: String,
    #[description = "Logo image file"] logo: serenity::all::Attachment,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    if !logo
        .content_type
        .as_deref()
        .unwrap_or("")
        .starts_with("image/")
    {
        return Err(BotError::Validation(
            "Logo attachment must be an image file.".into(),
        ));
    }

    let guild_id = require_guild(ctx)?;
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        Some(guild_id.get() as i64),
        false,
    )
    .await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let team = teams::get_team_by_name(&ctx.data().pool, t.id, &team_name).await?;

    let caller = ctx.author().id.get() as i64;
    let is_admin = tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id).await?;
    let role = teams::get_member_role_in_team(&ctx.data().pool, team.id, caller).await?;
    let is_lead = matches!(role.as_deref(), Some("leader") | Some("sudo"));
    if !is_admin && !is_lead {
        return Err(BotError::PermissionDenied(
            "Only a team leader/co-leader or tournament admin can update the team logo.".into(),
        ));
    }

    let bytes = download_image_bytes(&ctx.data().http_client, &logo.url).await?;
    let mut final_url = upload_bytes_to_cloudinary(
        &ctx.data().http_client,
        &ctx.data().config,
        bytes.clone(),
        &logo.filename,
        &format!("team-{}-logo", team.id),
        &format!("tournament-{}", t.id),
    )
    .await;

    if let Some(img_ch) = s.admin_image_channel_id {
        let embed = CreateEmbed::new()
            .title(format!("🖼️ Logo Uploaded — {}", team.name))
            .field("Tournament", &t.name, true)
            .field("Uploaded By", format!("<@{caller}>"), true)
            .color(Colour::BLUE);
        let btns = vec![CreateActionRow::Buttons(vec![
            CreateButton::new(format!("mt:team_announce:{}", team.id))
                .label("📣 Announce Team")
                .style(ButtonStyle::Success),
        ])];
        if let Ok(msg) = ChannelId::new(img_ch as u64)
            .send_message(
                ctx.http(),
                CreateMessage::new().embed(embed).components(btns).add_file(
                    serenity::all::CreateAttachment::bytes(bytes, logo.filename.clone()),
                ),
            )
            .await
            && final_url.is_none()
        {
            final_url = msg.attachments.first().map(|a| a.url.clone());
        }
    }

    let stored_url = final_url.unwrap_or_else(|| logo.url.clone());
    sqlx::query("UPDATE teams SET logo_url = $1 WHERE id = $2")
        .bind(&stored_url)
        .bind(team.id)
        .execute(&ctx.data().pool)
        .await?;

    let mut embed = ok_embed(
        "Logo Updated",
        format!("Logo updated for **{}**.", team.name),
    );
    embed = embed.image(stored_url);
    send_embed(ctx, embed, true).await
}

/// Announce an approved team in the updates channel (Tournament Admin)
#[poise::command(slash_command)]
pub async fn announce(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team"]
    team_name: String,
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
    require_tournament_admin(ctx, t.id, &t.name).await?;
    let s = tournaments::get_settings(&ctx.data().pool, t.id).await?;
    let team = teams::get_team_by_name(&ctx.data().pool, t.id, &team_name).await?;
    if !team.is_approved {
        return Err(BotError::Validation(
            "Team must be approved before announcing.".into(),
        ));
    }

    if announce_team_in_updates(ctx.http(), &ctx.data().pool, &t, &s, &team).await? {
        send_embed(
            ctx,
            ok_embed(
                "Team Announced",
                format!("**{}** posted to `#teams`.", team.name),
            ),
            true,
        )
        .await
    } else {
        send_embed(
            ctx,
            err_embed(
                "No Channel",
                "Teams announcement channel is not configured.",
            ),
            true,
        )
        .await
    }
}

/// List teams in a tournament
#[poise::command(slash_command)]
pub async fn list(
    ctx: Context<'_>,
    #[description = "Filter by approval status"] status: Option<TeamStatusFilterArg>,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let guild_id = require_guild(ctx)?;
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        Some(guild_id.get() as i64),
        false,
    )
    .await?;

    let filter = match status.unwrap_or(TeamStatusFilterArg::All) {
        TeamStatusFilterArg::All => None,
        TeamStatusFilterArg::Pending => Some("pending"),
        TeamStatusFilterArg::Approved => Some("approved"),
        TeamStatusFilterArg::Rejected => Some("rejected"),
    };

    let rows: Vec<(i32, String, String, i64)> = sqlx::query_as(
        "SELECT te.id, te.name, te.approval_status, COUNT(tm.id) AS member_cnt
         FROM teams te
         LEFT JOIN team_members tm ON tm.team_id = te.id
         WHERE te.tournament_id = $1
           AND ($2::text IS NULL OR te.approval_status = $2)
         GROUP BY te.id, te.name, te.approval_status
         ORDER BY te.name ASC",
    )
    .bind(t.id)
    .bind(filter)
    .fetch_all(&ctx.data().pool)
    .await?;

    if rows.is_empty() {
        return send_embed(
            ctx,
            info_embed(format!("Teams — {}", t.name), "No matching teams found."),
            eph,
        )
        .await;
    }

    let lines: Vec<String> = rows
        .into_iter()
        .map(|(id, name, st, cnt)| {
            let icon = match st.as_str() {
                "approved" => "✅",
                "rejected" => "❌",
                _ => "⏳",
            };
            format!("{icon} **{name}** (`#{id}`) — {cnt} members • *{st}*")
        })
        .collect();

    send_embed(
        ctx,
        info_embed(format!("🏆 Teams — {}", t.name), lines.join("\n")),
        eph,
    )
    .await
}

/// Show detailed info for a team
#[poise::command(slash_command)]
pub async fn info(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team"]
    team_name: String,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
    #[description = "Show publicly?"] public: Option<bool>,
) -> BotResult<()> {
    let eph = !public.unwrap_or(true);
    if eph {
        ctx.defer_ephemeral().await?;
    } else {
        ctx.defer().await?;
    }
    let guild_id = require_guild(ctx)?;
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        Some(guild_id.get() as i64),
        false,
    )
    .await?;
    let team = teams::get_team_by_name(&ctx.data().pool, t.id, &team_name).await?;
    let members = teams::list_team_members(&ctx.data().pool, team.id).await?;

    let mut embed = CreateEmbed::new()
        .title(format!("🏆 {}", to_sans_serif_bold(&team.name)))
        .color(Colour::GOLD)
        .field("Tournament", &t.name, true)
        .field("Status", &team.approval_status, true)
        .field("Members", members.len().to_string(), true);

    if let Some(tag) = &team.clan_tag {
        embed = embed.field("Clan Tag", tag, true);
    }
    if let Some(seed) = team.qualifier_seed {
        embed = embed.field("Qualifier Seed", format!("#{seed}"), true);
    }
    if let Some(url) = &team.logo_url {
        embed = embed.thumbnail(url);
    }
    send_embed(ctx, embed, eph).await
}

/// Permanently delete a team and clean up its role/channel (Tournament Admin)
#[poise::command(slash_command)]
pub async fn delete(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team"]
    team_name: String,
    #[description = "Type 'yes' to confirm"] confirm: String,
    #[description = "Tournament (defaults to active)"]
    #[autocomplete = "ac_tournament"]
    tournament: Option<String>,
) -> BotResult<()> {
    ctx.defer_ephemeral().await?;
    if !confirm.eq_ignore_ascii_case("yes") {
        return send_embed(
            ctx,
            err_embed("Cancelled", "Pass `confirm: yes` to delete this team."),
            true,
        )
        .await;
    }

    let guild_id = require_guild(ctx)?;
    let t = tournaments::resolve_tournament(
        &ctx.data().pool,
        tournament.as_deref(),
        Some(guild_id.get() as i64),
        false,
    )
    .await?;
    require_tournament_admin(ctx, t.id, &t.name).await?;
    let team = teams::get_team_by_name(&ctx.data().pool, t.id, &team_name).await?;

    sqlx::query("DELETE FROM teams WHERE id = $1")
        .bind(team.id)
        .execute(&ctx.data().pool)
        .await?;
    ctx.data().caches.invalidate_autocomplete().await;

    if let Some(ch_id) = team.channel_id {
        let _ = ChannelId::new(ch_id as u64).delete(ctx.http()).await;
    }
    if let Some(r_id) = team.role_id {
        let _ = guild_id
            .delete_role(ctx.http(), RoleId::new(r_id as u64))
            .await;
    }

    send_embed(
        ctx,
        ok_embed(
            "Team Deleted",
            format!(
                "**{}** and its Discord role/channel were deleted.",
                team.name
            ),
        ),
        true,
    )
    .await
}

/// Rename a team (syncs Discord role/channel) or update its clan tag (Leader or Admin)
#[poise::command(slash_command)]
pub async fn edit(
    ctx: Context<'_>,
    #[description = "Current team name"]
    #[autocomplete = "ac_team"]
    team_name: String,
    #[description = "New team name (2-40 chars)"] new_name: Option<String>,
    #[description = "Updated Clash of Clans clan tag (or 'none' to clear)"] clan_tag: Option<
        String,
    >,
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
    let team = teams::get_team_by_name(&ctx.data().pool, t.id, &team_name).await?;

    let caller = ctx.author().id.get() as i64;
    let is_admin = tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id).await?;
    let role = teams::get_member_role_in_team(&ctx.data().pool, team.id, caller).await?;
    if !is_admin && !matches!(role.as_deref(), Some("leader") | Some("sudo")) {
        return Err(BotError::PermissionDenied(
            "Only this team's Leader/Co-Leader or a tournament admin can edit team details.".into(),
        ));
    }

    if new_name.is_none() && clan_tag.is_none() {
        return Err(BotError::Validation(
            "Specify `new_name` and/or `clan_tag`.".into(),
        ));
    }

    let mut warnings = Vec::new();
    let final_name = if let Some(nn) = new_name {
        let trimmed = nn.trim().to_string();
        if !(2..=40).contains(&trimmed.len()) {
            return Err(BotError::Validation(
                "Team name must be 2–40 characters.".into(),
            ));
        }
        sqlx::query("UPDATE teams SET name = $1 WHERE id = $2")
            .bind(&trimmed)
            .bind(team.id)
            .execute(&ctx.data().pool)
            .await?;

        if let Some(rid) = team.role_id {
            let role_name: String = format!("{}-team-{}", t.initials, trimmed.replace(' ', "-"))
                .chars()
                .take(100)
                .collect();
            if let Err(e) = guild_id
                .edit_role(
                    ctx.http(),
                    RoleId::new(rid as u64),
                    EditRole::new().name(role_name),
                )
                .await
            {
                warnings.push(explain_discord_perm_error("Rename team role", &e));
            }
        }
        if let Some(cid) = team.channel_id {
            let raw_ch = format!("{}-{}", trimmed.replace(' ', "-"), t.initials);
            let ch_name: String = to_bold_serif(&raw_ch).chars().take(100).collect();
            if let Err(e) = ChannelId::new(cid as u64)
                .edit(ctx.http(), EditChannel::new().name(ch_name))
                .await
            {
                warnings.push(explain_discord_perm_error("Rename team channel", &e));
            }
        }
        trimmed
    } else {
        team.name.clone()
    };

    if let Some(tag) = clan_tag {
        let cleaned = if matches!(tag.trim().to_lowercase().as_str(), "none" | "clear" | "-") {
            None
        } else {
            Some(tag.trim().to_uppercase())
        };
        sqlx::query("UPDATE teams SET clan_tag = $1 WHERE id = $2")
            .bind(&cleaned)
            .bind(team.id)
            .execute(&ctx.data().pool)
            .await?;
    }

    ctx.data().caches.invalidate_autocomplete().await;
    let warn_txt = if warnings.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", warnings.join("\n"))
    };
    send_embed(
        ctx,
        ok_embed(
            "Team Updated",
            format!("Saved changes for **{final_name}**.{warn_txt}"),
        ),
        true,
    )
    .await
}

/// Promote or demote an existing roster member (Leader, Co-Leader/Sudo, or Member)
#[poise::command(slash_command)]
pub async fn set_role(
    ctx: Context<'_>,
    #[description = "Team name"]
    #[autocomplete = "ac_team"]
    team_name: String,
    #[description = "Roster member"] user: User,
    #[description = "New roster role"] role: RosterRoleArg,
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
    let team = teams::get_team_by_name(&ctx.data().pool, t.id, &team_name).await?;

    let caller = ctx.author().id.get() as i64;
    let is_admin = tournaments::is_admin_or_super(&ctx.data().pool, caller, t.id).await?;
    let caller_role = teams::get_member_role_in_team(&ctx.data().pool, team.id, caller).await?;
    if !is_admin && caller_role.as_deref() != Some("leader") {
        return Err(BotError::PermissionDenied(
            "Only the team Leader or a tournament admin can change member roles.".into(),
        ));
    }

    let uid = user.id.get() as i64;
    teams::set_member_role(&ctx.data().pool, team.id, uid, role.as_str()).await?;
    send_embed(
        ctx,
        ok_embed(
            "Roster Role Updated",
            format!("<@{uid}> on **{}** is now `{}`.", team.name, role.as_str()),
        ),
        true,
    )
    .await
}
