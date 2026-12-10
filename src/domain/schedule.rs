use std::str::FromStr;
use std::sync::OnceLock;

use chrono::{
    DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Offset,
    TimeZone, Utc, Weekday,
};
use chrono_tz::Tz;
use regex::Regex;

use crate::db::models::TournamentSettings;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTimezone {
    pub offset_minutes: i32,
    pub display: String,
    pub iana_tz: Option<String>,
}

const COMMON_TZ_ALIASES: &[(&str, &str)] = &[
    ("IST", "Asia/Kolkata"),
    ("EST", "America/New_York"),
    ("EDT", "America/New_York"),
    ("ET", "America/New_York"),
    ("CST", "America/Chicago"),
    ("CDT", "America/Chicago"),
    ("CT", "America/Chicago"),
    ("MST", "America/Denver"),
    ("MDT", "America/Denver"),
    ("MT", "America/Denver"),
    ("PST", "America/Los_Angeles"),
    ("PDT", "America/Los_Angeles"),
    ("PT", "America/Los_Angeles"),
    ("GMT", "Europe/London"),
    ("BST", "Europe/London"),
    ("UK", "Europe/London"),
    ("CET", "Europe/Berlin"),
    ("CEST", "Europe/Berlin"),
    ("EET", "Europe/Athens"),
    ("EEST", "Europe/Athens"),
    ("MSK", "Europe/Moscow"),
    ("GST", "Asia/Dubai"),
    ("PKT", "Asia/Karachi"),
    ("BDT", "Asia/Dhaka"),
    ("WIB", "Asia/Jakarta"),
    ("SGT", "Asia/Singapore"),
    ("HKT", "Asia/Hong_Kong"),
    ("JST", "Asia/Tokyo"),
    ("KST", "Asia/Seoul"),
    ("AEST", "Australia/Sydney"),
    ("AEDT", "Australia/Sydney"),
    ("ACST", "Australia/Adelaide"),
    ("AWST", "Australia/Perth"),
    ("NZST", "Pacific/Auckland"),
    ("NZDT", "Pacific/Auckland"),
    ("BRT", "America/Sao_Paulo"),
    ("ART", "America/Argentina/Buenos_Aires"),
];

pub fn format_offset_minutes(total_minutes: i32) -> String {
    if total_minutes == 0 {
        return "UTC".into();
    }
    let sign = if total_minutes >= 0 { '+' } else { '-' };
    let abs = total_minutes.abs();
    format!("{sign}{:02}:{:02}", abs / 60, abs % 60)
}

/// Resolve current UTC offset in minutes from an optional IANA zone + fallback offset.
pub fn resolve_offset_at(
    iana_tz: Option<&str>,
    fallback_offset_minutes: i32,
    at_utc: DateTime<Utc>,
) -> i32 {
    if let Some(name) = iana_tz
        && let Ok(tz) = Tz::from_str(name)
    {
        let local = at_utc.with_timezone(&tz);
        return local.offset().fix().local_minus_utc() / 60;
    }
    fallback_offset_minutes
}

/// Parse natural timezone inputs: IANA identifiers (`Asia/Kolkata`, `America/New_York`),
/// common abbreviations (`IST`, `EST`, `PST`, `CET`, `JST`, `AEST`), or `±HH:MM` offsets.
pub fn parse_timezone_input(raw: &str, now: DateTime<Utc>) -> Result<ParsedTimezone, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("Provide a timezone (e.g. `Asia/Kolkata`, `IST`, `EST`, or `+05:30`).".into());
    }

    if s.eq_ignore_ascii_case("UTC") || s == "0" || s == "+00:00" || s == "-00:00" {
        return Ok(ParsedTimezone {
            offset_minutes: 0,
            display: "UTC".into(),
            iana_tz: Some("UTC".into()),
        });
    }

    let upper = s.to_uppercase();
    for &(alias, iana) in COMMON_TZ_ALIASES {
        if upper == alias
            && let Ok(tz) = Tz::from_str(iana)
        {
            let mins = now.with_timezone(&tz).offset().fix().local_minus_utc() / 60;
            return Ok(ParsedTimezone {
                offset_minutes: mins,
                display: format!("{alias} ({iana}, {})", format_offset_minutes(mins)),
                iana_tz: Some(iana.into()),
            });
        }
    }

    // Try exact or case-insensitive IANA match
    if let Ok(tz) = Tz::from_str(s) {
        let mins = now.with_timezone(&tz).offset().fix().local_minus_utc() / 60;
        return Ok(ParsedTimezone {
            offset_minutes: mins,
            display: format!("{} ({})", tz.name(), format_offset_minutes(mins)),
            iana_tz: Some(tz.name().into()),
        });
    }
    let normalized = s.replace(' ', "_");
    for tz in chrono_tz::TZ_VARIANTS {
        if tz.name().eq_ignore_ascii_case(&normalized) {
            let mins = now.with_timezone(&tz).offset().fix().local_minus_utc() / 60;
            return Ok(ParsedTimezone {
                offset_minutes: mins,
                display: format!("{} ({})", tz.name(), format_offset_minutes(mins)),
                iana_tz: Some(tz.name().into()),
            });
        }
    }

    let (mins, disp) = parse_timezone_offset(s)?;
    Ok(ParsedTimezone {
        offset_minutes: mins,
        display: disp,
        iana_tz: None,
    })
}

