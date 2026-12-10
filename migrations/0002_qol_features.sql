-- Multi-Tournament Bot v2.1 — QoL, Bracket Automation & Customizability Extensions

-- 1. Tournament Settings extensions (100% configurable per tournament)
ALTER TABLE tournament_settings
    ADD COLUMN IF NOT EXISTS blind_bans                    BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS auto_prep_timers              BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS allow_base_reuse              BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN IF NOT EXISTS archive_category_id           BIGINT,
    ADD COLUMN IF NOT EXISTS optimal_window_start_hour     INTEGER NOT NULL DEFAULT 16,
    ADD COLUMN IF NOT EXISTS optimal_window_end_hour       INTEGER NOT NULL DEFAULT 23,
    ADD COLUMN IF NOT EXISTS qualifier_base_notes_phase1   TEXT,
    ADD COLUMN IF NOT EXISTS qualifier_base_notes_phase2   TEXT,
    ADD COLUMN IF NOT EXISTS custom_district_hits          JSONB NOT NULL DEFAULT '{}'::jsonb;

-- 2. IANA timezone support for DST-aware scheduling
ALTER TABLE player_timezones
    ALTER COLUMN timezone_display TYPE VARCHAR(64),
    ADD COLUMN IF NOT EXISTS iana_tz VARCHAR(80);

-- 3. Matches extensions (custom per-match order override, bracket progression, missed dispatch alert)
ALTER TABLE matches
    ADD COLUMN IF NOT EXISTS custom_district_order         INTEGER[],
    ADD COLUMN IF NOT EXISTS missed_dispatch_notified      BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS next_bracket_created          BOOLEAN NOT NULL DEFAULT FALSE;

-- 4. Allow link-only staging in bases before screenshot upload (e.g. /base submit-bulk)
ALTER TABLE bases
    ALTER COLUMN screenshot_url SET DEFAULT '';

-- 5. Team Base Vault (preset layouts & reuse tracking)
CREATE TABLE IF NOT EXISTS team_base_vault (
    id                 SERIAL PRIMARY KEY,
    team_id            INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    tournament_id      INTEGER NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,
    district           INTEGER NOT NULL,
    label              VARCHAR(64) NOT NULL DEFAULT 'default',
    link               TEXT NOT NULL,
    screenshot_url     TEXT NOT NULL DEFAULT '',
    last_used_match_id INTEGER REFERENCES matches(id) ON DELETE SET NULL,
    created_by         BIGINT NOT NULL,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(team_id, district, label)
);

CREATE INDEX IF NOT EXISTS idx_team_base_vault_team ON team_base_vault(team_id);

-- 6. Interactive Match Time Proposals
CREATE TABLE IF NOT EXISTS match_proposals (
    id                   SERIAL PRIMARY KEY,
    match_id             INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
    tournament_id        INTEGER NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,
    proposed_by_team_id  INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    proposed_by_user_id  BIGINT NOT NULL,
    proposed_time        TIMESTAMPTZ NOT NULL,
    opponent_accepted_by BIGINT,
    opponent_accepted_at TIMESTAMPTZ,
    status               VARCHAR(20) NOT NULL DEFAULT 'pending',
    created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_match_proposals_match ON match_proposals(match_id, status);

-- 7. Player Violation & Disconnect Self-Reports -> Admin Action Queue
CREATE TABLE IF NOT EXISTS match_reports (
    id                SERIAL PRIMARY KEY,
    match_id          INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
    tournament_id     INTEGER NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,
    reported_team_id  INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    reporting_team_id INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    reporter_id       BIGINT NOT NULL,
    category          VARCHAR(40) NOT NULL,
    district          INTEGER,
    details           TEXT,
    status            VARCHAR(20) NOT NULL DEFAULT 'pending',
    resolved_by       BIGINT,
    resolved_at       TIMESTAMPTZ,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_match_reports_match ON match_reports(match_id, status);
