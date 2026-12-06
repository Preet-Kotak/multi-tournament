"""
Migration Script: Old single-tournament DB → New multi-tournament schema
Run once: python migrate.py

What this does:
  1. Drops all existing public schema tables (clean slate)
  2. Re-creates schema via bot's setup_schema()
  3. Creates the AI3 tournament record + settings
  4. Imports teams (with tournament_id)
  5. Imports team_members (roles unchanged: leader/sudo/member)
  6. Imports matches (all forced to 'completed', with tournament_id)
  7. Imports district_scores (with tournament_id via match)
  8. Imports attacks (with tournament_id via match)
  9. Imports player_district_stats (with tournament_id via match)
  10. Imports bases (with tournament_id)
  11. Imports qualifier_scores (district text → integer, with tournament_id)
  12. Imports player_timezones from team_members.timezone_offset
  13. Seeds super_admins from ADMIN_IDS
"""

import asyncio
import asyncpg
import os
import sys
from datetime import datetime
from dotenv import load_dotenv

load_dotenv()

DATABASE_URL = os.getenv("DATABASE_URL")
ADMIN_IDS    = [int(x) for x in os.getenv("ADMIN_IDS", "").split(",") if x.strip()]
GUILD_ID     = int(os.getenv("GUILD_ID"))

# ── Tournament metadata ───────────────────────────────────────────────────────
TOURNAMENT_NAME     = "Anshu Invitational 3"
TOURNAMENT_INITIALS = "AI3"
TOURNAMENT_STATUS   = "completed"

# ── District name → integer (new mapping) ────────────────────────────────────
DISTRICT_MAP = {
    "capital peak":       0,
    "barbarian camp":     1,
    "wizard valley":      2,
    "balloon lagoon":     3,
    "builder's workshop": 4,
    "dragon cliffs":      5,
    "golem quarry":       6,
    "skeleton park":      7,
    "goblin mines":       8,
}

# ── Channel/role IDs from old data (stored back into tournament_settings) ─────
# These are the real Discord IDs from the old .env — best-effort preservation
OLD_ENV = {
    "participant_role_id":      1377256342259105892,
    "admin_log_channel_id":     1397395086161215598,
    "announcements_channel_id": 1377131476524728351,
    "teams_channel_id":         1377217560457773086,
    "matches_category_id":      1528669828242735146,
    "teams_category_id":        1377661901164777583,
}


# ─────────────────────────────────────────────────────────────────────────────
# Old data (extracted from backup)
# ─────────────────────────────────────────────────────────────────────────────