/// Autocomplete timezone choices (aliases + common IANA zones).
pub fn autocomplete_timezones(query: &str) -> Vec<(String, String)> {
    let q = query.trim().to_lowercase();
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    if q.is_empty() || "utc".contains(&q) {
        out.push(("UTC (+00:00)".into(), "UTC".into()));
        seen.insert("UTC".to_string());
    }
    for &(alias, iana) in COMMON_TZ_ALIASES {
        let label = format!("{alias} — {iana}");
        if (q.is_empty() || label.to_lowercase().contains(&q)) && seen.insert(iana.to_string()) {
            out.push((label, iana.to_string()));
        }
    }
    for tz in chrono_tz::TZ_VARIANTS {
        if out.len() >= 25 {
            break;
        }
        let name = tz.name();
        if !q.is_empty() && name.to_lowercase().contains(&q) && seen.insert(name.to_string()) {
            out.push((name.to_string(), name.to_string()));
        }
    }
    out.truncate(25);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeadlineKind {
    RaidWeekend,
    Normal,
}

impl DeadlineKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::RaidWeekend => "Raid Weekend",
            Self::Normal => "Normal",
        }
    }
}

/// Convert `rw_start_weekday` (`0 = Mon .. 4 = Fri .. 6 = Sun`) into `chrono::Weekday`.
pub fn weekday_from_index(idx: i32) -> Weekday {
    match idx.rem_euclid(7) {
        0 => Weekday::Mon,
        1 => Weekday::Tue,
        2 => Weekday::Wed,
        3 => Weekday::Thu,
        4 => Weekday::Fri,
        5 => Weekday::Sat,
        _ => Weekday::Sun,
    }
}

/// Check if `scheduled_utc` falls inside the configured Raid Weekend window.
/// Default Clash of Clans Raid Weekend: Friday 07:00 UTC (12:30 IST) for 72 hours (to Monday 07:00 UTC).
/// Returns `Some((rw_start_utc, rw_end_utc))` if inside RW, otherwise `None`.
pub fn raid_weekend_window_for(
    scheduled_utc: DateTime<Utc>,
    rw_start_weekday: i32,
    rw_start_hour: i32,
    rw_start_minute: i32,
    rw_duration_hours: i32,
) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let target_wd = weekday_from_index(rw_start_weekday);
    let current_wd = scheduled_utc.weekday();

    let days_since = (current_wd.num_days_from_monday() as i64
        - target_wd.num_days_from_monday() as i64)
        .rem_euclid(7);

    let start_time = NaiveTime::from_hms_opt(
        rw_start_hour.clamp(0, 23) as u32,
        rw_start_minute.clamp(0, 59) as u32,
        0,
    )?;

    let mut candidate_date = scheduled_utc.date_naive() - Duration::days(days_since);
    if days_since == 0 && scheduled_utc.time() < start_time {
        candidate_date -= Duration::days(7);
    }

    let rw_start = candidate_date.and_time(start_time).and_utc();
    let rw_end = rw_start + Duration::hours(rw_duration_hours.max(1) as i64);

    if scheduled_utc >= rw_start && scheduled_utc <= rw_end {
        Some((rw_start, rw_end))
    } else {
        None
    }
}

