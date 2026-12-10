-- Multi-Tournament Bot v2.0 (Rust) — Idempotent Schema & Legacy Upgrade Migration
-- Safe to run on both brand-new PostgreSQL databases and existing v1 Python databases.

-- Drop legacy views before column alterations so ALTER COLUMN TYPE succeeds cleanly.
DROP VIEW IF EXISTS qualifier_scores_visible CASCADE;
DROP VIEW IF EXISTS player_tournament_stats CASCADE;

-- ─────────────────────────────────────────────────────────────────────────────
-- 1. Core Tables (Create if missing, then add/upgrade columns)
-- ─────────────────────────────────────────────────────────────────────────────

CREATE TABLE IF NOT EXISTS tournaments (
    id              SERIAL PRIMARY KEY,
    name            VARCHAR(100) NOT NULL,
    initials        VARCHAR(16) NOT NULL,
    tournament_type VARCHAR(20) NOT NULL DEFAULT 'offensive',
    status          VARCHAR(20) NOT NULL DEFAULT 'setup',
    server_id       BIGINT,
    created_by      BIGINT,
    description     TEXT,
    is_deleted      BOOLEAN NOT NULL DEFAULT FALSE,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE tournaments
    ADD COLUMN IF NOT EXISTS tournament_type VARCHAR(20) NOT NULL DEFAULT 'offensive',
    ADD COLUMN IF NOT EXISTS server_id       BIGINT,
    ADD COLUMN IF NOT EXISTS created_by      BIGINT,
    ADD COLUMN IF NOT EXISTS description     TEXT,
    ADD COLUMN IF NOT EXISTS is_deleted      BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW();

ALTER TABLE tournaments DROP CONSTRAINT IF EXISTS status_check;
ALTER TABLE tournaments ADD CONSTRAINT status_check
    CHECK (status IN ('setup','registration','qualifier','active','paused','completed'));

ALTER TABLE tournaments DROP CONSTRAINT IF EXISTS tournament_type_check;
ALTER TABLE tournaments ADD CONSTRAINT tournament_type_check
    CHECK (tournament_type IN ('offensive','defensive'));

CREATE INDEX IF NOT EXISTS idx_tournaments_server ON tournaments(server_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_tournaments_active_name
    ON tournaments(LOWER(name)) WHERE is_deleted = FALSE;
CREATE UNIQUE INDEX IF NOT EXISTS idx_tournaments_active_initials
    ON tournaments(LOWER(initials)) WHERE is_deleted = FALSE;

-- ─────────────────────────────────────────────────────────────────────────────
-- 2. Tournament Settings (All rules configurable per tournament)
-- ─────────────────────────────────────────────────────────────────────────────

CREATE TABLE IF NOT EXISTS tournament_settings (
    id                                   SERIAL PRIMARY KEY,
    tournament_id                        INTEGER UNIQUE NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,

    -- Discord categories & channels & roles
    admin_category_id                    BIGINT,
    matches_category_id                  BIGINT,
    teams_category_id                    BIGINT,
    updates_category_id                  BIGINT,
    admin_log_channel_id                 BIGINT,
    admin_image_channel_id               BIGINT,
    admin_chat_channel_id                BIGINT,
    announcements_channel_id             BIGINT,
    results_channel_id                   BIGINT,
    teams_channel_id                     BIGINT,
    admin_role_id                        BIGINT,
    participant_role_id                  BIGINT,

    -- Districts & Qualifiers
    enabled_districts                    INTEGER[] NOT NULL DEFAULT ARRAY[0,1,2,3,4,5,6,7,8],
    qualifier_districts                  INTEGER[] NOT NULL DEFAULT ARRAY[0,1,2,3,4,5],
    has_qualifiers                       BOOLEAN NOT NULL DEFAULT TRUE,

    attacking_qualifier_districts        INTEGER[] NOT NULL DEFAULT ARRAY[0,2,3,6,7,8],
    defending_qualifier_districts        INTEGER[] NOT NULL DEFAULT ARRAY[1,4,5],
    attacking_phase1_districts           INTEGER[] NOT NULL DEFAULT ARRAY[0,2],
    attacking_phase1_minutes             INTEGER NOT NULL DEFAULT 15,
    attacking_phase2_districts           INTEGER[] NOT NULL DEFAULT ARRAY[3,6,7,8],
    attacking_phase2_minutes             INTEGER NOT NULL DEFAULT 25,
    attacking_qualifier_slots            INTEGER NOT NULL DEFAULT 5,
    defending_qualifier_slots            INTEGER NOT NULL DEFAULT 3,
    qualified_team_count                 INTEGER NOT NULL DEFAULT 8,
    attacking_qualifier_start            TIMESTAMPTZ,
    attacking_qualifier_end              TIMESTAMPTZ,
    defending_qualifier_start            TIMESTAMPTZ,
    defending_qualifier_end              TIMESTAMPTZ,

    -- Team size limits
    min_team_members                     INTEGER,
    max_team_members                     INTEGER,

    -- District Bans
    bans_enabled                         BOOLEAN NOT NULL DEFAULT FALSE,
    bans_per_team                        INTEGER NOT NULL DEFAULT 1,
    ban_window_hours                     INTEGER NOT NULL DEFAULT 24,
    no_consecutive_same_ban              BOOLEAN NOT NULL DEFAULT TRUE,
    no_ban_stages                        TEXT[] NOT NULL DEFAULT ARRAY['winners_finals','losers_finals','grand_finals'],

    -- Raid Weekend & Base Submission / Dispatch Rules
    rw_start_weekday                     INTEGER NOT NULL DEFAULT 4,
    rw_start_utc_hour                    INTEGER NOT NULL DEFAULT 7,
    rw_start_utc_minute                  INTEGER NOT NULL DEFAULT 0,
    rw_duration_hours                    INTEGER NOT NULL DEFAULT 72,
    normal_base_deadline_hours           INTEGER NOT NULL DEFAULT 2,
    weekend_base_deadline_hours          INTEGER NOT NULL DEFAULT 12,
    base_reminder_hours_before_normal    INTEGER NOT NULL DEFAULT 12,
    base_reminder_hours_before_rw        INTEGER NOT NULL DEFAULT 24,
    pre_match_dispatch_minutes           INTEGER NOT NULL DEFAULT 10,
    screenshot_delivery_target           VARCHAR(20) NOT NULL DEFAULT 'team_channel',
    first_attacker_rule                  VARCHAR(30) NOT NULL DEFAULT 'late_base_submitter',

    -- Combat, Hit Limits & Penalty Rules
    peak_hits                            INTEGER NOT NULL DEFAULT 2,
    default_district_hits                INTEGER NOT NULL DEFAULT 2,
    max_hits_per_player                  INTEGER,
    peak_last_hit_exempt                 BOOLEAN NOT NULL DEFAULT TRUE,
    mandatory_district_order             INTEGER[] NOT NULL DEFAULT ARRAY[]::INTEGER[],
    default_district_order               INTEGER[] NOT NULL DEFAULT ARRAY[0,1,2,3,4,5,6,7,8],
    fc_prep_minutes                      INTEGER NOT NULL DEFAULT 2,
    next_hit_prep_minutes                INTEGER NOT NULL DEFAULT 3,
    prep_penalty_thousandths             INTEGER NOT NULL DEFAULT 25,
    disconnect_penalty_thousandths       INTEGER NOT NULL DEFAULT 25,
    disconnect_star_cap                  INTEGER NOT NULL DEFAULT 2,
    disconnect_min_troop_space           INTEGER NOT NULL DEFAULT 50,
    disconnect_min_spell_space           INTEGER NOT NULL DEFAULT 2,

    created_at                           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at                           TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE tournament_settings
    ADD COLUMN IF NOT EXISTS teams_channel_id                  BIGINT,
    ADD COLUMN IF NOT EXISTS min_team_members                  INTEGER,
    ADD COLUMN IF NOT EXISTS max_team_members                  INTEGER,
    ADD COLUMN IF NOT EXISTS attacking_qualifier_districts     INTEGER[] NOT NULL DEFAULT ARRAY[0,2,3,6,7,8],
    ADD COLUMN IF NOT EXISTS defending_qualifier_districts     INTEGER[] NOT NULL DEFAULT ARRAY[1,4,5],
    ADD COLUMN IF NOT EXISTS attacking_phase1_districts        INTEGER[] NOT NULL DEFAULT ARRAY[0,2],
    ADD COLUMN IF NOT EXISTS attacking_phase1_minutes          INTEGER NOT NULL DEFAULT 15,
    ADD COLUMN IF NOT EXISTS attacking_phase2_districts        INTEGER[] NOT NULL DEFAULT ARRAY[3,6,7,8],
    ADD COLUMN IF NOT EXISTS attacking_phase2_minutes          INTEGER NOT NULL DEFAULT 25,
    ADD COLUMN IF NOT EXISTS attacking_qualifier_slots         INTEGER NOT NULL DEFAULT 5,
    ADD COLUMN IF NOT EXISTS defending_qualifier_slots         INTEGER NOT NULL DEFAULT 3,
    ADD COLUMN IF NOT EXISTS qualified_team_count              INTEGER NOT NULL DEFAULT 8,
    ADD COLUMN IF NOT EXISTS attacking_qualifier_start         TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS attacking_qualifier_end           TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS defending_qualifier_start         TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS defending_qualifier_end           TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS bans_enabled                      BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS bans_per_team                     INTEGER NOT NULL DEFAULT 1,
    ADD COLUMN IF NOT EXISTS ban_window_hours                  INTEGER NOT NULL DEFAULT 24,
    ADD COLUMN IF NOT EXISTS no_consecutive_same_ban           BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN IF NOT EXISTS no_ban_stages                     TEXT[] NOT NULL DEFAULT ARRAY['winners_finals','losers_finals','grand_finals'],
    ADD COLUMN IF NOT EXISTS rw_start_weekday                  INTEGER NOT NULL DEFAULT 4,
    ADD COLUMN IF NOT EXISTS rw_start_utc_hour                 INTEGER NOT NULL DEFAULT 7,
    ADD COLUMN IF NOT EXISTS rw_start_utc_minute               INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS rw_duration_hours                 INTEGER NOT NULL DEFAULT 72,
    ADD COLUMN IF NOT EXISTS normal_base_deadline_hours        INTEGER NOT NULL DEFAULT 2,
    ADD COLUMN IF NOT EXISTS weekend_base_deadline_hours       INTEGER NOT NULL DEFAULT 12,
    ADD COLUMN IF NOT EXISTS base_reminder_hours_before_normal INTEGER NOT NULL DEFAULT 12,
    ADD COLUMN IF NOT EXISTS base_reminder_hours_before_rw     INTEGER NOT NULL DEFAULT 24,
    ADD COLUMN IF NOT EXISTS pre_match_dispatch_minutes        INTEGER NOT NULL DEFAULT 10,
    ADD COLUMN IF NOT EXISTS screenshot_delivery_target        VARCHAR(20) NOT NULL DEFAULT 'team_channel',
    ADD COLUMN IF NOT EXISTS first_attacker_rule               VARCHAR(30) NOT NULL DEFAULT 'late_base_submitter',
    ADD COLUMN IF NOT EXISTS peak_hits                         INTEGER NOT NULL DEFAULT 2,
    ADD COLUMN IF NOT EXISTS default_district_hits             INTEGER NOT NULL DEFAULT 2,
    ADD COLUMN IF NOT EXISTS max_hits_per_player               INTEGER,
    ADD COLUMN IF NOT EXISTS peak_last_hit_exempt              BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN IF NOT EXISTS mandatory_district_order          INTEGER[] NOT NULL DEFAULT ARRAY[]::INTEGER[],
    ADD COLUMN IF NOT EXISTS default_district_order            INTEGER[] NOT NULL DEFAULT ARRAY[0,1,2,3,4,5,6,7,8],
    ADD COLUMN IF NOT EXISTS fc_prep_minutes                   INTEGER NOT NULL DEFAULT 2,
    ADD COLUMN IF NOT EXISTS next_hit_prep_minutes             INTEGER NOT NULL DEFAULT 3,
    ADD COLUMN IF NOT EXISTS prep_penalty_thousandths          INTEGER NOT NULL DEFAULT 25,
    ADD COLUMN IF NOT EXISTS disconnect_penalty_thousandths    INTEGER NOT NULL DEFAULT 25,
    ADD COLUMN IF NOT EXISTS disconnect_star_cap               INTEGER NOT NULL DEFAULT 2,
    ADD COLUMN IF NOT EXISTS disconnect_min_troop_space        INTEGER NOT NULL DEFAULT 50,
    ADD COLUMN IF NOT EXISTS disconnect_min_spell_space        INTEGER NOT NULL DEFAULT 2;

CREATE INDEX IF NOT EXISTS idx_tournament_settings_tournament ON tournament_settings(tournament_id);

-- ─────────────────────────────────────────────────────────────────────────────
-- 3. Admins, Settings, Timezones
-- ─────────────────────────────────────────────────────────────────────────────

CREATE TABLE IF NOT EXISTS tournament_admins (
    id            SERIAL PRIMARY KEY,
    tournament_id INTEGER NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,
    user_id       BIGINT NOT NULL,
    assigned_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    assigned_by   BIGINT,
    UNIQUE(tournament_id, user_id)
);

CREATE INDEX IF NOT EXISTS idx_tournament_admins_user ON tournament_admins(user_id);
CREATE INDEX IF NOT EXISTS idx_tournament_admins_tournament ON tournament_admins(tournament_id);

CREATE TABLE IF NOT EXISTS super_admins (
    user_id  BIGINT PRIMARY KEY,
    added_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    added_by BIGINT
);

CREATE TABLE IF NOT EXISTS settings (
    id         SERIAL PRIMARY KEY,
    key        VARCHAR(255) UNIQUE NOT NULL,
    value      TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_settings_key ON settings(key);

CREATE TABLE IF NOT EXISTS player_timezones (
    user_id                 BIGINT PRIMARY KEY,
    timezone_offset_minutes INTEGER NOT NULL DEFAULT 0,
    timezone_display        VARCHAR(10) NOT NULL DEFAULT 'UTC',
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- ─────────────────────────────────────────────────────────────────────────────
-- 4. Teams & Rosters (2-Phase Submit + Admin Approval)
-- ─────────────────────────────────────────────────────────────────────────────

CREATE TABLE IF NOT EXISTS teams (
    id                         SERIAL PRIMARY KEY,
    name                       VARCHAR(100) NOT NULL,
    tournament_id              INTEGER NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,
    is_approved                BOOLEAN NOT NULL DEFAULT FALSE,
    approval_status            VARCHAR(20) NOT NULL DEFAULT 'pending',
    logo_url                   TEXT,
    channel_id                 BIGINT,
    role_id                    BIGINT,
    clan_tag                   VARCHAR(32),
    submitted_by               BIGINT,
    approved_by                BIGINT,
    approved_at                TIMESTAMPTZ,
    qualifier_seed             INTEGER,
    qualified_via              VARCHAR(20),
    disregarded_qualifier_track VARCHAR(20),
    created_at                 TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE teams
    ADD COLUMN IF NOT EXISTS channel_id                  BIGINT,
    ADD COLUMN IF NOT EXISTS role_id                     BIGINT,
    ADD COLUMN IF NOT EXISTS approval_status             VARCHAR(20) NOT NULL DEFAULT 'pending',
    ADD COLUMN IF NOT EXISTS clan_tag                    VARCHAR(32),
    ADD COLUMN IF NOT EXISTS submitted_by                BIGINT,
    ADD COLUMN IF NOT EXISTS approved_by                 BIGINT,
    ADD COLUMN IF NOT EXISTS approved_at                 TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS qualifier_seed              INTEGER,
    ADD COLUMN IF NOT EXISTS qualified_via               VARCHAR(20),
    ADD COLUMN IF NOT EXISTS disregarded_qualifier_track VARCHAR(20),
    ADD COLUMN IF NOT EXISTS created_at                  TIMESTAMPTZ NOT NULL DEFAULT NOW();

-- Sync approval_status for legacy approved teams
UPDATE teams SET approval_status = 'approved' WHERE is_approved = TRUE AND approval_status = 'pending';

CREATE INDEX IF NOT EXISTS idx_teams_tournament ON teams(tournament_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_teams_tournament_name ON teams(tournament_id, LOWER(name));

CREATE TABLE IF NOT EXISTS team_members (
    id      SERIAL PRIMARY KEY,
    team_id INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    user_id BIGINT NOT NULL,
    role    VARCHAR(20) NOT NULL DEFAULT 'member',
    UNIQUE(team_id, user_id)
);

CREATE INDEX IF NOT EXISTS idx_team_members_team ON team_members(team_id);
CREATE INDEX IF NOT EXISTS idx_team_members_user ON team_members(user_id);

-- ─────────────────────────────────────────────────────────────────────────────
-- 5. Matches, Bans, Penalties, Warnings, Timers
-- ─────────────────────────────────────────────────────────────────────────────

CREATE TABLE IF NOT EXISTS matches (
    id                         SERIAL PRIMARY KEY,
    tournament_id              INTEGER NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,
    team1_id                   INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    team2_id                   INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    status                     VARCHAR(20) NOT NULL DEFAULT 'pending',
    stage                      VARCHAR(30) NOT NULL DEFAULT 'standard',
    bracket_slot               VARCHAR(30),
    bans_allowed               BOOLEAN NOT NULL DEFAULT TRUE,
    ban_deadline               TIMESTAMPTZ,
    ban_reminder_sent          BOOLEAN NOT NULL DEFAULT FALSE,
    ban_locked_at              TIMESTAMPTZ,
    match_channel_id           BIGINT,
    embed_message_id           BIGINT,
    scheduled_time             TIMESTAMPTZ,
    completed_at               TIMESTAMPTZ,
    scoreboard_message_id      BIGINT,
    scoreboard_channel_id      BIGINT,
    team1_bases_completed_at   TIMESTAMPTZ,
    team2_bases_completed_at   TIMESTAMPTZ,
    first_attacker_team_id     INTEGER,
    base_reminder_sent         BOOLEAN NOT NULL DEFAULT FALSE,
    bases_dispatched_at        TIMESTAMPTZ,
    winner_team_id             INTEGER,
    team1_next_district        INTEGER,
    team2_next_district        INTEGER,
    created_at                 TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE matches
    ADD COLUMN IF NOT EXISTS match_channel_id         BIGINT,
    ADD COLUMN IF NOT EXISTS embed_message_id         BIGINT,
    ADD COLUMN IF NOT EXISTS scheduled_time           TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS completed_at             TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS scoreboard_message_id    BIGINT,
    ADD COLUMN IF NOT EXISTS scoreboard_channel_id    BIGINT,
    ADD COLUMN IF NOT EXISTS stage                    VARCHAR(30) NOT NULL DEFAULT 'standard',
    ADD COLUMN IF NOT EXISTS bracket_slot             VARCHAR(30),
    ADD COLUMN IF NOT EXISTS bans_allowed             BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN IF NOT EXISTS ban_deadline             TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS ban_reminder_sent        BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS ban_locked_at            TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS team1_bases_completed_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS team2_bases_completed_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS first_attacker_team_id   INTEGER,
    ADD COLUMN IF NOT EXISTS base_reminder_sent       BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS bases_dispatched_at      TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS winner_team_id           INTEGER,
    ADD COLUMN IF NOT EXISTS team1_next_district      INTEGER,
    ADD COLUMN IF NOT EXISTS team2_next_district      INTEGER,
    ADD COLUMN IF NOT EXISTS created_at               TIMESTAMPTZ NOT NULL DEFAULT NOW();

CREATE INDEX IF NOT EXISTS idx_matches_tournament ON matches(tournament_id);
CREATE INDEX IF NOT EXISTS idx_matches_status ON matches(status);

CREATE TABLE IF NOT EXISTS match_bans (
    id              SERIAL PRIMARY KEY,
    match_id        INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
    team_id         INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    tournament_id   INTEGER NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,
    banned_district INTEGER,
    submitted_by    BIGINT NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(match_id, team_id)
);

CREATE INDEX IF NOT EXISTS idx_match_bans_match ON match_bans(match_id);
CREATE INDEX IF NOT EXISTS idx_match_bans_team ON match_bans(team_id);

CREATE TABLE IF NOT EXISTS match_penalties (
    id                  SERIAL PRIMARY KEY,
    match_id            INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
    team_id             INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    tournament_id       INTEGER NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,
    district            INTEGER,
    player_id           BIGINT,
    reason              VARCHAR(40) NOT NULL,
    penalty_thousandths INTEGER NOT NULL DEFAULT 25,
    notes               TEXT,
    reported_by         BIGINT,
    issued_by           BIGINT NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_match_penalties_match ON match_penalties(match_id, team_id);

CREATE TABLE IF NOT EXISTS match_warnings (
    id         SERIAL PRIMARY KEY,
    match_id   INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
    team_id    INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    player_id  BIGINT,
    reason     VARCHAR(40) NOT NULL,
    notes      TEXT,
    issued_by  BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_match_warnings_match ON match_warnings(match_id, team_id);

CREATE TABLE IF NOT EXISTS match_timers (
    id                   SERIAL PRIMARY KEY,
    tournament_id        INTEGER NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,
    match_id             INTEGER REFERENCES matches(id) ON DELETE CASCADE,
    qualifier_session_id INTEGER,
    timer_kind           VARCHAR(30) NOT NULL,
    channel_id           BIGINT NOT NULL,
    message_id           BIGINT,
    ping_target          TEXT,
    duration_seconds     INTEGER NOT NULL,
    started_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at           TIMESTAMPTZ NOT NULL,
    warn_5m_sent         BOOLEAN NOT NULL DEFAULT FALSE,
    warn_1m_sent         BOOLEAN NOT NULL DEFAULT FALSE,
    completed            BOOLEAN NOT NULL DEFAULT FALSE
);

CREATE INDEX IF NOT EXISTS idx_match_timers_active ON match_timers(completed, expires_at);

-- ─────────────────────────────────────────────────────────────────────────────
-- 6. Attacks, District Scores, Player District Stats, Bases
-- ─────────────────────────────────────────────────────────────────────────────

CREATE TABLE IF NOT EXISTS district_scores (
    id                SERIAL PRIMARY KEY,
    match_id          INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
    team_id           INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    district          INTEGER NOT NULL,
    current_stars     INTEGER NOT NULL DEFAULT 0,
    current_percent   INTEGER NOT NULL DEFAULT 0,
    attack1_done      BOOLEAN NOT NULL DEFAULT FALSE,
    attack2_done      BOOLEAN NOT NULL DEFAULT FALSE,
    hits_done         INTEGER NOT NULL DEFAULT 0,
    is_completed      BOOLEAN NOT NULL DEFAULT FALSE,
    disconnect_capped BOOLEAN NOT NULL DEFAULT FALSE,
    tournament_id     INTEGER
);

ALTER TABLE district_scores
    ADD COLUMN IF NOT EXISTS hits_done         INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS is_completed      BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS disconnect_capped BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS tournament_id     INTEGER;

-- Backfill hits_done / is_completed for legacy data
UPDATE district_scores
SET hits_done = CASE
        WHEN attack2_done THEN 2
        WHEN attack1_done THEN 1
        ELSE 0
    END,
    is_completed = attack2_done
WHERE hits_done = 0 AND (attack1_done = TRUE OR attack2_done = TRUE);

CREATE UNIQUE INDEX IF NOT EXISTS idx_district_scores_match_team_district
    ON district_scores(match_id, team_id, district);

CREATE TABLE IF NOT EXISTS attacks (
    id                  SERIAL PRIMARY KEY,
    match_id            INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
    team_id             INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    district            INTEGER NOT NULL,
    attack_num          INTEGER NOT NULL,
    attacker_id         BIGINT NOT NULL,
    stars_before        INTEGER NOT NULL DEFAULT 0,
    percent_before      INTEGER NOT NULL DEFAULT 0,
    stars_after         INTEGER NOT NULL,
    percent_after       INTEGER NOT NULL,
    counts_toward_limit BOOLEAN NOT NULL DEFAULT TRUE,
    is_disconnect_retry BOOLEAN NOT NULL DEFAULT FALSE,
    is_voided           BOOLEAN NOT NULL DEFAULT FALSE,
    tournament_id       INTEGER,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE attacks
    ADD COLUMN IF NOT EXISTS counts_toward_limit BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN IF NOT EXISTS is_disconnect_retry BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS is_voided           BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS tournament_id       INTEGER,
    ADD COLUMN IF NOT EXISTS created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW();

CREATE INDEX IF NOT EXISTS idx_attacks_match_team_dist ON attacks(match_id, team_id, district);
CREATE INDEX IF NOT EXISTS idx_attacks_attacker ON attacks(attacker_id);

CREATE TABLE IF NOT EXISTS player_district_stats (
    id            SERIAL PRIMARY KEY,
    player_id     BIGINT NOT NULL,
    match_id      INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
    district      INTEGER NOT NULL,
    completed     BOOLEAN NOT NULL DEFAULT FALSE,
    final_stars   INTEGER NOT NULL DEFAULT 0,
    final_percent INTEGER NOT NULL DEFAULT 0,
    tournament_id INTEGER
);

ALTER TABLE player_district_stats
    ADD COLUMN IF NOT EXISTS tournament_id INTEGER;

CREATE UNIQUE INDEX IF NOT EXISTS idx_player_district_stats_player_match_district
    ON player_district_stats(player_id, match_id, district);

CREATE TABLE IF NOT EXISTS bases (
    id             SERIAL PRIMARY KEY,
    team_id        INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    match_id       INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
    district       INTEGER NOT NULL,
    link           TEXT NOT NULL,
    screenshot_url TEXT NOT NULL,
    submitted_by   BIGINT NOT NULL,
    tournament_id  INTEGER,
    submitted_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE bases
    ADD COLUMN IF NOT EXISTS tournament_id INTEGER,
    ADD COLUMN IF NOT EXISTS submitted_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ADD COLUMN IF NOT EXISTS updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW();

CREATE UNIQUE INDEX IF NOT EXISTS idx_bases_team_match_district
    ON bases(team_id, match_id, district);

-- ─────────────────────────────────────────────────────────────────────────────
-- 7. Qualifiers (Dual-Track Attacking & Defending + Sessions + Tie Discretion)
-- ─────────────────────────────────────────────────────────────────────────────

CREATE TABLE IF NOT EXISTS qualifier_scores (
    id             SERIAL PRIMARY KEY,
    team_id        INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    tournament_id  INTEGER NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,
    qualifier_type VARCHAR(20) NOT NULL DEFAULT 'attacking',
    district       INTEGER NOT NULL,
    stars          INTEGER NOT NULL,
    percent        INTEGER NOT NULL,
    submitted_by   BIGINT,
    submitted_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE qualifier_scores
    ADD COLUMN IF NOT EXISTS qualifier_type VARCHAR(20) NOT NULL DEFAULT 'attacking',
    ADD COLUMN IF NOT EXISTS submitted_at   TIMESTAMPTZ NOT NULL DEFAULT NOW();

ALTER TABLE qualifier_scores DROP CONSTRAINT IF EXISTS qualifier_type_check;
ALTER TABLE qualifier_scores ADD CONSTRAINT qualifier_type_check
    CHECK (qualifier_type IN ('attacking','defending'));

-- Convert legacy text district names in qualifier_scores if present
DO $$
DECLARE
    col_type TEXT;
BEGIN
    SELECT data_type INTO col_type
    FROM information_schema.columns
    WHERE table_schema = 'public' AND table_name = 'qualifier_scores' AND column_name = 'district';

    IF col_type IS NOT NULL AND col_type <> 'integer' THEN
        ALTER TABLE qualifier_scores
            ALTER COLUMN district TYPE INTEGER USING (
                CASE LOWER(TRIM(district::text))
                    WHEN 'capital peak' THEN 0
                    WHEN 'barbarian camp' THEN 1
                    WHEN 'wizard valley' THEN 2
                    WHEN 'balloon lagoon' THEN 3
                    WHEN 'builder''s workshop' THEN 4
                    WHEN 'dragon cliffs' THEN 5
                    WHEN 'golem quarry' THEN 6
                    WHEN 'skeleton park' THEN 7
                    WHEN 'goblin mines' THEN 8
                    ELSE NULLIF(regexp_replace(district::text, '[^0-9]', '', 'g'), '')::integer
                END
            );
    END IF;
END $$;

-- Migrate legacy single-track index to dual-track unique index
DROP INDEX IF EXISTS idx_qualifier_scores_team_district;
CREATE UNIQUE INDEX IF NOT EXISTS idx_qualifier_scores_team_track_district
    ON qualifier_scores(team_id, qualifier_type, district);

CREATE INDEX IF NOT EXISTS idx_qualifier_scores_tournament ON qualifier_scores(tournament_id);

CREATE TABLE IF NOT EXISTS qualifier_sessions (
    id              SERIAL PRIMARY KEY,
    tournament_id   INTEGER NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,
    team_id         INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    qualifier_type  VARCHAR(20) NOT NULL,
    scheduled_time  TIMESTAMPTZ,
    clan_tag        VARCHAR(32),
    clan_name       VARCHAR(100),
    status          VARCHAR(20) NOT NULL DEFAULT 'scheduled',
    phase1_started_at TIMESTAMPTZ,
    phase2_started_at TIMESTAMPTZ,
    completed_at    TIMESTAMPTZ,
    channel_id      BIGINT,
    message_id      BIGINT,
    admin_id        BIGINT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(tournament_id, team_id, qualifier_type)
);

CREATE TABLE IF NOT EXISTS qualifier_tie_resolutions (
    id            SERIAL PRIMARY KEY,
    tournament_id INTEGER NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,
    team_id       INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    keep_track    VARCHAR(20) NOT NULL CHECK (keep_track IN ('attacking','defending')),
    resolved_by   BIGINT NOT NULL,
    resolved_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(tournament_id, team_id)
);

-- ─────────────────────────────────────────────────────────────────────────────
-- 8. Normalize any legacy TIMESTAMP (without tz) columns to TIMESTAMPTZ (UTC)
-- ─────────────────────────────────────────────────────────────────────────────

DO $$
DECLARE
    rec RECORD;
BEGIN
    FOR rec IN
        SELECT table_name, column_name
        FROM information_schema.columns
        WHERE table_schema = 'public'
          AND data_type = 'timestamp without time zone'
    LOOP
        EXECUTE format(
            'ALTER TABLE %I ALTER COLUMN %I TYPE TIMESTAMPTZ USING %I AT TIME ZONE ''UTC''',
            rec.table_name, rec.column_name, rec.column_name
        );
    END LOOP;
END $$;

-- ─────────────────────────────────────────────────────────────────────────────
-- 9. Views
-- ─────────────────────────────────────────────────────────────────────────────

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
  AND a.is_voided = FALSE
GROUP BY a.attacker_id, m.tournament_id;