OLD_TEAMS = [
    # (id, name, logo_url, is_approved, team_role_id, channel_id, created_at)
    (29, "Cockroach Party",   "https://cdn.discordapp.com/attachments/1516350100354498590/1516357737242693735/cockroach_janta_party_logo.jpg?ex=6a3259b1&is=6a310831&hm=d9a96a09ad6c7ce82660f5cf3b373e5c75a7d58b3afe03419febe31e05112048&", True,  1514550916282581014, 1514551035375648910, "2026-06-11 08:44:39.855341"),
    (37, "Aura Chaos",        "https://cdn.discordapp.com/attachments/1516350100354498590/1523908589088014526/aura_chaos_logo.png?ex=6a4dd1f8&is=6a4c8078&hm=1eeb2df7de35e44166218fd83861de8c80141560968bbf3ee879254e1c602a2e&",   True,  1523906575012593766, 1523906704918708305, "2026-07-07 04:20:41.727494"),
    (24, "Ivory Towers",      "https://cdn.discordapp.com/attachments/1516350100354498590/1516358047688298526/ivory_towers_logo.png?ex=6a3259fb&is=6a31087b&hm=d9bde023e60facd50277f7d28de9ab6ddbd82af0247d76b6826760d5467a31af&",   True,  1513233793421672448, 1513234001761140816, "2026-06-07 17:31:01.346289"),
    (12, "Cleanup Crew",      "https://cdn.discordapp.com/attachments/1516350100354498590/1516358520512184320/cleanup_crew_logo.png?ex=6a325a6b&is=6a3108eb&hm=909aaf9ba49e98eb3d73dd8bd5589c95109932adc8bc2f27560912493fb2d84d&", True,  1513024039516508311, 1513024073821851669, "2026-06-07 03:37:23.986594"),
    (6,  "Rude Camels",       "https://cdn.discordapp.com/attachments/1516350100354498590/1516358937459560509/rude_camels_logo.png?ex=6a325acf&is=6a31094f&hm=fc980df2d2d4f6a4305b7da3da32900abae5503c916c277ddac80491881cd1df&",   True,  1512864812852576447, 1512864930477641758, "2026-06-06 17:04:42.729916"),
    (5,  "The FOONS!",        "https://cdn.discordapp.com/attachments/1516350100354498590/1516360119015837747/the_foons_logo.png?ex=6a325be8&is=6a310a68&hm=3de284caeebb7bfb822228635dae7908779c64740ecbc6db9482e9d870d11a33&",   True,  1512857372681306222, 1512858019166294228, "2026-06-06 16:35:06.047074"),
    (39, "Mattress Team",     "https://cdn.discordapp.com/attachments/1516350100354498590/1524478376256081950/mattress_team_logo.jpg?ex=6a4fe4a0&is=6a4e9320&hm=c4bd12aced08c2c2115af0dfd60ce8a6928e3f6fc4daf60f687aaaa481f94195&",  True,  1524467476216152174, 1524468367233122475, "2026-07-08 17:29:31.708587"),
    (26, "TEAM PENETRATORS",  "https://cdn.discordapp.com/attachments/1516350100354498590/1520024771084030062/team_penetrators_logo.png?ex=6a3fb0e2&is=6a3e5f62&hm=95f2a3ce483f01b0237359f029e3756ccbc54dc093ee5dfc73a0b15990065889&", True,  1513952326560256000, 1513952359875744061, "2026-06-09 17:06:04.924054"),
    (38, "Espadas",           "https://cdn.discordapp.com/attachments/1516350100354498590/1524482029344002058/espadas_logo.webp?ex=6a4fe807&is=6a4e9687&hm=7bb596f8cd62bad70111b432d9ffe93ce7423b8f6a0980443b3fb85ed72db769&",      True,  1523963892290682951, 1523968294946603038, "2026-07-07 08:08:27.571708"),
    (33, "Elite Four",        "https://cdn.discordapp.com/attachments/1516350100354498590/1521203274508664862/elite_four_logo.jpg?ex=6a43fa73&is=6a42a8f3&hm=610211143136a0c080d879a8b7e15e9021fba62f75c09b9659da7e8417f84aeb&",   True,  1521202948514906153, 1521203013673423028, "2026-06-29 17:17:27.355924"),
    (11, "The Capitalists",   "https://cdn.discordapp.com/attachments/1516350100354498590/1525967067432615976/the_capitalists_logo.jpg?ex=6a554f13&is=6a53fd93&hm=935482f4a1f14263271c5b45600bc282359eb55ffabbcb57a1b2be3df49326c3&", True,  1512888021819850944, 1512888431645294773, "2026-06-06 18:36:54.166413"),
    (42, "Win or Booze",      "https://cdn.discordapp.com/attachments/1516350100354498590/1527355583697780877/win_or_booze_logo.png?ex=6a5a5c3c&is=6a590abc&hm=b4dd4a9916b434c34ad30505927d2b88a05dcb53a79550161679c8ad4d8885c2&",  True,  1527347822100353135, 1527353484616273950, "2026-07-16 16:14:59.179192"),
    (43, "Awdh)#@(874rr",     None,                                                                                                                                                                                                       False, 1528722872233754757, None,                "2026-07-20 11:18:57.198480"),
]

OLD_TEAM_MEMBERS = [
    # (id, team_id, user_id, role, timezone_offset)
    (207, 37, 1385631764541608086, "leader", "+00:00"),
    (208, 37, 848108072119435264,  "member", "+00:00"),
    (209, 37, 1391728823447326770, "member", "+00:00"),
    (210, 38, 711959035238285443,  "leader", "+00:00"),
    (211, 38, 941351197686788226,  "member", "+00:00"),
    (212, 38, 981200748379504640,  "member", "+00:00"),
    (235, 29, 1365609205997768796, "member", "+03:30"),
    (244, 43, 1279092301825704038, "leader", "+00:00"),
    (245, 43, 1510636660373717203, "member", "+00:00"),
    (246, 43, 235148962103951360,  "member", "+00:00"),
    (191, 12, 235648483003072512,  "sudo",   "+05:30"),
    (195, 24, 1217801028989354036, "sudo",   "+08:00"),
    (218, 39, 687228500863746049,  "sudo",   "+02:00"),
    (192, 12, 753721152668434515,  "sudo",   "-04:00"),
    (166, 33, 1170738624816492654, "leader", "+00:00"),
    (167, 33, 603032667432419339,  "member", "+00:00"),
    (169, 33, 573591880193802273,  "member", "+00:00"),
    (231, 26, 1377966923501011005, "sudo",   "+08:00"),
    (228, 26, 842215005185507368,  "sudo",   "-04:00"),
    (230, 26, 216943488359596032,  "sudo",   "+02:00"),
    (229, 26, 1024339937186820157, "sudo",   "+05:30"),
    (132, 5,  284509170412027905,  "sudo",   "-04:00"),
    (241, 42, 766507661113163786,  "leader", "+00:00"),
    (242, 42, 864753817383075841,  "member", "+00:00"),
    (243, 42, 1460933245863596072, "member", "+00:00"),
    (168, 33, 278989633604419584,  "member", "+02:00"),
    (227, 26, 1220278253588058217, "leader", "+05:30"),
    (194, 24, 880228443206332487,  "member", "+02:00"),
    (197, 24, 1054020351291572235, "member", "+02:00"),
    (196, 24, 1100677199553646654, "member", "+02:00"),
    (193, 24, 835212906618159114,  "leader", "+01:00"),
    (45,  11, 596430641374167052,  "leader", "+02:00"),
    (133, 5,  1259384927527637032, "member", "-04:00"),
    (47,  11, 1202997096572256259, "member", "+02:00"),
    (134, 5,  920112329344036924,  "member", "-04:00"),
    (131, 5,  418247253807857664,  "leader", "-04:00"),
    (46,  11, 935804460003909642,  "member", "+02:00"),
    (188, 12, 1443611338566799450, "leader", "+10:00"),
    (190, 12, 491928859135180800,  "member", "+08:00"),
    (232, 29, 567952765062742016,  "leader", "+05:30"),
    (233, 29, 1350194680008015872, "member", "+05:30"),
    (189, 12, 1232632525541871616, "member", "+05:30"),
    (236, 29, 689218788784078856,  "member", "+02:00"),
    (217, 39, 1247074276855648282, "leader", "+02:00"),
    (219, 39, 472441643698749441,  "member", "+02:00"),
    (220, 39, 1493342825410990161, "member", "+02:00"),
    (179, 6,  818010224778543126,  "member", "+08:00"),
    (180, 6,  1269103501439668287, "member", "+08:00"),
    (181, 6,  783252872266514452,  "member", "+02:00"),
    (178, 6,  576790658094989315,  "leader", "+03:00"),
    (182, 6,  459020290551447552,  "member", "+09:00"),
    (234, 29, 1268979959020654634, "member", "+08:00"),
]