/// Compute base submission deadline for a match using the tournament's configured rules.
///
/// - If `scheduled_time` is during Raid Weekend: `rw_start - weekend_base_deadline_hours` (5h defensive, 12h offensive).
/// - Otherwise: `scheduled_time - normal_base_deadline_hours` (2h).
pub fn compute_base_deadline(
    scheduled_utc: DateTime<Utc>,
    settings: &TournamentSettings,
) -> (DateTime<Utc>, DeadlineKind) {
    if let Some((rw_start, _rw_end)) = raid_weekend_window_for(
        scheduled_utc,
        settings.rw_start_weekday,
        settings.rw_start_utc_hour,
        settings.rw_start_utc_minute,
        settings.rw_duration_hours,
    ) {
        let deadline = rw_start - Duration::hours(settings.weekend_base_deadline_hours as i64);
        (deadline, DeadlineKind::RaidWeekend)
    } else {
        let deadline = scheduled_utc - Duration::hours(settings.normal_base_deadline_hours as i64);
        (deadline, DeadlineKind::Normal)
    }
}

/// Compute when automatic missing-base reminders should be sent.
pub fn compute_base_reminder_time(
    scheduled_utc: DateTime<Utc>,
    settings: &TournamentSettings,
) -> (DateTime<Utc>, DeadlineKind) {
    if let Some((rw_start, _rw_end)) = raid_weekend_window_for(
        scheduled_utc,
        settings.rw_start_weekday,
        settings.rw_start_utc_hour,
        settings.rw_start_utc_minute,
        settings.rw_duration_hours,
    ) {
        let remind = rw_start - Duration::hours(settings.base_reminder_hours_before_rw as i64);
        (remind, DeadlineKind::RaidWeekend)
    } else {
        let remind =
            scheduled_utc - Duration::hours(settings.base_reminder_hours_before_normal as i64);
        (remind, DeadlineKind::Normal)
    }
}

/// Determine which team attacks first under the "team that submitted bases later attacks first" rule.
/// Returns `Some(team_id)` once determinable, or `None` if neither completed yet or timestamps are identical.
pub fn determine_first_attacker(
    team1_id: i32,
    t1_completed_at: Option<DateTime<Utc>>,
    team2_id: i32,
    t2_completed_at: Option<DateTime<Utc>>,
) -> Option<i32> {
    match (t1_completed_at, t2_completed_at) {
        (Some(a), Some(b)) => {
            if a > b {
                Some(team1_id)
            } else if b > a {
                Some(team2_id)
            } else {
                None
            }
        }
        // Only one team completed on time -> the incomplete team submitted later / missed
        (Some(_), None) => Some(team2_id),
        (None, Some(_)) => Some(team1_id),
        (None, None) => None,
    }
}

/// Parse Discord timestamp `<t:1733419800:f>` or raw Unix seconds `1733419800`.
pub fn parse_hammer_time(raw: &str) -> Result<DateTime<Utc>, String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"<t:(\d+)(?::[a-zA-Z])?>").expect("valid regex"));

    let epoch: i64 = if let Some(caps) = re.captures(raw) {
        caps[1]
            .parse()
            .map_err(|_| "Invalid timestamp integer inside Discord tag.".to_string())?
    } else {
        raw.trim().parse().map_err(|_| {
            "Invalid timestamp. Paste a Discord timestamp like `<t:1733419800:f>` or raw Unix seconds.".to_string()
        })?
    };

    DateTime::from_timestamp(epoch, 0)
        .ok_or_else(|| "Timestamp is out of valid UTC date range.".to_string())
}

