use std::sync::OnceLock;

use regex::Regex;

/// Ordered Clash of Clans Clan Capital districts (0..=8), matching in-game top-to-bottom order.
pub const DISTRICT_COUNT: usize = 9;

pub const DISTRICT_NAMES: [&str; DISTRICT_COUNT] = [
    "Capital Peak",       // 0
    "Barbarian Camp",     // 1
    "Wizard Valley",      // 2
    "Balloon Lagoon",     // 3
    "Builder's Workshop", // 4
    "Dragon Cliffs",      // 5
    "Golem Quarry",       // 6
    "Skeleton Park",      // 7
    "Goblin Mines",       // 8
];

pub const DISTRICT_ABBRS: [&str; DISTRICT_COUNT] = [
    "Peak", // 0
    "BC",   // 1
    "WV",   // 2
    "BL",   // 3
    "BW",   // 4
    "DC",   // 5
    "GQ",   // 6
    "SP",   // 7
    "GM",   // 8
];

pub fn district_name(district: i32) -> &'static str {
    usize::try_from(district)
        .ok()
        .and_then(|i| DISTRICT_NAMES.get(i).copied())
        .unwrap_or("Unknown District")
}

pub fn district_abbr(district: i32) -> &'static str {
    usize::try_from(district)
        .ok()
        .and_then(|i| DISTRICT_ABBRS.get(i).copied())
        .unwrap_or("?")
}

/// Resolve a district from numeric ID, "District N", full name, or common CoC abbreviation (e.g. Peak, WV, BC, GM).
pub fn resolve_district(input: &str) -> Option<i32> {
    let s = input.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }

    if let Ok(n) = s.parse::<i32>() {
        return (0..DISTRICT_COUNT as i32).contains(&n).then_some(n);
    }

    if let Some(rest) = s.strip_prefix("district ")
        && let Ok(n) = rest.trim().parse::<i32>()
    {
        return (0..DISTRICT_COUNT as i32).contains(&n).then_some(n);
    }

    for (idx, name) in DISTRICT_NAMES.iter().enumerate() {
        if name.eq_ignore_ascii_case(&s) {
            return Some(idx as i32);
        }
    }

    // Match common shorthand & abbreviations
    match s.as_str() {
        "peak" | "cp" | "capital" => Some(0),
        "bc" | "barb" | "barbarian" => Some(1),
        "wv" | "wiz" | "wizard" => Some(2),
        "bl" | "ball" | "balloon" => Some(3),
        "bw" | "workshop" | "builders workshop" => Some(4),
        "dc" | "drag" | "dragon" => Some(5),
        "gq" | "golem" => Some(6),
        "sp" | "skel" | "skeleton" => Some(7),
        "gm" | "gob" | "goblin" => Some(8),
        _ => None,
    }
}

/// Extract district number (0..=8) from a Clash of Clans Capital base share link.
///
/// Base links contain `%3A` (URL-encoded `:`) or `:` separators, where the 3rd segment starts with the district digit.
pub fn get_district_from_link(link: &str) -> Option<i32> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)%3a").expect("valid regex"));
    let parts: Vec<&str> = re.split(link.trim()).collect();
    if parts.len() >= 3 {
        let seg = parts[2].trim();
        if let Some(first_ch) = seg.chars().next()
            && let Some(d) = first_ch.to_digit(10)
        {
            let d_i32 = d as i32;
            if (0..DISTRICT_COUNT as i32).contains(&d_i32) {
                return Some(d_i32);
            }
        }
    }
    None
}

/// Compute active districts for a match: `enabled_districts` minus `banned_districts`, deduplicated and ordered.
pub fn compute_active_districts(enabled: &[i32], banned: &[i32]) -> Vec<i32> {
    let mut out = Vec::with_capacity(enabled.len());
    for &d in enabled {
        if (0..DISTRICT_COUNT as i32).contains(&d) && !banned.contains(&d) && !out.contains(&d) {
            out.push(d);
        }
    }
    out.sort_unstable();
    out
}

/// Compute expected attack order for a match:
/// mandatory districts first (e.g., `[0, 2]` = Peak then WV in defensive mode),
/// followed by remaining active districts in `default_order` (top-to-bottom BC -> GM).
pub fn compute_match_district_order(
    active: &[i32],
    mandatory_order: &[i32],
    default_order: &[i32],
) -> Vec<i32> {
    let mut ordered = Vec::with_capacity(active.len());

    for &d in mandatory_order {
        if active.contains(&d) && !ordered.contains(&d) {
            ordered.push(d);
        }
    }
    for &d in default_order {
        if active.contains(&d) && !ordered.contains(&d) {
            ordered.push(d);
        }
    }
    for &d in active {
        if !ordered.contains(&d) {
            ordered.push(d);
        }
    }
    ordered
}

/// Validate whether a team can ban `candidate_district` in the current match.
pub fn validate_ban_request(
    enabled_districts: &[i32],
    bans_allowed: bool,
    no_consecutive_same_ban: bool,
    previous_banned_district: Option<i32>,
    candidate_district: Option<i32>,
) -> Result<(), String> {
    if !bans_allowed {
        return Err(
            "District bans are disabled for this match/stage (all districts must be played)."
                .into(),
        );
    }

    let Some(d) = candidate_district else {
        // Explicit "No Ban" is always allowed when bans are enabled.
        return Ok(());
    };

    if !(0..DISTRICT_COUNT as i32).contains(&d) || !enabled_districts.contains(&d) {
        return Err(format!(
            "{} is not an enabled district in this tournament.",
            district_name(d)
        ));
    }

    if no_consecutive_same_ban && previous_banned_district == Some(d) {
        return Err(format!(
            "Consecutive ban violation: your team banned **{}** in its previous match and cannot ban it twice in a row.",
            district_name(d)
        ));
    }

    Ok(())
}