OLD_MATCHES = [
    # (id, team1_id, team2_id, channel_id, scheduled_time, embed_message_id, match_number)
    (3,  5,  12, 1528662827924197407, "2026-08-01 11:00:45", 1533067634445123604, 1),
    (4,  24, 26, 1528663097923997746, "2026-08-02 10:00:00", 1533412643744780338, 1),
    (5,  11, 29, 1528663274395009096, "2026-08-03 17:00:00", 1533880453646389281, 1),
    (6,  39, 6,  1528663407774142565, "2026-08-01 14:00:00", 1533122447589773334, 1),
    (7,  5,  6,  1533145784810475590, "2026-08-09 11:00:00", 1535968109796659280, 1),
    (8,  12, 39, 1533145843211833464, "2026-08-06 10:30:00", 1534874806451699742, 1),
    (9,  11, 26, 1533914215511883937, "2026-08-09 09:00:00", 1535935443072327680, 1),
    (10, 24, 29, 1533914345526788327, "2026-08-09 15:00:00", 1536026392238489691, 1),
    (11, 5,  11, 1535994746894557225, "2026-08-16 15:00:00", 1538563542540746834, 1),
    (12, 29, 39, 1536060294713970828, "2026-08-18 17:00:00", 1539319961829507122, 1),
    (13, 6,  24, 1536060378025562327, "2026-08-16 16:00:00", 1538617859461226607, 1),
    (15, 11, 39, 1539349794995175474, "2026-08-20 20:00:00", 1540108262635208797, 1),
    (16, 6,  39, 1539350557263929454, "2026-08-25 13:00:00", 1541794539264671866, 2),
    (17, 24, 6,  1541823279273218180, "2026-09-04 11:00:00", 1545418105650413628, 2),
]


# ─────────────────────────────────────────────────────────────────────────────
# Helpers
# ─────────────────────────────────────────────────────────────────────────────

def parse_dt(s):
    """Parse a timestamp string to datetime, return None if null."""
    if s is None or s == r"\N":
        return None
    return datetime.fromisoformat(s)

def tz_offset_to_minutes(offset_str: str) -> int:
    """Convert '+05:30' or '-04:00' to integer minutes."""
    try:
        sign = 1 if offset_str.startswith("+") else -1
        parts = offset_str.lstrip("+-").split(":")
        hours = int(parts[0])
        minutes = int(parts[1]) if len(parts) > 1 else 0
        return sign * (hours * 60 + minutes)
    except Exception:
        return 0

def tz_offset_to_display(offset_str: str) -> str:
    """Convert '+05:30' to 'UTC+5:30'."""
    try:
        sign = "+" if offset_str.startswith("+") else "-"
        parts = offset_str.lstrip("+-").split(":")
        h = int(parts[0])
        m = int(parts[1]) if len(parts) > 1 else 0
        if m:
            return f"UTC{sign}{h}:{m:02d}"
        return f"UTC{sign}{h}"
    except Exception:
        return "UTC"


# ─────────────────────────────────────────────────────────────────────────────
# Main migration
# ─────────────────────────────────────────────────────────────────────────────