/// Human-friendly timestamp parser (Item #8).
/// Accepts:
/// 1. `<t:EPOCH:X>` or Unix epoch seconds
/// 2. RFC3339 / ISO (`2027-01-02T14:30Z`, `2027-01-02 14:30+05:30`)
/// 3. `YYYY-MM-DD HH:MM` (interpreted in caller's timezone)
/// 4. Weekday/day + time (`Sat 19:30`, `Saturday 7:30pm`, `tomorrow 20:00`, `today 18:00`)
/// 5. Time only (`19:30`, `7:30pm`, interpreted today or next occurrence in caller's TZ)
pub fn parse_flexible_time(
    raw: &str,
    caller_offset_minutes: i32,
    caller_iana_tz: Option<&str>,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(
            "Please provide a match time (e.g. `Sat 19:30`, `2027-01-02 19:30`, or `<t:...:F>`)."
                .into(),
        );
    }

    if let Ok(dt) = parse_hammer_time(s) {
        return Ok(dt);
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Utc));
    }

    // Try explicit YYYY-MM-DD HH:MM / YYYY-MM-DDTHH:MM
    for fmt in [
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %I:%M%P",
        "%Y-%m-%d %I%P",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
            return local_naive_to_utc(naive, caller_offset_minutes, caller_iana_tz);
        }
    }

    let eff_off = resolve_offset_at(caller_iana_tz, caller_offset_minutes, now);
    let fixed =
        FixedOffset::east_opt(eff_off * 60).unwrap_or_else(|| FixedOffset::east_opt(0).unwrap());
    let local_now = now.with_timezone(&fixed);

    let lower = s.to_lowercase();
    let tokens: Vec<&str> = lower.split_whitespace().collect();

    if tokens.len() >= 2 {
        let day_tok = tokens[0];
        let time_str = tokens[1..].join(" ");
        if let Some(time) = parse_flexible_time_of_day(&time_str) {
            if matches!(day_tok, "today" | "tdy") {
                let naive = local_now.date_naive().and_time(time);
                return local_naive_to_utc(naive, caller_offset_minutes, caller_iana_tz);
            }
            if matches!(day_tok, "tomorrow" | "tmr" | "tom") {
                let naive = (local_now.date_naive() + Duration::days(1)).and_time(time);
                return local_naive_to_utc(naive, caller_offset_minutes, caller_iana_tz);
            }
            if let Some(wd) = parse_weekday_token(day_tok) {
                let today_wd = local_now.weekday();
                let mut diff = (wd.num_days_from_monday() as i64
                    - today_wd.num_days_from_monday() as i64)
                    .rem_euclid(7);
                if diff == 0 && time <= local_now.time() {
                    diff = 7;
                }
                let date = local_now.date_naive() + Duration::days(diff);
                return local_naive_to_utc(
                    date.and_time(time),
                    caller_offset_minutes,
                    caller_iana_tz,
                );
            }
        }
    } else if tokens.len() == 1
        && let Some(time) = parse_flexible_time_of_day(tokens[0])
    {
        let mut date: NaiveDate = local_now.date_naive();
        if time <= local_now.time() {
            date += Duration::days(1);
        }
        return local_naive_to_utc(date.and_time(time), caller_offset_minutes, caller_iana_tz);
    }

    Err(format!(
        "Could not parse `{s}`. Supported formats:\n\
         • `<t:1798786800:f>` or Unix seconds\n\
         • `YYYY-MM-DD HH:MM` (e.g. `2027-01-02 19:30`)\n\
         • Weekday + time in your saved TZ (e.g. `Sat 19:30`, `Saturday 7:30pm`, `tomorrow 20:00`)"
    ))
}

fn local_naive_to_utc(
    naive: NaiveDateTime,
    fallback_offset_minutes: i32,
    iana_tz: Option<&str>,
) -> Result<DateTime<Utc>, String> {
    if let Some(name) = iana_tz
        && let Ok(tz) = Tz::from_str(name)
        && let Some(dt) = tz.from_local_datetime(&naive).earliest()
    {
        return Ok(dt.with_timezone(&Utc));
    }
    let fixed = FixedOffset::east_opt(fallback_offset_minutes * 60)
        .ok_or_else(|| "Invalid saved timezone offset.".to_string())?;
    fixed
        .from_local_datetime(&naive)
        .single()
        .map(|dt| dt.with_timezone(&Utc))
        .ok_or_else(|| "Ambiguous local time.".to_string())
}

fn parse_weekday_token(tok: &str) -> Option<Weekday> {
    match tok.trim_end_matches(',') {
        "mon" | "monday" => Some(Weekday::Mon),
        "tue" | "tues" | "tuesday" => Some(Weekday::Tue),
        "wed" | "wednesday" => Some(Weekday::Wed),
        "thu" | "thur" | "thurs" | "thursday" => Some(Weekday::Thu),
        "fri" | "friday" => Some(Weekday::Fri),
        "sat" | "saturday" => Some(Weekday::Sat),
        "sun" | "sunday" => Some(Weekday::Sun),
        _ => None,
    }
}

