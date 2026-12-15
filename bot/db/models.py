"""  """"""
Database Schema for Multi-Tournament System

All tables and columns use IF NOT EXISTS / ADD COLUMN IF NOT EXISTS,
so this runs safely on every startup — no separate migration scripts needed.
"""

import logging
from bot.db.connection import get_pool

log = logging.getLogger(__name__)


async def setup_schema() -> None:
    """Create all tables and columns. Safe to run on every startup."""

    pool = get_pool()

    async with pool.acquire() as conn:
        log.info("🔧 Setting up database schema...")

        # ─────────────────────────────────────────────────────────────────────
        # tournaments
        # ─────────────────────────────────────────────────────────────────────
        await conn.execute("""
            ALTER TABLE tournaments
                ADD COLUMN IF NOT EXISTS server_id  BIGINT,
                ADD COLUMN IF NOT EXISTS is_deleted  BOOLEAN DEFAULT FALSE;
        """)

        await conn.execute("""
            ALTER TABLE tournaments
                DROP CONSTRAINT IF EXISTS status_check;
        """)
        await conn.execute("""
            ALTER TABLE tournaments
                ADD CONSTRAINT status_check
                CHECK (status IN ('setup','registration','qualifier','active','paused','completed'));
        """)

        await conn.execute("""
            CREATE INDEX IF NOT EXISTS idx_tournaments_server ON tournaments(server_id);
        """)

        # ─────────────────────────────────────────────────────────────────────
        # tournament_settings
        # ─────────────────────────────────────────────────────────────────────
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS tournament_settings (
                id                      SERIAL PRIMARY KEY,
                tournament_id           INTEGER UNIQUE NOT NULL
                                            REFERENCES tournaments(id) ON DELETE CASCADE,

                -- Categories
                admin_category_id       BIGINT,
                matches_category_id     BIGINT,
                teams_category_id       BIGINT,
                updates_category_id     BIGINT,

                -- Channels
                admin_log_channel_id    BIGINT,
                admin_image_channel_id  BIGINT,
                admin_chat_channel_id   BIGINT,
                announcements_channel_id BIGINT,
                results_channel_id      BIGINT,
                teams_channel_id        BIGINT,

                -- Roles
                admin_role_id           BIGINT,
                participant_role_id     BIGINT,

                -- Districts & qualifiers
                enabled_districts       INTEGER[] DEFAULT ARRAY[0,1,2,3,4,5,6,7,8],
                qualifier_districts     INTEGER[] DEFAULT ARRAY[0,1,2,3,4,5],
                has_qualifiers          BOOLEAN DEFAULT TRUE,

                -- Team size limits
                min_team_members        INTEGER,
                max_team_members        INTEGER,

                created_at              TIMESTAMP DEFAULT NOW(),
                updated_at              TIMESTAMP DEFAULT NOW()
            );
        """)

        # Columns added after initial deploy — safe no-ops if already exist
        await conn.execute("""
            ALTER TABLE tournament_settings
                ADD COLUMN IF NOT EXISTS min_team_members INTEGER,
                ADD COLUMN IF NOT EXISTS max_team_members INTEGER,
                ADD COLUMN IF NOT EXISTS teams_channel_id  BIGINT,
                ADD COLUMN IF NOT EXISTS has_defensive_qualifier BOOLEAN DEFAULT FALSE,
                ADD COLUMN IF NOT EXISTS defensive_qualifier_districts INTEGER[] DEFAULT ARRAY[0,1,2,3,4,5],
                ADD COLUMN IF NOT EXISTS team_channel_message TEXT DEFAULT 'A new team has been created! Welcome to the tournament.',
                ADD COLUMN IF NOT EXISTS match_channel_message TEXT DEFAULT 'A new match has been created! Further announcements will be posted here.';
        """)

        await conn.execute("""
            ALTER TABLE teams
                ADD COLUMN IF NOT EXISTS channel_id BIGINT,
                ADD COLUMN IF NOT EXISTS role_id BIGINT;
        """)

        await conn.execute("""
            CREATE INDEX IF NOT EXISTS idx_tournament_settings_tournament
                ON tournament_settings(tournament_id);
        """)

        # ─────────────────────────────────────────────────────────────────────
        # tournament_admins
        # ─────────────────────────────────────────────────────────────────────
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS tournament_admins (
                id              SERIAL PRIMARY KEY,
                tournament_id   INTEGER NOT NULL
                                    REFERENCES tournaments(id) ON DELETE CASCADE,
                user_id         BIGINT NOT NULL,
                assigned_at     TIMESTAMP DEFAULT NOW(),
                assigned_by     BIGINT,
                UNIQUE(tournament_id, user_id)
            );
        """)

        await conn.execute("""
            CREATE INDEX IF NOT EXISTS idx_tournament_admins_user
                ON tournament_admins(user_id);
        """)
        await conn.execute("""
            CREATE INDEX IF NOT EXISTS idx_tournament_admins_tournament
                ON tournament_admins(tournament_id);
        """)

        # ─────────────────────────────────────────────────────────────────────
        # super_admins
        # ─────────────────────────────────────────────────────────────────────
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS super_admins (
                user_id     BIGINT PRIMARY KEY,
                added_at    TIMESTAMP DEFAULT NOW(),
                added_by    BIGINT
            );
        """)

        # ─────────────────────────────────────────────────────────────────────
        # settings  (key-value store, e.g. reminder tracking)
        # ─────────────────────────────────────────────────────────────────────
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS settings (
                id          SERIAL PRIMARY KEY,
                key         VARCHAR(255) UNIQUE NOT NULL,
                value       TEXT NOT NULL,
                created_at  TIMESTAMP DEFAULT NOW(),
                updated_at  TIMESTAMP DEFAULT NOW()
            );
        """)

        await conn.execute("""
            CREATE INDEX IF NOT EXISTS idx_settings_key ON settings(key);
        """)

        # ─────────────────────────────────────────────────────────────────────
        # player_timezones
        # ─────────────────────────────────────────────────────────────────────
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS player_timezones (
                user_id                 BIGINT PRIMARY KEY,
                timezone_offset_minutes INTEGER NOT NULL DEFAULT 0,
                timezone_display        VARCHAR(10) NOT NULL DEFAULT 'UTC',
                updated_at              TIMESTAMP DEFAULT NOW()
            );
        """)

        # ─────────────────────────────────────────────────────────────────────
        # matches columns
        # ─────────────────────────────────────────────────────────────────────
        await conn.execute("""
            ALTER TABLE matches
                ADD COLUMN IF NOT EXISTS match_channel_id BIGINT,
                ADD COLUMN IF NOT EXISTS embed_message_id BIGINT,
                ADD COLUMN IF NOT EXISTS scheduled_time   TIMESTAMP,
                ADD COLUMN IF NOT EXISTS completed_at     TIMESTAMP,
                ADD COLUMN IF NOT EXISTS scoreboard_message_id BIGINT,
                ADD COLUMN IF NOT EXISTS scoreboard_channel_id BIGINT;
        """)

        # ─────────────────────────────────────────────────────────────────────
        # Indexes on existing tables
        # ─────────────────────────────────────────────────────────────────────
        for table in ("teams", "matches", "district_scores", "attacks",
                      "player_district_stats", "bases", "qualifier_scores"):
            try:
                await conn.execute(f"""
                    CREATE INDEX IF NOT EXISTS idx_{table}_tournament
                        ON {table}(tournament_id);
                """)
            except Exception as e:
                log.info(f"  ○ Skipped index on {table}: {e}")

        # ─────────────────────────────────────────────────────────────────────
        # district_scores — unique constraint for ON CONFLICT upserts
        # ─────────────────────────────────────────────────────────────────────
        try:
            await conn.execute("""
                CREATE UNIQUE INDEX IF NOT EXISTS idx_district_scores_match_team_district
                    ON district_scores(match_id, team_id, district);
            """)
            log.info("  ✓ district_scores unique index ready")
        except Exception as e:
            log.info(f"  ○ district_scores unique index skipped: {e}")

        # ─────────────────────────────────────────────────────────────────────
        # player_district_stats — unique constraint for ON CONFLICT upserts
        # ─────────────────────────────────────────────────────────────────────
        try:
            await conn.execute("""
                CREATE UNIQUE INDEX IF NOT EXISTS idx_player_district_stats_player_match_district
                    ON player_district_stats(player_id, match_id, district);
            """)
            log.info("  ✓ player_district_stats unique index ready")
        except Exception as e:
            log.info(f"  ○ player_district_stats unique index skipped: {e}")

        # ─────────────────────────────────────────────────────────────────────
        # player_timezones — unique constraint on user_id
        # ─────────────────────────────────────────────────────────────────────
        try:
            await conn.execute("""
                CREATE UNIQUE INDEX IF NOT EXISTS idx_player_timezones_user_id
                    ON player_timezones(user_id);
            """)
            log.info("  ✓ player_timezones unique index ready")
        except Exception as e:
            log.info(f"  ○ player_timezones unique index skipped: {e}")

        # ─────────────────────────────────────────────────────────────────────
        # settings — unique constraint on key
        # ─────────────────────────────────────────────────────────────────────
        try:
            await conn.execute("""
                CREATE UNIQUE INDEX IF NOT EXISTS idx_settings_key
                    ON settings(key);
            """)
            log.info("  ✓ settings unique index ready")
        except Exception as e:
            log.info(f"  ○ settings unique index skipped: {e}")

        # ─────────────────────────────────────────────────────────────────────
        # matches — add banned_districts and ban columns if missing
        # ─────────────────────────────────────────────────────────────────────
        for col, col_type in [
            ("banned_districts", "INTEGER[]"),
            ("team1_ban", "INTEGER"),
            ("team2_ban", "INTEGER"),
            ("bans_revealed_at", "TIMESTAMP"),
            ("created_at", "TIMESTAMP DEFAULT NOW()"),
        ]:
            try:
                await conn.execute(f"ALTER TABLE matches ADD COLUMN IF NOT EXISTS {col} {col_type};")
            except Exception as e:
                log.info(f"  ○ matches.{col} skipped: {e}")

        # ─────────────────────────────────────────────────────────────────────
        # qualifier_scores — one score per team per district (for upserts)
        # ─────────────────────────────────────────────────────────────────────
        await conn.execute("""
            ALTER TABLE qualifier_scores
                ADD COLUMN IF NOT EXISTS qualifier_type VARCHAR(20) DEFAULT 'offensive';
        """)
        
        try:
            # Remove duplicates (keep the latest submission per team/district)
            await conn.execute("""
                DELETE FROM qualifier_scores qs
                WHERE qs.id NOT IN (
                    SELECT DISTINCT ON (team_id, district, qualifier_type) id
                    FROM qualifier_scores
                    ORDER BY team_id, district, qualifier_type, submitted_at DESC
                );
            """)
            await conn.execute("""
                CREATE UNIQUE INDEX IF NOT EXISTS idx_qualifier_scores_team_district_type
                    ON qualifier_scores(team_id, district, qualifier_type);
            """)
        except Exception as e:
            log.info(f"  ○ qualifier_scores dedupe/index skipped: {e}")

        # ─────────────────────────────────────────────────────────────────────
        # Views
        # ─────────────────────────────────────────────────────────────────────
        await conn.execute("DROP VIEW IF EXISTS qualifier_scores_visible CASCADE;")
        await conn.execute("""
            CREATE VIEW qualifier_scores_visible AS
            SELECT
                qs.*,
                t.status AS tournament_status,
                CASE
                    WHEN t.status = 'qualifier'                        THEN FALSE
                    WHEN t.status IN ('active','completed','paused')   THEN TRUE
                    ELSE FALSE
                END AS is_visible
            FROM qualifier_scores qs
            JOIN tournaments t ON qs.tournament_id = t.id;
        """)

        await conn.execute("DROP VIEW IF EXISTS player_tournament_stats CASCADE;")
        await conn.execute("""
            CREATE VIEW player_tournament_stats AS
            SELECT
                a.attacker_id                                       AS player_id,
                m.tournament_id,
                COUNT(DISTINCT m.id)                                AS matches_played,
                COUNT(a.id)                                         AS total_attacks,
                ROUND(AVG(a.stars_after)::numeric, 2)               AS avg_stars,
                ROUND(AVG(a.percent_after)::numeric, 2)             AS avg_percent,
                SUM(CASE WHEN a.stars_after = 3 THEN 1 ELSE 0 END)  AS three_stars
            FROM attacks a
            JOIN matches m ON a.match_id = m.id
            WHERE m.tournament_id IS NOT NULL
            GROUP BY a.attacker_id, m.tournament_id;
        """)

        # ─────────────────────────────────────────────────────────────────────
        # Sync super admins from config
        # ─────────────────────────────────────────────────────────────────────
        from bot.config import ADMIN_IDS

        if ADMIN_IDS:
            for user_id in ADMIN_IDS:
                await conn.execute("""
                    INSERT INTO super_admins (user_id)
                    VALUES ($1)
                    ON CONFLICT (user_id) DO NOTHING;
                """, user_id)

            count = await conn.fetchval("SELECT COUNT(*) FROM super_admins")
            log.info(f"  ✓ Super admins synced — total: {count}")
        else:
            log.warning("  ⚠ No ADMIN_IDS in config")

        # ─────────────────────────────────────────────────────────────────────
        # matches — columns added in Phase 4
        # ─────────────────────────────────────────────────────────────────────
        await conn.execute("""
            ALTER TABLE matches
                ADD COLUMN IF NOT EXISTS match_channel_id BIGINT,
                ADD COLUMN IF NOT EXISTS embed_message_id BIGINT,
                ADD COLUMN IF NOT EXISTS scheduled_time   TIMESTAMP,
                ADD COLUMN IF NOT EXISTS completed_at     TIMESTAMP;
        """)

        # ─────────────────────────────────────────────────────────────────────
        # command_logs — track all command usage for auditing
        # ─────────────────────────────────────────────────────────────────────
        await conn.execute("""
            CREATE TABLE IF NOT EXISTS command_logs (
                id              SERIAL PRIMARY KEY,
                user_id         BIGINT NOT NULL,
                username        VARCHAR(255),
                command_name    VARCHAR(255) NOT NULL,
                tournament_id   INTEGER,
                guild_id        BIGINT,
                success         BOOLEAN DEFAULT TRUE,
                error_message   TEXT,
                used_at         TIMESTAMP DEFAULT NOW()
            );
        """)

        await conn.execute("""
            CREATE INDEX IF NOT EXISTS idx_command_logs_user ON command_logs(user_id);
        """)
        await conn.execute("""
            CREATE INDEX IF NOT EXISTS idx_command_logs_command ON command_logs(command_name);
        """)
        await conn.execute("""
            CREATE INDEX IF NOT EXISTS idx_command_logs_tournament ON command_logs(tournament_id);
        """)
        await conn.execute("""
            CREATE INDEX IF NOT EXISTS idx_command_logs_used_at ON command_logs(used_at);
        """)

        log.info("✅ Database schema ready.")


# ─────────────────────────────────────────────────────────────────────────────
# Utility helpers
# ─────────────────────────────────────────────────────────────────────────────

async def get_active_tournament_in_server(server_id: int) -> dict:
    pool = get_pool()
    async with pool.acquire() as conn:
        return await conn.fetchrow("""
            SELECT * FROM tournaments
            WHERE server_id = $1 AND status = 'active' AND is_deleted = FALSE
            LIMIT 1
        """, server_id)


async def get_latest_tournament_in_server(server_id: int) -> dict:
    pool = get_pool()
    async with pool.acquire() as conn:
        return await conn.fetchrow("""
            SELECT * FROM tournaments
            WHERE server_id = $1 AND is_deleted = FALSE
            ORDER BY created_at DESC
            LIMIT 1
        """, server_id)


async def is_tournament_admin(user_id: int, tournament_id: int) -> bool:
    pool = get_pool()
    async with pool.acquire() as conn:
        return await conn.fetchval("""
            SELECT EXISTS(
                SELECT 1 FROM tournament_admins
                WHERE tournament_id = $1 AND user_id = $2
            )
        """, tournament_id, user_id)


async def is_super_admin(user_id: int) -> bool:
    pool = get_pool()
    async with pool.acquire() as conn:
        return await conn.fetchval("""
            SELECT EXISTS(SELECT 1 FROM super_admins WHERE user_id = $1)
        """, user_id)


async def can_view_qualifier_scores(user_id: int, tournament_id: int) -> bool:
    pool = get_pool()
    async with pool.acquire() as conn:
        tournament = await conn.fetchrow(
            "SELECT status FROM tournaments WHERE id = $1", tournament_id
        )
        if not tournament:
            return False
        if tournament['status'] == 'qualifier':
            return await is_tournament_admin(user_id, tournament_id)
        return tournament['status'] in ('active', 'completed', 'paused')