async def migrate():
    print("Connecting to database...")
    conn = await asyncpg.connect(DATABASE_URL, statement_cache_size=0)

    try:
        # ── Step 1: Drop everything in public schema ──────────────────────────
        print("\n[1/13] Dropping all public schema tables...")
        await conn.execute("""
            DO $$ DECLARE
                r RECORD;
            BEGIN
                FOR r IN (
                    SELECT tablename FROM pg_tables
                    WHERE schemaname = 'public'
                ) LOOP
                    EXECUTE 'DROP TABLE IF EXISTS public.' || quote_ident(r.tablename) || ' CASCADE';
                END LOOP;
            END $$;
        """)
        await conn.execute("DROP VIEW IF EXISTS qualifier_scores_visible CASCADE;")
        await conn.execute("DROP VIEW IF EXISTS player_tournament_stats CASCADE;")
        print("   ✓ All tables dropped")

        # ── Step 2: Re-create schema from scratch ─────────────────────────────
        print("\n[2/13] Creating new schema...")
        await conn.execute("""
            CREATE TABLE tournaments (
                id          SERIAL PRIMARY KEY,
                name        TEXT NOT NULL,
                initials    VARCHAR(4) NOT NULL UNIQUE,
                description TEXT,
                status      TEXT NOT NULL DEFAULT 'setup',
                server_id   BIGINT,
                created_by  BIGINT,
                is_deleted  BOOLEAN DEFAULT FALSE,
                created_at  TIMESTAMP DEFAULT NOW(),
                updated_at  TIMESTAMP DEFAULT NOW(),
                CONSTRAINT status_check CHECK (
                    status IN ('setup','registration','qualifier','active','paused','completed')
                )
            );
        """)
        await conn.execute("CREATE INDEX idx_tournaments_server ON tournaments(server_id);")

        await conn.execute("""
            CREATE TABLE tournament_settings (
                id                       SERIAL PRIMARY KEY,
                tournament_id            INTEGER UNIQUE NOT NULL
                                             REFERENCES tournaments(id) ON DELETE CASCADE,
                admin_category_id        BIGINT,
                matches_category_id      BIGINT,
                teams_category_id        BIGINT,
                updates_category_id      BIGINT,
                admin_log_channel_id     BIGINT,
                admin_image_channel_id   BIGINT,
                admin_chat_channel_id    BIGINT,
                announcements_channel_id BIGINT,
                results_channel_id       BIGINT,
                teams_channel_id         BIGINT,
                admin_role_id            BIGINT,
                participant_role_id      BIGINT,
                enabled_districts        INTEGER[] DEFAULT ARRAY[0,1,2,3,4,5,6,7,8],
                qualifier_districts      INTEGER[] DEFAULT ARRAY[0,1,2,3,4,5],
                has_qualifiers           BOOLEAN DEFAULT TRUE,
                min_team_members         INTEGER,
                max_team_members         INTEGER,
                created_at               TIMESTAMP DEFAULT NOW(),
                updated_at               TIMESTAMP DEFAULT NOW()
            );
        """)

        await conn.execute("""
            CREATE TABLE tournament_admins (
                id            SERIAL PRIMARY KEY,
                tournament_id INTEGER NOT NULL REFERENCES tournaments(id) ON DELETE CASCADE,
                user_id       BIGINT NOT NULL,
                assigned_at   TIMESTAMP DEFAULT NOW(),
                assigned_by   BIGINT,
                UNIQUE(tournament_id, user_id)
            );
        """)

        await conn.execute("""
            CREATE TABLE super_admins (
                user_id  BIGINT PRIMARY KEY,
                added_at TIMESTAMP DEFAULT NOW(),
                added_by BIGINT
            );
        """)

        await conn.execute("""
            CREATE TABLE teams (
                id            SERIAL PRIMARY KEY,
                tournament_id INTEGER REFERENCES tournaments(id) ON DELETE CASCADE,
                name          TEXT NOT NULL,
                logo_url      TEXT,
                is_approved   BOOLEAN DEFAULT FALSE,
                team_role_id  BIGINT,
                channel_id    BIGINT,
                role_id       BIGINT,
                created_at    TIMESTAMP DEFAULT NOW()
            );
        """)
        await conn.execute("CREATE INDEX idx_teams_tournament ON teams(tournament_id);")

        await conn.execute("""
            CREATE TABLE team_members (
                id       SERIAL PRIMARY KEY,
                team_id  INTEGER REFERENCES teams(id) ON DELETE CASCADE,
                user_id  BIGINT NOT NULL,
                role     TEXT,
                CONSTRAINT team_members_role_check
                    CHECK (role = ANY (ARRAY['leader','sudo','member']))
            );
        """)

        await conn.execute("""
            CREATE TABLE matches (
                id                   SERIAL PRIMARY KEY,
                tournament_id        INTEGER REFERENCES tournaments(id) ON DELETE CASCADE,
                team1_id             INTEGER REFERENCES teams(id),
                team2_id             INTEGER REFERENCES teams(id),
                channel_id           BIGINT,
                match_channel_id     BIGINT,
                status               TEXT DEFAULT 'pending',
                scheduled_time       TIMESTAMP,
                embed_message_id     BIGINT,
                scoreboard_message_id BIGINT,
                scoreboard_channel_id BIGINT,
                completed_at         TIMESTAMP,
                match_number         INTEGER DEFAULT 1,
                CONSTRAINT matches_status_check
                    CHECK (status = ANY (ARRAY['pending','scheduled','active','completed','cancelled']))
            );
        """)
        await conn.execute("CREATE INDEX idx_matches_tournament ON matches(tournament_id);")

        await conn.execute("""
            CREATE TABLE district_scores (
                id               SERIAL PRIMARY KEY,
                match_id         INTEGER REFERENCES matches(id) ON DELETE CASCADE,
                team_id          INTEGER REFERENCES teams(id),
                district         INTEGER,
                current_stars    INTEGER DEFAULT 0,
                current_percent  INTEGER DEFAULT 0,
                attack1_done     BOOLEAN DEFAULT FALSE,
                attack2_done     BOOLEAN DEFAULT FALSE,
                is_overridden    BOOLEAN DEFAULT FALSE,
                override_stars   INTEGER,
                override_percent INTEGER,
                CONSTRAINT district_scores_district_check
                    CHECK (district >= 0 AND district <= 8)
            );
        """)
        await conn.execute("CREATE INDEX idx_district_scores_tournament ON district_scores(match_id);")

        await conn.execute("""
            CREATE TABLE attacks (
                id              SERIAL PRIMARY KEY,
                match_id        INTEGER REFERENCES matches(id) ON DELETE CASCADE,
                team_id         INTEGER REFERENCES teams(id),
                district        INTEGER,
                attack_num      INTEGER,
                attacker_id     BIGINT NOT NULL,
                stars_before    INTEGER,
                percent_before  INTEGER,
                stars_after     INTEGER,
                percent_after   INTEGER,
                timestamp       TIMESTAMP DEFAULT NOW(),
                CONSTRAINT attacks_attack_num_check CHECK (attack_num = ANY (ARRAY[1,2])),
                CONSTRAINT attacks_district_check   CHECK (district >= 0 AND district <= 8)
            );
        """)
        await conn.execute("CREATE INDEX idx_attacks_tournament ON attacks(match_id);")

        await conn.execute("""
            CREATE TABLE player_district_stats (
                id             SERIAL PRIMARY KEY,
                player_id      BIGINT NOT NULL,
                match_id       INTEGER REFERENCES matches(id) ON DELETE CASCADE,
                district       INTEGER,
                completed      BOOLEAN DEFAULT FALSE,
                final_stars    INTEGER DEFAULT 0,
                final_percent  INTEGER DEFAULT 0,
                CONSTRAINT player_district_stats_district_check
                    CHECK (district >= 0 AND district <= 8)
            );
        """)
        await conn.execute("CREATE INDEX idx_player_district_stats_tournament ON player_district_stats(match_id);")

        await conn.execute("""
            CREATE TABLE bases (
                id             SERIAL PRIMARY KEY,
                tournament_id  INTEGER REFERENCES tournaments(id) ON DELETE CASCADE,
                team_id        INTEGER REFERENCES teams(id),
                match_id       INTEGER REFERENCES matches(id) ON DELETE CASCADE,
                district       INTEGER,
                link           TEXT NOT NULL,
                screenshot_url TEXT NOT NULL,
                submitted_by   BIGINT NOT NULL,
                submitted_at   TIMESTAMP DEFAULT NOW(),
                CONSTRAINT bases_district_check CHECK (district >= 0 AND district <= 8)
            );
        """)
        await conn.execute("CREATE INDEX idx_bases_tournament ON bases(tournament_id);")

        await conn.execute("""
            CREATE TABLE qualifier_scores (
                id            SERIAL PRIMARY KEY,
                tournament_id INTEGER REFERENCES tournaments(id) ON DELETE CASCADE,
                team_id       INTEGER REFERENCES teams(id),
                district      INTEGER NOT NULL,
                stars         INTEGER NOT NULL,
                percent       INTEGER NOT NULL,
                submitted_by  BIGINT NOT NULL,
                submitted_at  TIMESTAMP DEFAULT NOW(),
                CONSTRAINT qualifier_scores_stars_check   CHECK (stars >= 0 AND stars <= 3),
                CONSTRAINT qualifier_scores_percent_check CHECK (percent >= 0 AND percent <= 100)
            );
        """)
        await conn.execute("CREATE INDEX idx_qualifier_scores_tournament ON qualifier_scores(tournament_id);")
        await conn.execute("""
            CREATE UNIQUE INDEX idx_qualifier_scores_team_district
                ON qualifier_scores(team_id, district);
        """)

        await conn.execute("""
            CREATE TABLE player_timezones (
                user_id                 BIGINT PRIMARY KEY,
                timezone_offset_minutes INTEGER NOT NULL DEFAULT 0,
                timezone_display        VARCHAR(10) NOT NULL DEFAULT 'UTC',
                updated_at              TIMESTAMP DEFAULT NOW()
            );
        """)

        await conn.execute("""
            CREATE TABLE settings (
                id         SERIAL PRIMARY KEY,
                key        VARCHAR(255) UNIQUE NOT NULL,
                value      TEXT NOT NULL,
                created_at TIMESTAMP DEFAULT NOW(),
                updated_at TIMESTAMP DEFAULT NOW()
            );
        """)
        await conn.execute("CREATE INDEX idx_settings_key ON settings(key);")

        # Views
        await conn.execute("""
            CREATE VIEW qualifier_scores_visible AS
            SELECT
                qs.*,
                t.status AS tournament_status,
                CASE
                    WHEN t.status = 'qualifier'                      THEN FALSE
                    WHEN t.status IN ('active','completed','paused') THEN TRUE
                    ELSE FALSE
                END AS is_visible
            FROM qualifier_scores qs
            JOIN tournaments t ON qs.tournament_id = t.id;
        """)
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
        print("   ✓ Schema created")

        # ── Step 3: Create AI3 tournament ─────────────────────────────────────
        print(f"\n[3/13] Creating tournament: {TOURNAMENT_NAME} ({TOURNAMENT_INITIALS})...")
        tournament_id = await conn.fetchval("""
            INSERT INTO tournaments (name, initials, status, server_id, created_by)
            VALUES ($1, $2, $3, $4, $5)
            RETURNING id
        """, TOURNAMENT_NAME, TOURNAMENT_INITIALS, TOURNAMENT_STATUS, GUILD_ID, ADMIN_IDS[0])

        await conn.execute("""
            INSERT INTO tournament_settings (
                tournament_id,
                participant_role_id,
                admin_log_channel_id,
                announcements_channel_id,
                teams_channel_id,
                matches_category_id,
                teams_category_id,
                enabled_districts,
                qualifier_districts,
                has_qualifiers
            ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
        """,
            tournament_id,
            OLD_ENV["participant_role_id"],
            OLD_ENV["admin_log_channel_id"],
            OLD_ENV["announcements_channel_id"],
            OLD_ENV["teams_channel_id"],
            OLD_ENV["matches_category_id"],
            OLD_ENV["teams_category_id"],
            [0,1,2,3,4,5,6,7,8],
            [0,1,2,3,4,5],
            True,
        )
        print(f"   ✓ Tournament ID: {tournament_id}")

        # ── Step 4: Super admins ──────────────────────────────────────────────
        print(f"\n[4/13] Seeding {len(ADMIN_IDS)} super admins...")
        for uid in ADMIN_IDS:
            await conn.execute("""
                INSERT INTO super_admins (user_id) VALUES ($1)
                ON CONFLICT (user_id) DO NOTHING
            """, uid)
            # Also add as tournament admin
            await conn.execute("""
                INSERT INTO tournament_admins (tournament_id, user_id)
                VALUES ($1, $2)
                ON CONFLICT DO NOTHING
            """, tournament_id, uid)
        print(f"   ✓ Super admins and tournament admins seeded")

        # ── Step 5: Teams ─────────────────────────────────────────────────────
        print(f"\n[5/13] Importing {len(OLD_TEAMS)} teams...")
        # We need to map old team IDs → new team IDs (SERIAL may differ if we
        # force the sequence, but we'll set IDs explicitly using setval after)
        # To keep old IDs intact we temporarily override the sequence.
        max_team_id = max(t[0] for t in OLD_TEAMS)
        for (old_id, name, logo_url, is_approved, team_role_id, channel_id, created_at) in OLD_TEAMS:
            await conn.execute("""
                INSERT INTO teams (id, tournament_id, name, logo_url, is_approved,
                                   team_role_id, channel_id, created_at)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            """, old_id, tournament_id, name, logo_url, is_approved,
                 team_role_id, channel_id, parse_dt(created_at))
        # Advance sequence past highest ID
        await conn.execute(f"SELECT setval('teams_id_seq', {max_team_id + 1}, false);")
        print(f"   ✓ Teams imported (sequence set to {max_team_id + 1})")

        # ── Step 6: Team members ──────────────────────────────────────────────
        print(f"\n[6/13] Importing {len(OLD_TEAM_MEMBERS)} team members...")
        max_tm_id = max(m[0] for m in OLD_TEAM_MEMBERS)
        for (old_id, team_id, user_id, role, _tz) in OLD_TEAM_MEMBERS:
            await conn.execute("""
                INSERT INTO team_members (id, team_id, user_id, role)
                VALUES ($1, $2, $3, $4)
            """, old_id, team_id, user_id, role)
        await conn.execute(f"SELECT setval('team_members_id_seq', {max_tm_id + 1}, false);")
        print(f"   ✓ Team members imported")

        # ── Step 7: Matches ───────────────────────────────────────────────────
        print(f"\n[7/13] Importing {len(OLD_MATCHES)} matches (all → completed)...")
        max_match_id = max(m[0] for m in OLD_MATCHES)
        for (old_id, t1, t2, channel_id, sched_time, embed_msg_id, match_num) in OLD_MATCHES:
            await conn.execute("""
                INSERT INTO matches (id, tournament_id, team1_id, team2_id,
                                     channel_id, match_channel_id, status,
                                     scheduled_time, embed_message_id, match_number,
                                     completed_at)
                VALUES ($1,$2,$3,$4,$5,$5,'completed',$6,$7,$8,$6)
            """, old_id, tournament_id, t1, t2, channel_id, parse_dt(sched_time), embed_msg_id, match_num)
        await conn.execute(f"SELECT setval('matches_id_seq', {max_match_id + 1}, false);")
        print(f"   ✓ Matches imported")

        # ── Steps 8-10: bulk-copy from backup file ────────────────────────────
        # We read the backup and parse COPY blocks for district_scores,
        # attacks, player_district_stats, bases

        backup_path = "db_cluster-02-10-2026@01-39-09.backup"
        with open(backup_path, "r", encoding="utf-8") as f:
            backup = f.read()

        def extract_copy_rows(table: str) -> list[list[str]]:
            import re
            pattern = rf"COPY public\.{table} \(([^)]+)\) FROM stdin;\n(.*?)\\\."
            m = re.search(pattern, backup, re.DOTALL)
            if not m:
                return [], []
            cols = [c.strip().strip('"') for c in m.group(1).split(",")]
            rows = []
            for line in m.group(2).strip().split("\n"):
                if line.strip():
                    rows.append(line.split("\t"))
            return cols, rows

        def val(v):
            return None if v == r"\N" else v

        # ── Step 8: district_scores ───────────────────────────────────────────
        cols, rows = extract_copy_rows("district_scores")
        print(f"\n[8/13] Importing {len(rows)} district_scores rows...")
        ci = {c: i for i, c in enumerate(cols)}
        max_ds_id = 0
        ds_records = []
        for row in rows:
            rid = int(row[ci["id"]])
            max_ds_id = max(max_ds_id, rid)
            ds_records.append((
                rid,
                int(row[ci["match_id"]]),
                int(row[ci["team_id"]]),
                int(row[ci["district"]]),
                int(row[ci["current_stars"]]),
                int(row[ci["current_percent"]]),
                row[ci["attack1_done"]] == "t",
                row[ci["attack2_done"]] == "t",
                row[ci["is_overridden"]] == "t",
                int(val(row[ci["override_stars"]])) if val(row[ci["override_stars"]]) else None,
                int(val(row[ci["override_percent"]])) if val(row[ci["override_percent"]]) else None,
            ))
        await conn.executemany("""
            INSERT INTO district_scores
                (id, match_id, team_id, district, current_stars, current_percent,
                 attack1_done, attack2_done, is_overridden, override_stars, override_percent)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
        """, ds_records)
        await conn.execute(f"SELECT setval('district_scores_id_seq', {max_ds_id + 1}, false);")
        print(f"   ✓ district_scores imported")

        # ── Step 9: attacks ───────────────────────────────────────────────────
        cols, rows = extract_copy_rows("attacks")
        print(f"\n[9/13] Importing {len(rows)} attacks rows...")
        ci = {c: i for i, c in enumerate(cols)}
        max_a_id = 0
        a_records = []
        for row in rows:
            rid = int(row[ci["id"]])
            max_a_id = max(max_a_id, rid)
            a_records.append((
                rid,
                int(row[ci["match_id"]]),
                int(row[ci["team_id"]]),
                int(row[ci["district"]]),
                int(row[ci["attack_num"]]),
                int(row[ci["attacker_id"]]),
                int(row[ci["stars_before"]]),
                int(row[ci["percent_before"]]),
                int(row[ci["stars_after"]]),
                int(row[ci["percent_after"]]),
                parse_dt(val(row[ci["timestamp"]])),
            ))
        await conn.executemany("""
            INSERT INTO attacks
                (id, match_id, team_id, district, attack_num, attacker_id,
                 stars_before, percent_before, stars_after, percent_after, timestamp)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
        """, a_records)
        await conn.execute(f"SELECT setval('attacks_id_seq', {max_a_id + 1}, false);")
        print(f"   ✓ attacks imported")

        # ── Step 10: player_district_stats ────────────────────────────────────
        cols, rows = extract_copy_rows("player_district_stats")
        print(f"\n[10/13] Importing {len(rows)} player_district_stats rows...")
        ci = {c: i for i, c in enumerate(cols)}
        max_pds_id = 0
        pds_records = []
        for row in rows:
            rid = int(row[ci["id"]])
            max_pds_id = max(max_pds_id, rid)
            pds_records.append((
                rid,
                int(row[ci["player_id"]]),
                int(row[ci["match_id"]]),
                int(row[ci["district"]]),
                row[ci["completed"]] == "t",
                int(row[ci["final_stars"]]),
                int(row[ci["final_percent"]]),
            ))
        await conn.executemany("""
            INSERT INTO player_district_stats
                (id, player_id, match_id, district, completed, final_stars, final_percent)
            VALUES ($1,$2,$3,$4,$5,$6,$7)
        """, pds_records)
        await conn.execute(f"SELECT setval('player_district_stats_id_seq', {max_pds_id + 1}, false);")
        print(f"   ✓ player_district_stats imported")

        # ── Step 11: bases ────────────────────────────────────────────────────
        cols, rows = extract_copy_rows("bases")
        print(f"\n[11/13] Importing {len(rows)} bases rows...")
        ci = {c: i for i, c in enumerate(cols)}
        max_b_id = 0
        b_records = []
        for row in rows:
            rid = int(row[ci["id"]])
            max_b_id = max(max_b_id, rid)
            b_records.append((
                rid,
                tournament_id,
                int(row[ci["team_id"]]),
                int(row[ci["match_id"]]),
                int(row[ci["district"]]),
                row[ci["link"]],
                row[ci["screenshot_url"]],
                int(row[ci["submitted_by"]]),
            ))
        await conn.executemany("""
            INSERT INTO bases
                (id, tournament_id, team_id, match_id, district,
                 link, screenshot_url, submitted_by)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
        """, b_records)
        await conn.execute(f"SELECT setval('bases_id_seq', {max_b_id + 1}, false);")
        print(f"   ✓ bases imported")

        # ── Step 12: qualifier_scores (text district → integer) ───────────────
        cols, rows = extract_copy_rows("qualifier_scores")
        print(f"\n[12/13] Importing {len(rows)} qualifier_scores rows (text → int district)...")
        ci = {c: i for i, c in enumerate(cols)}
        skipped = 0
        max_qs_id = 0
        qs_records = []
        for row in rows:
            rid = int(row[ci["id"]])
            max_qs_id = max(max_qs_id, rid)
            district_name = row[ci["district"]].strip().lower()
            district_int  = DISTRICT_MAP.get(district_name)
            if district_int is None:
                print(f"   ⚠ Unknown district '{row[ci['district']]}' — skipping row {rid}")
                skipped += 1
                continue
            qs_records.append((
                rid,
                tournament_id,
                int(row[ci["team_id"]]),
                district_int,
                int(row[ci["stars"]]),
                int(row[ci["percent"]]),
                int(row[ci["submitted_by"]]),
                parse_dt(val(row[ci["submitted_at"]])),
            ))
        await conn.executemany("""
            INSERT INTO qualifier_scores
                (id, tournament_id, team_id, district, stars, percent, submitted_by, submitted_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
            ON CONFLICT (team_id, district) DO NOTHING
        """, qs_records)
        await conn.execute(f"SELECT setval('qualifier_scores_id_seq', {max_qs_id + 1}, false);")
        print(f"   ✓ qualifier_scores imported ({skipped} skipped)")

        # ── Step 13: player_timezones from team_members ───────────────────────
        print(f"\n[13/13] Importing player timezones from team_members...")
        seen = set()
        tz_count = 0
        for (_id, _team_id, user_id, _role, tz_offset) in OLD_TEAM_MEMBERS:
            if user_id in seen:
                continue
            seen.add(user_id)
            minutes = tz_offset_to_minutes(tz_offset)
            display = tz_offset_to_display(tz_offset)
            await conn.execute("""
                INSERT INTO player_timezones (user_id, timezone_offset_minutes, timezone_display)
                VALUES ($1, $2, $3)
                ON CONFLICT (user_id) DO UPDATE
                    SET timezone_offset_minutes = EXCLUDED.timezone_offset_minutes,
                        timezone_display        = EXCLUDED.timezone_display
            """, user_id, minutes, display)
            tz_count += 1
        print(f"   ✓ {tz_count} player timezones imported")

        # ── Summary ───────────────────────────────────────────────────────────
        print("\n" + "="*60)
        print("✅ Migration complete!")
        print(f"   Tournament : {TOURNAMENT_NAME} ({TOURNAMENT_INITIALS}) — ID {tournament_id}")
        print(f"   Teams      : {len(OLD_TEAMS)}")
        print(f"   Members    : {len(OLD_TEAM_MEMBERS)}")
        print(f"   Matches    : {len(OLD_MATCHES)} (all completed)")

        # Quick row counts to verify
        for table in ["teams","team_members","matches","district_scores",
                      "attacks","player_district_stats","bases","qualifier_scores",
                      "player_timezones","super_admins","tournament_admins"]:
            n = await conn.fetchval(f"SELECT COUNT(*) FROM {table}")
            print(f"   {table:<30} {n:>5} rows")

    except Exception as e:
        print(f"\n❌ Migration failed: {e}")
        import traceback
        traceback.print_exc()
        sys.exit(1)
    finally:
        await conn.close()


if __name__ == "__main__":
    asyncio.run(migrate())
