use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::domain::districts::{district_name, resolve_district};
use crate::domain::scoring::to_thousandths;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualifierTrack {
    Attacking,
    Defending,
}

impl QualifierTrack {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Attacking => "attacking",
            Self::Defending => "defending",
        }
    }

    pub fn parse(s: &str) -> Self {
        if s.eq_ignore_ascii_case("defending") {
            Self::Defending
        } else {
            Self::Attacking
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Attacking => "Attacking Qualifier",
            Self::Defending => "Defending Qualifier",
        }
    }
}

/// Parse multiline qualifier score input (`District: 3.95`, `District: 3 95`, `WV: 2 088`, etc.).
pub fn parse_qualifier_input(text: &str) -> (HashMap<i32, (i32, i32)>, Vec<String>) {
    let mut parsed = HashMap::new();
    let mut errors = Vec::new();

    for raw_line in text.trim().lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        let Some((name_part, score_part)) = line.split_once(':').or_else(|| line.split_once('：'))
        else {
            errors.push(format!("Missing colon separator: `{line}`"));
            continue;
        };

        let Some(district) = resolve_district(name_part) else {
            errors.push(format!("Unknown district: `{}`", name_part.trim()));
            continue;
        };

        let normalized = score_part.trim();
        let parts: Vec<&str> = if let Some((a, b)) = normalized.split_once('.') {
            vec![a.trim(), b.trim()]
        } else {
            normalized
                .split(|c: char| c.is_whitespace() || c == '-' || c == '/')
                .filter(|s| !s.is_empty())
                .collect()
        };

        if parts.len() < 2 {
            errors.push(format!(
                "Need stars and percent for `{}` (e.g. `3.95` or `3 95`)",
                district_name(district)
            ));
            continue;
        }

        let Ok(stars) = parts[0].parse::<i32>() else {
            errors.push(format!(
                "Invalid star number for `{}`: `{}`",
                district_name(district),
                parts[0]
            ));
            continue;
        };
        let Ok(percent) = parts[1].parse::<i32>() else {
            errors.push(format!(
                "Invalid percent number for `{}`: `{}`",
                district_name(district),
                parts[1]
            ));
            continue;
        };

        if !(0..=3).contains(&stars) {
            errors.push(format!(
                "Stars must be 0-3 for `{}`",
                district_name(district)
            ));
            continue;
        }
        if !(0..=100).contains(&percent) {
            errors.push(format!(
                "Percent must be 0-100 for `{}`",
                district_name(district)
            ));
            continue;
        }

        parsed.insert(district, (stars, percent));
    }

    (parsed, errors)
}

#[derive(Debug, Clone)]
pub struct TrackAggregate {
    pub team_id: i32,
    pub team_name: String,
    pub total_stars: i32,
    pub total_percent: i32,
    pub districts_submitted: i32,
    pub expected_districts: i32,
}

impl TrackAggregate {
    pub fn total_thousandths(&self) -> i32 {
        to_thousandths(self.total_stars, self.total_percent)
    }

    pub fn is_complete(&self) -> bool {
        self.districts_submitted >= self.expected_districts
    }
}

#[derive(Debug, Clone)]
pub struct RankedEntry {
    pub rank: usize,
    pub aggregate: TrackAggregate,
    pub disregarded: bool,
    pub qualified: bool,
    pub pending_tie_discretion: bool,
}