fn parse_flexible_time_of_day(s: &str) -> Option<NaiveTime> {
    let clean = s.trim().to_lowercase().replace(' ', "");
    for fmt in ["%H:%M", "%I:%M%P", "%I%P"] {
        if let Ok(t) = NaiveTime::parse_from_str(&clean, fmt) {
            return Some(t);
        }
    }
    None
}

/// Parse a timezone offset string (`+05:30`, `-08:00`, `UTC`, `0`, `+00:00`) into `(offset_minutes, display)`.
pub fn parse_timezone_offset(raw: &str) -> Result<(i32, String), String> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("UTC") || s == "0" || s == "+00:00" || s == "-00:00" {
        return Ok((0, "UTC".into()));
    }

    let (sign, rest) = if let Some(r) = s.strip_prefix('+') {
        (1, r)
    } else if let Some(r) = s.strip_prefix('-') {
        (-1, r)
    } else {
        return Err(
            "Offset must start with `+` or `-` (e.g. `+05:30`, `-08:00`, or `UTC`).".into(),
        );
    };

    let (h_str, m_str) = rest
        .split_once(':')
        .ok_or_else(|| "Format must be `±HH:MM` (e.g. `+05:30`).".to_string())?;

    let hours: i32 = h_str
        .parse()
        .map_err(|_| "Hours must be numeric (e.g. `+05:30`).".to_string())?;
    let minutes: i32 = m_str
        .parse()
        .map_err(|_| "Minutes must be numeric (e.g. `+05:30`).".to_string())?;

    if !(0..=14).contains(&hours) || !(0..=59).contains(&minutes) {
        return Err("Invalid offset: hours must be 0-14 and minutes 0-59.".into());
    }

    let total = sign * (hours * 60 + minutes);
    if total == 0 {
        return Ok((0, "UTC".into()));
    }
    let prefix = if sign > 0 { '+' } else { '-' };
    Ok((total, format!("{prefix}{hours:02}:{minutes:02}")))
}

