use std::time::Duration;

use moka::future::Cache;
use serenity::model::id::GuildId;
use serenity::prelude::Context;

use crate::domain::text::player_link;

/// Bounded caches tuned for Render Free Tier (512 MB RAM cap).
#[derive(Clone)]
pub struct BotCaches {
    /// Key: (kind, guild_id_or_0, normalized_query) -> autocomplete (name, value) pairs
    pub autocomplete: Cache<(String, u64, String), Vec<(String, String)>>,
    /// Key: (guild_id_or_0, user_id) -> cached display name
    pub user_names: Cache<(u64, i64), String>,
}

impl BotCaches {
    pub fn new() -> Self {
        Self {
            autocomplete: Cache::builder()
                .max_capacity(400)
                .time_to_live(Duration::from_secs(45))
                .build(),
            user_names: Cache::builder()
                .max_capacity(2_000)
                .time_to_live(Duration::from_secs(300))
                .build(),
        }
    }

    pub async fn invalidate_autocomplete(&self) {
        self.autocomplete.invalidate_all();
    }

    /// Resolve a user's display name using guild cache first, then bounded `moka` cache, then REST API.
    pub async fn get_username(
        &self,
        ctx: &Context,
        user_id: i64,
        guild_id: Option<GuildId>,
    ) -> String {
        let uid_u64 = match u64::try_from(user_id) {
            Ok(v) if v > 0 => v,
            _ => return user_id.to_string(),
        };
        let serenity_uid = serenity::model::id::UserId::new(uid_u64);
        let gid_key = guild_id.map(|g| g.get()).unwrap_or(0);

        // Local member cache hit (zero network I/O)
        if let Some(gid) = guild_id
            && let Some(guild) = ctx.cache.guild(gid)
            && let Some(member) = guild.members.get(&serenity_uid)
        {
            return member.display_name().to_string();
        }

        if let Some(cached) = self.user_names.get(&(gid_key, user_id)).await {
            return cached;
        }

        let name = if let Some(gid) = guild_id {
            match gid.member(&ctx.http, serenity_uid).await {
                Ok(m) => m.display_name().to_string(),
                Err(_) => match serenity_uid.to_user(&ctx.http).await {
                    Ok(u) => u.global_name.unwrap_or(u.name),
                    Err(_) => user_id.to_string(),
                },
            }
        } else {
            match serenity_uid.to_user(&ctx.http).await {
                Ok(u) => u.global_name.unwrap_or(u.name),
                Err(_) => user_id.to_string(),
            }
        };

        self.user_names
            .insert((gid_key, user_id), name.clone())
            .await;
        name
    }

    pub async fn fetch_player_link(
        &self,
        ctx: &Context,
        user_id: i64,
        guild_id: Option<GuildId>,
    ) -> String {
        let name = self.get_username(ctx, user_id, guild_id).await;
        player_link(user_id, &name)
    }
}

impl Default for BotCaches {
    fn default() -> Self {
        Self::new()
    }
}
