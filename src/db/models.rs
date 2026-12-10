#![allow(dead_code)]

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TournamentType {
    Offensive,
    Defensive,
}

impl TournamentType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Offensive => "offensive",
            Self::Defensive => "defensive",
        }
    }

    pub fn parse(s: &str) -> Self {
        if s.eq_ignore_ascii_case("defensive") {
            Self::Defensive
        } else {
            Self::Offensive
        }
    }

    pub fn display_label(&self) -> &'static str {
        match self {
            Self::Offensive => "Offensive (Normal)",
            Self::Defensive => "Defensive",
        }
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct Tournament {
    pub id: i32,
    pub name: String,
    pub initials: String,
    pub tournament_type: String,
    pub status: String,
    pub server_id: Option<i64>,
    pub created_by: Option<i64>,
    pub description: Option<String>,
    pub is_deleted: bool,
    pub created_at: DateTime<Utc>,
}

impl Tournament {
    pub fn kind(&self) -> TournamentType {
        TournamentType::parse(&self.tournament_type)
    }

    pub fn is_defensive(&self) -> bool {
        self.kind() == TournamentType::Defensive
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct TournamentSettings {
    pub id: i32,
    pub tournament_id: i32,

    pub admin_category_id: Option<i64>,
    pub matches_category_id: Option<i64>,
    pub teams_category_id: Option<i64>,
    pub updates_category_id: Option<i64>,
    pub admin_log_channel_id: Option<i64>,
    pub admin_image_channel_id: Option<i64>,
    pub admin_chat_channel_id: Option<i64>,
    pub announcements_channel_id: Option<i64>,
    pub results_channel_id: Option<i64>,
    pub teams_channel_id: Option<i64>,
    pub admin_role_id: Option<i64>,
    pub participant_role_id: Option<i64>,

    pub enabled_districts: Vec<i32>,
    pub qualifier_districts: Vec<i32>,
    pub has_qualifiers: bool,

    pub attacking_qualifier_districts: Vec<i32>,
    pub defending_qualifier_districts: Vec<i32>,
    pub attacking_phase1_districts: Vec<i32>,
    pub attacking_phase1_minutes: i32,
    pub attacking_phase2_districts: Vec<i32>,
    pub attacking_phase2_minutes: i32,
    pub attacking_qualifier_slots: i32,
    pub defending_qualifier_slots: i32,
    pub qualified_team_count: i32,
    pub attacking_qualifier_start: Option<DateTime<Utc>>,
    pub attacking_qualifier_end: Option<DateTime<Utc>>,
    pub defending_qualifier_start: Option<DateTime<Utc>>,
    pub defending_qualifier_end: Option<DateTime<Utc>>,

    pub min_team_members: Option<i32>,
    pub max_team_members: Option<i32>,

    pub bans_enabled: bool,
    pub bans_per_team: i32,
    pub ban_window_hours: i32,
    pub no_consecutive_same_ban: bool,
    pub no_ban_stages: Vec<String>,

    pub rw_start_weekday: i32,
    pub rw_start_utc_hour: i32,
    pub rw_start_utc_minute: i32,
    pub rw_duration_hours: i32,
    pub normal_base_deadline_hours: i32,
    pub weekend_base_deadline_hours: i32,
    pub base_reminder_hours_before_normal: i32,
    pub base_reminder_hours_before_rw: i32,
    pub pre_match_dispatch_minutes: i32,
    pub screenshot_delivery_target: String,
    pub first_attacker_rule: String,

    pub peak_hits: i32,
    pub default_district_hits: i32,
    pub max_hits_per_player: Option<i32>,
    pub peak_last_hit_exempt: bool,
    pub mandatory_district_order: Vec<i32>,
    pub default_district_order: Vec<i32>,
    pub fc_prep_minutes: i32,
    pub next_hit_prep_minutes: i32,
    pub prep_penalty_thousandths: i32,
    pub disconnect_penalty_thousandths: i32,
    pub disconnect_star_cap: i32,
    pub disconnect_min_troop_space: i32,
    pub disconnect_min_spell_space: i32,

    pub blind_bans: bool,
    pub auto_prep_timers: bool,
    pub allow_base_reuse: bool,
    pub archive_category_id: Option<i64>,
    pub optimal_window_start_hour: i32,
    pub optimal_window_end_hour: i32,
    pub qualifier_base_notes_phase1: Option<String>,
    pub qualifier_base_notes_phase2: Option<String>,
    pub custom_district_hits: sqlx::types::Json<serde_json::Value>,
}

impl TournamentSettings {
    /// Expected number of hits for a district in this tournament (supports per-district custom overrides).
    pub fn expected_hits_for_district(&self, district: i32) -> i32 {
        if let Some(obj) = self.custom_district_hits.0.as_object()
            && let Some(v) = obj.get(&district.to_string()).and_then(|x| x.as_i64())
            && v >= 1
        {
            return v as i32;
        }
        if district == 0 {
            self.peak_hits.max(1)
        } else {
            self.default_district_hits.max(1)
        }
    }

    /// Whether the given match stage forbids bans.
    pub fn stage_forbids_bans(&self, stage: &str) -> bool {
        self.no_ban_stages
            .iter()
            .any(|s| s.eq_ignore_ascii_case(stage))
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct Team {
    pub id: i32,
    pub name: String,
    pub tournament_id: i32,
    pub is_approved: bool,
    pub approval_status: String,
    pub logo_url: Option<String>,
    pub channel_id: Option<i64>,
    pub role_id: Option<i64>,
    pub clan_tag: Option<String>,
    pub submitted_by: Option<i64>,
    pub approved_by: Option<i64>,
    pub approved_at: Option<DateTime<Utc>>,
    pub qualifier_seed: Option<i32>,
    pub qualified_via: Option<String>,
    pub disregarded_qualifier_track: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct TeamMember {
    pub id: i32,
    pub team_id: i32,
    pub user_id: i64,
    pub role: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct MatchRow {
    pub id: i32,
    pub tournament_id: i32,
    pub team1_id: i32,
    pub team2_id: i32,
    pub team1_name: String,
    pub team2_name: String,
    pub status: String,
    pub stage: String,
    pub bracket_slot: Option<String>,
    pub bans_allowed: bool,
    pub ban_deadline: Option<DateTime<Utc>>,
    pub ban_reminder_sent: bool,
    pub ban_locked_at: Option<DateTime<Utc>>,
    pub match_channel_id: Option<i64>,
    pub embed_message_id: Option<i64>,
    pub scheduled_time: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub scoreboard_message_id: Option<i64>,
    pub scoreboard_channel_id: Option<i64>,
    pub team1_bases_completed_at: Option<DateTime<Utc>>,
    pub team2_bases_completed_at: Option<DateTime<Utc>>,
    pub first_attacker_team_id: Option<i32>,
    pub base_reminder_sent: bool,
    pub bases_dispatched_at: Option<DateTime<Utc>>,
    pub winner_team_id: Option<i32>,
    pub team1_next_district: Option<i32>,
    pub team2_next_district: Option<i32>,
    pub custom_district_order: Option<Vec<i32>>,
    pub missed_dispatch_notified: bool,
    pub next_bracket_created: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct MatchBan {
    pub id: i32,
    pub match_id: i32,
    pub team_id: i32,
    pub tournament_id: i32,
    pub banned_district: Option<i32>,
    pub submitted_by: i64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct MatchPenalty {
    pub id: i32,
    pub match_id: i32,
    pub team_id: i32,
    pub tournament_id: i32,
    pub district: Option<i32>,
    pub player_id: Option<i64>,
    pub reason: String,
    pub penalty_thousandths: i32,
    pub notes: Option<String>,
    pub reported_by: Option<i64>,
    pub issued_by: i64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AttackRow {
    pub id: i32,
    pub match_id: i32,
    pub team_id: i32,
    pub district: i32,
    pub attack_num: i32,
    pub attacker_id: i64,
    pub stars_before: i32,
    pub percent_before: i32,
    pub stars_after: i32,
    pub percent_after: i32,
    pub counts_toward_limit: bool,
    pub is_disconnect_retry: bool,
    pub is_voided: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct DistrictScoreRow {
    pub id: i32,
    pub match_id: i32,
    pub team_id: i32,
    pub district: i32,
    pub current_stars: i32,
    pub current_percent: i32,
    pub attack1_done: bool,
    pub attack2_done: bool,
    pub hits_done: i32,
    pub is_completed: bool,
    pub disconnect_capped: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct BaseRow {
    pub id: i32,
    pub team_id: i32,
    pub match_id: i32,
    pub district: i32,
    pub link: String,
    pub screenshot_url: String,
    pub submitted_by: i64,
    pub submitted_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct QualifierScoreRow {
    pub id: i32,
    pub team_id: i32,
    pub tournament_id: i32,
    pub qualifier_type: String,
    pub district: i32,
    pub stars: i32,
    pub percent: i32,
    pub submitted_by: Option<i64>,
    pub submitted_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct QualifierSessionRow {
    pub id: i32,
    pub tournament_id: i32,
    pub team_id: i32,
    pub qualifier_type: String,
    pub scheduled_time: Option<DateTime<Utc>>,
    pub clan_tag: Option<String>,
    pub clan_name: Option<String>,
    pub status: String,
    pub phase1_started_at: Option<DateTime<Utc>>,
    pub phase2_started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub channel_id: Option<i64>,
    pub message_id: Option<i64>,
    pub admin_id: Option<i64>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct MatchTimerRow {
    pub id: i32,
    pub tournament_id: i32,
    pub match_id: Option<i32>,
    pub qualifier_session_id: Option<i32>,
    pub timer_kind: String,
    pub channel_id: i64,
    pub message_id: Option<i64>,
    pub ping_target: Option<String>,
    pub duration_seconds: i32,
    pub started_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub warn_5m_sent: bool,
    pub warn_1m_sent: bool,
    pub completed: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct PlayerTimezoneRow {
    pub user_id: i64,
    pub timezone_offset_minutes: i32,
    pub timezone_display: String,
    pub iana_tz: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct TeamBaseVaultRow {
    pub id: i32,
    pub team_id: i32,
    pub tournament_id: i32,
    pub district: i32,
    pub label: String,
    pub link: String,
    pub screenshot_url: String,
    pub last_used_match_id: Option<i32>,
    pub created_by: i64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct MatchProposalRow {
    pub id: i32,
    pub match_id: i32,
    pub tournament_id: i32,
    pub proposed_by_team_id: i32,
    pub proposed_by_user_id: i64,
    pub proposed_time: DateTime<Utc>,
    pub opponent_accepted_by: Option<i64>,
    pub opponent_accepted_at: Option<DateTime<Utc>>,
    pub status: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct MatchReportRow {
    pub id: i32,
    pub match_id: i32,
    pub tournament_id: i32,
    pub reported_team_id: i32,
    pub reporting_team_id: i32,
    pub reporter_id: i64,
    pub category: String,
    pub district: Option<i32>,
    pub details: Option<String>,
    pub status: String,
    pub resolved_by: Option<i64>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}