/// Parse a comma-separated list of districts (numbers or names/abbreviations).
pub fn parse_district_list(raw: &str) -> Result<Vec<i32>, String> {
    let mut out = Vec::new();
    for token in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let d = resolve_district(token).ok_or_else(|| {
            format!("Unknown district `{token}`. Use 0-8 or district names/abbreviations.")
        })?;
        if !out.contains(&d) {
            out.push(d);
        }
    }
    if out.is_empty() {
        return Err("Provide at least one valid district (e.g. `0,1,2,3,4,5,6,7,8`).".into());
    }
    out.sort_unstable();
    Ok(out)
}

/// Parse an ordered comma-separated list of districts while preserving the exact specified sequence.
/// Useful for customizable per-tournament or per-match district attack orders!
pub fn parse_ordered_district_list(raw: &str) -> Result<Vec<i32>, String> {
    let mut out = Vec::new();
    for token in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let d = resolve_district(token).ok_or_else(|| {
            format!("Unknown district `{token}`. Use 0-8 or district names/abbreviations.")
        })?;
        if !out.contains(&d) {
            out.push(d);
        }
    }
    if out.is_empty() {
        return Err("Provide at least one valid district (e.g. `Peak, WV, BC, BW`).".into());
    }
    Ok(out)
}

/// Parse per-district custom hit counts (`Peak:3, WV:3, BC:1` or `0=3,2=2`) into a JSON object map.
pub fn parse_custom_district_hits(raw: &str) -> Result<serde_json::Value, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("clear")
        || trimmed == "{}"
    {
        return Ok(serde_json::json!({}));
    }
    let mut map = serde_json::Map::new();
    for item in trimmed.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (k, v) = item
            .split_once(':')
            .or_else(|| item.split_once('='))
            .ok_or_else(|| {
                format!("Expected `District:Hits` (e.g. `Peak:3, BC:2`), got `{item}`.")
            })?;
        let d = resolve_district(k.trim())
            .ok_or_else(|| format!("Unknown district `{}`.", k.trim()))?;
        let hits: i32 = v
            .trim()
            .parse()
            .map_err(|_| format!("Hit count must be an integer for `{}`.", k.trim()))?;
        if !(1..=10).contains(&hits) {
            return Err(format!(
                "Custom hits for {} must be 1..=10 (got {hits}).",
                district_name(d)
            ));
        }
        map.insert(d.to_string(), serde_json::json!(hits));
    }
    Ok(serde_json::Value::Object(map))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_names_numbers_and_abbrs() {
        assert_eq!(resolve_district("0"), Some(0));
        assert_eq!(resolve_district("Capital Peak"), Some(0));
        assert_eq!(resolve_district("Peak"), Some(0));
        assert_eq!(resolve_district("wv"), Some(2));
        assert_eq!(resolve_district("District 5"), Some(5));
        assert_eq!(resolve_district("gm"), Some(8));
        assert_eq!(resolve_district("9"), None);
    }

    #[test]
    fn extracts_district_from_coc_link() {
        let link = "https://link.clashofclans.com/en?action=OpenLayout&id=TH10%3ACC%3A5%3A12345";
        assert_eq!(get_district_from_link(link), Some(5));
        let peak = "https://link.clashofclans.com/en?action=OpenLayout&id=CC%3AHV%3a0%3A999";
        assert_eq!(get_district_from_link(peak), Some(0));
        assert_eq!(get_district_from_link("https://example.com/bad"), None);
    }

    #[test]
    fn computes_defensive_attack_order_with_bans() {
        let enabled = vec![0, 1, 2, 3, 4, 5, 6, 7, 8];
        let banned = vec![3, 6]; // BL and GQ banned
        let active = compute_active_districts(&enabled, &banned);
        assert_eq!(active, vec![0, 1, 2, 4, 5, 7, 8]);

        let order = compute_match_district_order(&active, &[0, 2], &enabled);
        // Peak (0) -> WV (2) -> BC (1) -> BW (4) -> DC (5) -> SP (7) -> GM (8)
        assert_eq!(order, vec![0, 2, 1, 4, 5, 7, 8]);
    }

    #[test]
    fn enforces_consecutive_ban_and_finals_rules() {
        let enabled = vec![0, 1, 2, 3, 4, 5, 6, 7, 8];
        assert!(validate_ban_request(&enabled, false, true, None, Some(1)).is_err());
        assert!(validate_ban_request(&enabled, true, true, Some(4), Some(4)).is_err());
        assert!(validate_ban_request(&enabled, true, true, Some(4), Some(5)).is_ok());
        assert!(validate_ban_request(&enabled, true, true, Some(4), None).is_ok());
    }

    #[test]
    fn preserves_custom_district_order_and_hits() {
        let ord = parse_ordered_district_list("WV, Peak, GM, BC").unwrap();
        assert_eq!(ord, vec![2, 0, 8, 1]);
        let hits = parse_custom_district_hits("Peak:3, BC=1").unwrap();
        assert_eq!(hits.get("0").and_then(|v| v.as_i64()), Some(3));
        assert_eq!(hits.get("1").and_then(|v| v.as_i64()), Some(1));
    }
}
