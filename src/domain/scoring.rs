use std::collections::HashMap;

/// Convert `(stars, percent)` to exact integer thousandths (`3⭐ 100%` -> `3100`, `2⭐ 100%` -> `2100`).
pub fn to_thousandths(stars: i32, percent: i32) -> i32 {
    stars * 1000 + percent
}

/// Format integer thousandths to 3-decimal CoC Capital notation (`2075` -> `"2.075"`, `-25` -> `"-0.025"`).
pub fn format_thousandths(thousandths: i32) -> String {
    if thousandths < 0 {
        let abs = thousandths.abs();
        format!("-{}.{:03}", abs / 1000, abs % 1000)
    } else {
        format!("{}.{:03}", thousandths / 1000, thousandths % 1000)
    }
}

/// Validate a single attack's progression against the prior hit on the same district.
pub fn validate_attack_values(
    stars_before: i32,
    percent_before: i32,
    stars_after: i32,
    percent_after: i32,
) -> Result<(), String> {
    if !(0..=3).contains(&stars_after) {
        return Err("Stars must be between 0 and 3.".into());
    }
    if !(0..=100).contains(&percent_after) {
        return Err("Percent must be between 0 and 100.".into());
    }
    if stars_after < stars_before {
        return Err(format!(
            "Stars after attack ({stars_after}⭐) cannot be lower than stars before ({stars_before}⭐)."
        ));
    }
    if stars_after == stars_before && percent_after < percent_before {
        return Err(format!(
            "Percent after attack ({percent_after}%) cannot be lower than percent before ({percent_before}%) at {stars_after}⭐."
        ));
    }
    Ok(())
}

/// Apply the defensive-mode disconnect star cap (`2.100` max before `-0.025` penalty -> `2.075` max).
/// Returns `(capped_stars, capped_percent, was_capped)`.
pub fn apply_disconnect_cap(stars: i32, percent: i32, star_cap: i32) -> (i32, i32, bool) {
    if stars > star_cap {
        (star_cap, 100, true)
    } else {
        (stars, percent, false)
    }
}

/// Determine whether a hit counts toward a player's per-match hit cap (e.g. 6 hits/player).
///
/// In defensive mode, the 3rd hit on Capital Peak (district `0`, `attack_num == peak_hits`)
/// is exempt so a 3-player roster (3 * 6 = 18 counted + 1 exempt Peak hit = 19 hits) can finish all 9 districts.
pub fn counts_toward_hit_limit(
    district: i32,
    attack_num: i32,
    peak_hits: i32,
    peak_last_hit_exempt: bool,
) -> bool {
    !(peak_last_hit_exempt && district == 0 && attack_num == peak_hits && peak_hits >= 3)
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct TeamMatchScore {
    pub raw_stars: i32,
    pub raw_percent: i32,
    pub raw_thousandths: i32,
    pub penalty_thousandths: i32,
    pub net_thousandths: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchOutcome {
    Team1,
    Team2,
    Tie,
}

/// Compute net match score for a team across active (non-banned) districts minus any match penalties.
pub fn compute_team_match_score(
    active_districts: &[i32],
    district_scores: &HashMap<i32, (i32, i32)>,
    total_penalty_thousandths: i32,
) -> TeamMatchScore {
    let mut raw_stars = 0;
    let mut raw_percent = 0;
    for d in active_districts {
        if let Some(&(stars, percent)) = district_scores.get(d) {
            raw_stars += stars;
            raw_percent += percent;
        }
    }
    let raw_thousandths = to_thousandths(raw_stars, raw_percent);
    let net_thousandths = raw_thousandths - total_penalty_thousandths;
    TeamMatchScore {
        raw_stars,
        raw_percent,
        raw_thousandths,
        penalty_thousandths: total_penalty_thousandths,
        net_thousandths,
    }
}

pub fn decide_match_winner(t1: &TeamMatchScore, t2: &TeamMatchScore) -> MatchOutcome {
    match t1.net_thousandths.cmp(&t2.net_thousandths) {
        std::cmp::Ordering::Greater => MatchOutcome::Team1,
        std::cmp::Ordering::Less => MatchOutcome::Team2,
        std::cmp::Ordering::Equal => MatchOutcome::Tie,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnect_cap_matches_rulebook_example() {
        // Player disconnects and 3-stars on retry: capped at 2⭐ 100% (2.100) minus 0.025 = 2.075 max.
        let (stars, pct, capped) = apply_disconnect_cap(3, 100, 2);
        assert!(capped);
        assert_eq!((stars, pct), (2, 100));
        let net = to_thousandths(stars, pct) - 25;
        assert_eq!(net, 2075);
        assert_eq!(format_thousandths(net), "2.075");
    }

    #[test]
    fn peak_third_hit_exempt_for_3_player_rosters() {
        assert!(counts_toward_hit_limit(0, 1, 3, true));
        assert!(counts_toward_hit_limit(0, 2, 3, true));
        assert!(!counts_toward_hit_limit(0, 3, 3, true));
        assert!(counts_toward_hit_limit(2, 2, 3, true));
        // Offensive mode (2 hits on Peak): no exemption
        assert!(counts_toward_hit_limit(0, 2, 2, true));
    }

    #[test]
    fn penalty_can_flip_match_winner() {
        let active = vec![0, 1, 2];
        let mut t1_scores = HashMap::new();
        t1_scores.insert(0, (3, 100));
        t1_scores.insert(1, (3, 100));
        t1_scores.insert(2, (3, 100)); // 9.300 raw

        let mut t2_scores = HashMap::new();
        t2_scores.insert(0, (3, 100));
        t2_scores.insert(1, (3, 100));
        t2_scores.insert(2, (3, 90)); // 9.290 raw

        // Team 1 has 0.025 prep penalty -> 9.275 net < 9.290
        let t1 = compute_team_match_score(&active, &t1_scores, 25);
        let t2 = compute_team_match_score(&active, &t2_scores, 0);
        assert_eq!(t1.net_thousandths, 9275);
        assert_eq!(t2.net_thousandths, 9290);
        assert_eq!(decide_match_winner(&t1, &t2), MatchOutcome::Team2);
    }
}