#[derive(Debug, Clone)]
pub struct TieDiscretionCase {
    pub team_id: i32,
    pub team_name: String,
    pub shared_rank: usize,
    pub atk_score_thousandths: i32,
    pub def_score_thousandths: i32,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct QualifiedTeam {
    pub team_id: i32,
    pub team_name: String,
    pub track: QualifierTrack,
    pub track_rank: usize,
    pub score_thousandths: i32,
    pub total_stars: i32,
    pub total_percent: i32,
    pub disregarded_track: Option<QualifierTrack>,
}

#[derive(Debug, Clone)]
pub struct QualificationResult {
    pub attacking_board: Vec<RankedEntry>,
    pub defending_board: Vec<RankedEntry>,
    pub pending_ties: Vec<TieDiscretionCase>,
    pub qualified: Vec<QualifiedTeam>,
    pub cutoff_tie_warnings: Vec<String>,
}

/// Compute dual-track qualification standings for Defensive Mode.
///
/// Rules implemented:
/// - Attacking Qualifier ranked highest score first (`DESC`). Top `atk_slots` (default 5) relevant teams qualify.
/// - Defending Qualifier ranked lowest score first (`ASC`), prioritizing complete submissions (`districts_submitted >= expected`). Top `def_slots` (default 3) relevant teams qualify.
/// - If a team places higher on Attacking than Defending (`rank_atk < rank_def`), its Defending score is disregarded (and vice versa).
/// - If a team places at the exact same rank (`rank_atk == rank_def`), admin discretion resolves it (`tie_resolutions`), otherwise flagged in `pending_ties`.
pub fn compute_dual_track_qualification(
    mut attacking: Vec<TrackAggregate>,
    mut defending: Vec<TrackAggregate>,
    tie_resolutions: &HashMap<i32, QualifierTrack>,
    atk_slots: usize,
    def_slots: usize,
) -> QualificationResult {
    // 1. Sort Attacking DESC (highest total score first)
    attacking.sort_by(|a, b| {
        b.total_thousandths()
            .cmp(&a.total_thousandths())
            .then_with(|| b.districts_submitted.cmp(&a.districts_submitted))
            .then_with(|| a.team_name.to_lowercase().cmp(&b.team_name.to_lowercase()))
    });

    // 2. Sort Defending ASC (lowest score conceded first, complete base sets ranked above incomplete ones)
    defending.sort_by(|a, b| {
        b.is_complete()
            .cmp(&a.is_complete())
            .then_with(|| a.total_thousandths().cmp(&b.total_thousandths()))
            .then_with(|| b.districts_submitted.cmp(&a.districts_submitted))
            .then_with(|| a.team_name.to_lowercase().cmp(&b.team_name.to_lowercase()))
    });

    let atk_ranks = assign_competition_ranks(&attacking, |a, b| {
        a.total_thousandths() == b.total_thousandths()
    });
    let def_ranks = assign_competition_ranks(&defending, |a, b| {
        a.is_complete() == b.is_complete() && a.total_thousandths() == b.total_thousandths()
    });

    let atk_rank_map: HashMap<i32, usize> = attacking
        .iter()
        .zip(atk_ranks.iter())
        .map(|(e, &r)| (e.team_id, r))
        .collect();
    let def_rank_map: HashMap<i32, usize> = defending
        .iter()
        .zip(def_ranks.iter())
        .map(|(e, &r)| (e.team_id, r))
        .collect();

    let mut atk_disregarded = HashSet::new();
    let mut def_disregarded = HashSet::new();
    let mut pending_tie_ids = HashSet::new();
    let mut pending_ties = Vec::new();

    for (entry, &atk_rank) in attacking.iter().zip(atk_ranks.iter()) {
        if let Some(&def_rank) = def_rank_map.get(&entry.team_id) {
            match atk_rank.cmp(&def_rank) {
                Ordering::Less => {
                    // Placed higher in attacking (smaller rank number) -> disregard defending
                    def_disregarded.insert(entry.team_id);
                }
                Ordering::Greater => {
                    // Placed higher in defending -> disregard attacking
                    atk_disregarded.insert(entry.team_id);
                }
                Ordering::Equal => {
                    // Exact same rank -> admin discretion
                    if let Some(&keep) = tie_resolutions.get(&entry.team_id) {
                        match keep {
                            QualifierTrack::Attacking => {
                                def_disregarded.insert(entry.team_id);
                            }
                            QualifierTrack::Defending => {
                                atk_disregarded.insert(entry.team_id);
                            }
                        }
                    } else {
                        pending_tie_ids.insert(entry.team_id);
                        let def_score = defending
                            .iter()
                            .find(|d| d.team_id == entry.team_id)
                            .map(TrackAggregate::total_thousandths)
                            .unwrap_or(0);
                        pending_ties.push(TieDiscretionCase {
                            team_id: entry.team_id,
                            team_name: entry.team_name.clone(),
                            shared_rank: atk_rank,
                            atk_score_thousandths: entry.total_thousandths(),
                            def_score_thousandths: def_score,
                        });
                    }
                }
            }
        }
    }

    // 3. Pick top `atk_slots` relevant from Attacking and top `def_slots` relevant from Defending
    let mut qualified_atk_ids = HashSet::new();
    let mut qualified_def_ids = HashSet::new();
    let mut qualified = Vec::new();
    let mut cutoff_tie_warnings = Vec::new();

    let relevant_atk: Vec<(usize, &TrackAggregate)> = attacking
        .iter()
        .zip(atk_ranks.iter())
        .filter(|(e, _)| {
            !atk_disregarded.contains(&e.team_id) && !pending_tie_ids.contains(&e.team_id)
        })
        .map(|(e, &r)| (r, e))
        .collect();

    if relevant_atk.len() > atk_slots
        && relevant_atk[atk_slots - 1].1.total_thousandths()
            == relevant_atk[atk_slots].1.total_thousandths()
    {
        cutoff_tie_warnings.push(format!(
            "Attacking cutoff tie at slot #{atk_slots} between `{}` and `{}`.",
            relevant_atk[atk_slots - 1].1.team_name,
            relevant_atk[atk_slots].1.team_name
        ));
    }

    for (rank, entry) in relevant_atk.into_iter().take(atk_slots) {
        qualified_atk_ids.insert(entry.team_id);
        qualified.push(QualifiedTeam {
            team_id: entry.team_id,
            team_name: entry.team_name.clone(),
            track: QualifierTrack::Attacking,
            track_rank: rank,
            score_thousandths: entry.total_thousandths(),
            total_stars: entry.total_stars,
            total_percent: entry.total_percent,
            disregarded_track: def_disregarded
                .contains(&entry.team_id)
                .then_some(QualifierTrack::Defending),
        });
    }

    let relevant_def: Vec<(usize, &TrackAggregate)> = defending
        .iter()
        .zip(def_ranks.iter())
        .filter(|(e, _)| {
            !def_disregarded.contains(&e.team_id)
                && !pending_tie_ids.contains(&e.team_id)
                && !qualified_atk_ids.contains(&e.team_id)
        })
        .map(|(e, &r)| (r, e))
        .collect();

    if relevant_def.len() > def_slots
        && relevant_def[def_slots - 1].1.total_thousandths()
            == relevant_def[def_slots].1.total_thousandths()
    {
        cutoff_tie_warnings.push(format!(
            "Defending cutoff tie at slot #{def_slots} between `{}` and `{}`.",
            relevant_def[def_slots - 1].1.team_name,
            relevant_def[def_slots].1.team_name
        ));
    }

    for (rank, entry) in relevant_def.into_iter().take(def_slots) {
        qualified_def_ids.insert(entry.team_id);
        qualified.push(QualifiedTeam {
            team_id: entry.team_id,
            team_name: entry.team_name.clone(),
            track: QualifierTrack::Defending,
            track_rank: rank,
            score_thousandths: entry.total_thousandths(),
            total_stars: entry.total_stars,
            total_percent: entry.total_percent,
            disregarded_track: atk_disregarded
                .contains(&entry.team_id)
                .then_some(QualifierTrack::Attacking),
        });
    }

    let attacking_board = attacking
        .into_iter()
        .zip(atk_ranks)
        .map(|(agg, rank)| {
            let tid = agg.team_id;
            let _ = atk_rank_map;
            RankedEntry {
                rank,
                aggregate: agg,
                disregarded: atk_disregarded.contains(&tid),
                qualified: qualified_atk_ids.contains(&tid),
                pending_tie_discretion: pending_tie_ids.contains(&tid),
            }
        })
        .collect();

    let defending_board = defending
        .into_iter()
        .zip(def_ranks)
        .map(|(agg, rank)| {
            let tid = agg.team_id;
            RankedEntry {
                rank,
                aggregate: agg,
                disregarded: def_disregarded.contains(&tid),
                qualified: qualified_def_ids.contains(&tid),
                pending_tie_discretion: pending_tie_ids.contains(&tid),
            }
        })
        .collect();

    QualificationResult {
        attacking_board,
        defending_board,
        pending_ties,
        qualified,
        cutoff_tie_warnings,
    }
}

fn assign_competition_ranks<T, F>(items: &[T], same_score: F) -> Vec<usize>
where
    F: Fn(&T, &T) -> bool,
{
    let mut ranks = Vec::with_capacity(items.len());
    for i in 0..items.len() {
        if i > 0 && same_score(&items[i - 1], &items[i]) {
            ranks.push(ranks[i - 1]);
        } else {
            ranks.push(i + 1);
        }
    }
    ranks
}

/// Standard 8-seed Quarterfinal matchups: `(team1_id, team2_id, bracket_slot)`.
pub fn generate_8_team_qf_pairings(
    seeded_team_ids: &[i32],
) -> Result<Vec<(i32, i32, &'static str)>, String> {
    if seeded_team_ids.len() != 8 {
        return Err(format!(
            "Exactly 8 seeded teams are required to generate an 8-team bracket (found {}).",
            seeded_team_ids.len()
        ));
    }
    Ok(vec![
        (seeded_team_ids[0], seeded_team_ids[7], "WQ1"), // 1 vs 8
        (seeded_team_ids[3], seeded_team_ids[4], "WQ2"), // 4 vs 5
        (seeded_team_ids[1], seeded_team_ids[6], "WQ3"), // 2 vs 7
        (seeded_team_ids[2], seeded_team_ids[5], "WQ4"), // 3 vs 6
    ])
}

/// 8-team Double Elimination bracket definition (Item #15).
#[derive(Debug, Clone, Copy)]
pub struct BracketSlotRule {
    pub slot: &'static str,
    pub stage: &'static str,
    pub label: &'static str,
    pub winner_to: Option<(&'static str, u8)>, // (target_slot, side 1 or 2)
    pub loser_to: Option<(&'static str, u8)>,
}

pub const DOUBLE_ELIM_8_RULES: &[BracketSlotRule] = &[
    BracketSlotRule {
        slot: "WQ1",
        stage: "quarterfinal",
        label: "Winners QF 1",
        winner_to: Some(("WSF1", 1)),
        loser_to: Some(("LR1_1", 1)),
    },
    BracketSlotRule {
        slot: "WQ2",
        stage: "quarterfinal",
        label: "Winners QF 2",
        winner_to: Some(("WSF1", 2)),
        loser_to: Some(("LR1_1", 2)),
    },
    BracketSlotRule {
        slot: "WQ3",
        stage: "quarterfinal",
        label: "Winners QF 3",
        winner_to: Some(("WSF2", 1)),
        loser_to: Some(("LR1_2", 1)),
    },
    BracketSlotRule {
        slot: "WQ4",
        stage: "quarterfinal",
        label: "Winners QF 4",
        winner_to: Some(("WSF2", 2)),
        loser_to: Some(("LR1_2", 2)),
    },
    BracketSlotRule {
        slot: "WSF1",
        stage: "semifinal",
        label: "Winners SF 1",
        winner_to: Some(("WF", 1)),
        loser_to: Some(("LR2_2", 1)),
    },
    BracketSlotRule {
        slot: "WSF2",
        stage: "semifinal",
        label: "Winners SF 2",
        winner_to: Some(("WF", 2)),
        loser_to: Some(("LR2_1", 1)),
    },
    BracketSlotRule {
        slot: "WF",
        stage: "winners_finals",
        label: "Winners Finals",
        winner_to: Some(("GF", 1)),
        loser_to: Some(("LF", 1)),
    },
    BracketSlotRule {
        slot: "LR1_1",
        stage: "losers_round_1",
        label: "Losers R1-1",
        winner_to: Some(("LR2_1", 2)),
        loser_to: None,
    },
    BracketSlotRule {
        slot: "LR1_2",
        stage: "losers_round_1",
        label: "Losers R1-2",
        winner_to: Some(("LR2_2", 2)),
        loser_to: None,
    },
    BracketSlotRule {
        slot: "LR2_1",
        stage: "losers_round_2",
        label: "Losers R2-1",
        winner_to: Some(("LSF", 1)),
        loser_to: None,
    },
    BracketSlotRule {
        slot: "LR2_2",
        stage: "losers_round_2",
        label: "Losers R2-2",
        winner_to: Some(("LSF", 2)),
        loser_to: None,
    },
    BracketSlotRule {
        slot: "LSF",
        stage: "losers_semifinal",
        label: "Losers SF",
        winner_to: Some(("LF", 2)),
        loser_to: None,
    },
    BracketSlotRule {
        slot: "LF",
        stage: "losers_finals",
        label: "Losers Finals",
        winner_to: Some(("GF", 2)),
        loser_to: None,
    },
    BracketSlotRule {
        slot: "GF",
        stage: "grand_finals",
        label: "Grand Finals",
        winner_to: None,
        loser_to: None,
    },
];

pub fn find_bracket_rule(slot: &str) -> Option<&'static BracketSlotRule> {
    DOUBLE_ELIM_8_RULES
        .iter()
        .find(|r| r.slot.eq_ignore_ascii_case(slot))
}

/// Snapshot of an existing bracket match used to compute ready next-round pairings.
#[derive(Debug, Clone)]
pub struct BracketMatchSnapshot {
    pub slot: String,
    pub team1_id: i32,
    pub team2_id: i32,
    pub winner_team_id: Option<i32>,
}

/// A newly ready bracket matchup whose two feeder matches have both finished and
/// whose own `slot` does not exist yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyBracketMatch {
    pub slot: &'static str,
    pub stage: &'static str,
    pub team1_id: i32,
    pub team2_id: i32,
}

/// Compute all next-round 8-team Double-Elimination matchups whose both feeder slots are completed
/// and which haven't been created yet.
pub fn compute_ready_bracket_advancements(
    existing: &[BracketMatchSnapshot],
) -> Vec<ReadyBracketMatch> {
    let mut existing_slots = HashSet::new();
    let mut slot_team1: HashMap<&'static str, i32> = HashMap::new();
    let mut slot_team2: HashMap<&'static str, i32> = HashMap::new();

    for m in existing {
        existing_slots.insert(m.slot.to_uppercase());
        if let Some(rule) = find_bracket_rule(&m.slot)
            && let Some(winner_id) = m.winner_team_id
        {
            let loser_id = if winner_id == m.team1_id {
                m.team2_id
            } else {
                m.team1_id
            };
            if let Some((target, side)) = rule.winner_to {
                if side == 1 {
                    slot_team1.insert(target, winner_id);
                } else {
                    slot_team2.insert(target, winner_id);
                }
            }
            if let Some((target, side)) = rule.loser_to {
                if side == 1 {
                    slot_team1.insert(target, loser_id);
                } else {
                    slot_team2.insert(target, loser_id);
                }
            }
        }
    }

    let mut ready = Vec::new();
    for rule in DOUBLE_ELIM_8_RULES {
        if existing_slots.contains(rule.slot) {
            continue;
        }
        if let (Some(&t1), Some(&t2)) = (slot_team1.get(rule.slot), slot_team2.get(rule.slot))
            && t1 != t2
        {
            ready.push(ReadyBracketMatch {
                slot: rule.slot,
                stage: rule.stage,
                team1_id: t1,
                team2_id: t2,
            });
        }
    }
    ready
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agg(id: i32, name: &str, stars: i32, pct: i32, cnt: i32, exp: i32) -> TrackAggregate {
        TrackAggregate {
            team_id: id,
            team_name: name.into(),
            total_stars: stars,
            total_percent: pct,
            districts_submitted: cnt,
            expected_districts: exp,
        }
    }

    #[test]
    fn parses_multiline_scores_and_abbrs() {
        let input = "Capital Peak: 3.95\nWV: 2 088\nGoblin Mines: 3/100";
        let (parsed, errors) = parse_qualifier_input(input);
        assert!(errors.is_empty());
        assert_eq!(parsed.get(&0), Some(&(3, 95)));
        assert_eq!(parsed.get(&2), Some(&(2, 88)));
        assert_eq!(parsed.get(&8), Some(&(3, 100)));
    }

    #[test]
    fn dual_track_disregards_lower_placement_and_flags_ties() {
        let atk = vec![
            agg(1, "Alpha", 18, 550, 6, 6),   // #1 atk
            agg(2, "Bravo", 17, 500, 6, 6),   // #2 atk
            agg(3, "Charlie", 16, 400, 6, 6), // #3 atk
            agg(4, "Delta", 15, 300, 6, 6),   // #4 atk
            agg(5, "Echo", 14, 200, 6, 6),    // #5 atk
            agg(6, "Foxtrot", 13, 100, 6, 6), // #6 atk
            agg(7, "Golf", 12, 50, 6, 6),     // #7 atk
        ];
        let def = vec![
            agg(2, "Bravo", 3, 120, 3, 3), // #1 def -> higher in def (1 < 2), disregard atk!
            agg(8, "Hotel", 4, 150, 3, 3), // #2 def
            agg(3, "Charlie", 5, 200, 3, 3), // #3 def -> tie #3 vs #3 -> admin discretion!
            agg(1, "Alpha", 6, 250, 3, 3), // #4 def -> higher in atk (1 < 4), disregard def!
            agg(9, "India", 7, 260, 3, 3), // #5 def
        ];

        // Before tie resolution: Charlie is flagged pending
        let res = compute_dual_track_qualification(atk.clone(), def.clone(), &HashMap::new(), 5, 3);
        assert_eq!(res.pending_ties.len(), 1);
        assert_eq!(res.pending_ties[0].team_id, 3);

        // Resolve tie: keep Charlie in Attacking
        let mut resolutions = HashMap::new();
        resolutions.insert(3, QualifierTrack::Attacking);
        let res2 = compute_dual_track_qualification(atk, def, &resolutions, 5, 3);
        assert!(res2.pending_ties.is_empty());
        assert_eq!(res2.qualified.len(), 8);

        let atk_q: Vec<i32> = res2
            .qualified
            .iter()
            .filter(|q| q.track == QualifierTrack::Attacking)
            .map(|q| q.team_id)
            .collect();
        let def_q: Vec<i32> = res2
            .qualified
            .iter()
            .filter(|q| q.track == QualifierTrack::Defending)
            .map(|q| q.team_id)
            .collect();
        // Bravo disregarded in atk, so Foxtrot (#6) enters top 5 attacking!
        assert_eq!(atk_q, vec![1, 3, 4, 5, 6]);
        // Alpha and Charlie disregarded in def, so Bravo (#1), Hotel (#2), India (#5) qualify in def!
        assert_eq!(def_q, vec![2, 8, 9]);
    }

    #[test]
    fn advances_double_elim_slots_when_feeders_complete() {
        let existing = vec![
            BracketMatchSnapshot {
                slot: "WQ1".into(),
                team1_id: 1,
                team2_id: 8,
                winner_team_id: Some(1),
            },
            BracketMatchSnapshot {
                slot: "WQ2".into(),
                team1_id: 4,
                team2_id: 5,
                winner_team_id: Some(5),
            },
        ];
        let ready = compute_ready_bracket_advancements(&existing);
        assert_eq!(
            ready,
            vec![
                ReadyBracketMatch {
                    slot: "WSF1",
                    stage: "semifinal",
                    team1_id: 1,
                    team2_id: 5,
                },
                ReadyBracketMatch {
                    slot: "LR1_1",
                    stage: "losers_round_1",
                    team1_id: 8,
                    team2_id: 4,
                },
            ]
        );
    }
}