/// Convert a GMT hour (0..23) + offset in minutes into `HH:MM` local time.
pub fn offset_to_local_time(gmt_hour: i32, offset_minutes: i32) -> String {
    let total = (gmt_hour * 60 + offset_minutes).rem_euclid(24 * 60);
    format!("{:02}:{:02}", total / 60, total % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn sample_settings(defensive: bool) -> TournamentSettings {
        TournamentSettings {
            id: 1,
            tournament_id: 1,
            admin_category_id: None,
            matches_category_id: None,
            teams_category_id: None,
            updates_category_id: None,
            admin_log_channel_id: None,
            admin_image_channel_id: None,
            admin_chat_channel_id: None,
            announcements_channel_id: None,
            results_channel_id: None,
            teams_channel_id: None,
            admin_role_id: None,
            participant_role_id: None,
            enabled_districts: (0..9).collect(),
            qualifier_districts: vec![0, 1, 2, 3, 4, 5],
            has_qualifiers: true,
            attacking_qualifier_districts: vec![0, 2, 3, 6, 7, 8],
            defending_qualifier_districts: vec![1, 4, 5],
            attacking_phase1_districts: vec![0, 2],
            attacking_phase1_minutes: 15,
            attacking_phase2_districts: vec![3, 6, 7, 8],
            attacking_phase2_minutes: 25,
            attacking_qualifier_slots: 5,
            defending_qualifier_slots: 3,
            qualified_team_count: 8,
            attacking_qualifier_start: None,
            attacking_qualifier_end: None,
            defending_qualifier_start: None,
            defending_qualifier_end: None,
            min_team_members: None,
            max_team_members: None,
            bans_enabled: defensive,
            bans_per_team: 1,
            ban_window_hours: 24,
            no_consecutive_same_ban: true,
            no_ban_stages: vec![
                "winners_finals".into(),
                "losers_finals".into(),
                "grand_finals".into(),
            ],
            rw_start_weekday: 4, // Friday
            rw_start_utc_hour: 7,
            rw_start_utc_minute: 0,
            rw_duration_hours: 72,
            normal_base_deadline_hours: 2,
            weekend_base_deadline_hours: if defensive { 5 } else { 12 },
            base_reminder_hours_before_normal: 12,
            base_reminder_hours_before_rw: 24,
            pre_match_dispatch_minutes: 10,
            screenshot_delivery_target: "team_channel".into(),
            first_attacker_rule: "late_base_submitter".into(),
            peak_hits: if defensive { 3 } else { 2 },
            default_district_hits: 2,
            max_hits_per_player: defensive.then_some(6),
            peak_last_hit_exempt: defensive,
            mandatory_district_order: if defensive { vec![0, 2] } else { vec![] },
            default_district_order: (0..9).collect(),
            fc_prep_minutes: 2,
            next_hit_prep_minutes: 3,
            prep_penalty_thousandths: 25,
            disconnect_penalty_thousandths: 25,
            disconnect_star_cap: 2,
            disconnect_min_troop_space: 50,
            disconnect_min_spell_space: 2,
            blind_bans: false,
            auto_prep_timers: false,
            allow_base_reuse: true,
            archive_category_id: None,
            optimal_window_start_hour: 16,
            optimal_window_end_hour: 23,
            qualifier_base_notes_phase1: None,
            qualifier_base_notes_phase2: None,
            custom_district_hits: sqlx::types::Json(serde_json::json!({})),
        }
    }

    #[test]
    fn computes_rw_and_normal_deadlines_for_defensive_mode() {
        let settings = sample_settings(true);
        // Saturday Jan 2, 2027 14:00 UTC -> inside RW (Fri Jan 1 07:00 UTC -> Mon Jan 4 07:00 UTC)
        let rw_match = Utc.with_ymd_and_hms(2027, 1, 2, 14, 0, 0).unwrap();
        let (deadline, kind) = compute_base_deadline(rw_match, &settings);
        assert_eq!(kind, DeadlineKind::RaidWeekend);
        // 5 hours before Friday Jan 1 07:00 UTC = Friday Jan 1 02:00 UTC
        assert_eq!(deadline, Utc.with_ymd_and_hms(2027, 1, 1, 2, 0, 0).unwrap());

        // Wednesday Jan 6, 2027 18:00 UTC -> Normal match (2h before)
        let normal_match = Utc.with_ymd_and_hms(2027, 1, 6, 18, 0, 0).unwrap();
        let (deadline2, kind2) = compute_base_deadline(normal_match, &settings);
        assert_eq!(kind2, DeadlineKind::Normal);
        assert_eq!(
            deadline2,
            Utc.with_ymd_and_hms(2027, 1, 6, 16, 0, 0).unwrap()
        );
    }

    #[test]
    fn later_base_submitter_attacks_first() {
        let t1 = Utc.with_ymd_and_hms(2027, 1, 1, 1, 0, 0).unwrap();
        let t2 = Utc.with_ymd_and_hms(2027, 1, 1, 1, 30, 0).unwrap();
        assert_eq!(
            determine_first_attacker(10, Some(t1), 20, Some(t2)),
            Some(20)
        );
        assert_eq!(
            determine_first_attacker(10, Some(t2), 20, Some(t1)),
            Some(10)
        );
    }

    #[test]
    fn parses_timezones_and_hammer_times() {
        assert_eq!(
            parse_timezone_offset("+05:30").unwrap(),
            (330, "+05:30".into())
        );
        assert_eq!(parse_timezone_offset("UTC").unwrap(), (0, "UTC".into()));
        assert_eq!(offset_to_local_time(12, 330), "17:30");
        assert!(parse_hammer_time("<t:1798786800:F>").is_ok());

        let now = Utc.with_ymd_and_hms(2027, 7, 1, 10, 0, 0).unwrap();
        let ist = parse_timezone_input("IST", now).unwrap();
        assert_eq!(ist.offset_minutes, 330);
        assert_eq!(ist.iana_tz.as_deref(), Some("Asia/Kolkata"));
        // Summer EDT = -240
        let edt = parse_timezone_input("America/New_York", now).unwrap();
        assert_eq!(edt.offset_minutes, -240);

        let dt = parse_flexible_time("2027-01-02 19:30", 330, Some("Asia/Kolkata"), now).unwrap();
        assert_eq!(dt, Utc.with_ymd_and_hms(2027, 1, 2, 14, 0, 0).unwrap());

        // Thursday Jul 1 -> Sat 19:30 IST = Jul 3 14:00 UTC
        let sat = parse_flexible_time("Sat 7:30pm", 330, Some("Asia/Kolkata"), now).unwrap();
        assert_eq!(sat, Utc.with_ymd_and_hms(2027, 7, 3, 14, 0, 0).unwrap());
    }
}
