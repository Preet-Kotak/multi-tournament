use std::collections::HashMap;
use std::io::Cursor;

use ab_glyph::PxScale;
use anyhow::Result;
use image::{ImageFormat, Rgb, RgbImage};
use imageproc::drawing::{draw_filled_rect_mut, draw_line_segment_mut, draw_text_mut, text_size};
use imageproc::rect::Rect;

use crate::domain::text::truncate_chars;
use crate::render::fonts::get_fonts;

#[derive(Debug, Clone)]
pub struct BracketMatchCard {
    pub slot: String,
    pub match_id: Option<i32>,
    pub team1_name: String,
    pub team2_name: String,
    pub score1: String,
    pub score2: String,
    pub winner_side: Option<u8>, // Some(1) or Some(2)
    pub status: String,
}

/// Render an 8-team Double Elimination bracket diagram as PNG (Winners, Losers, and Grand Finals).
pub fn render_bracket_png(tournament_name: &str, cards: &[BracketMatchCard]) -> Result<Vec<u8>> {
    let fonts = get_fonts();
    let card_map: HashMap<String, &BracketMatchCard> =
        cards.iter().map(|c| (c.slot.to_uppercase(), c)).collect();

    let width: u32 = 1380;
    let height: u32 = 880;
    let mut img = RgbImage::from_pixel(width, height, Rgb([248, 250, 252]));

    let title_scale = PxScale::from(24.0);
    let section_scale = PxScale::from(16.0);
    let slot_scale = PxScale::from(11.0);
    let team_scale = PxScale::from(13.0);

    let title_color = Rgb([15, 23, 42]);
    let section_winners = Rgb([29, 78, 216]);
    let section_losers = Rgb([180, 83, 9]);
    let section_gf = Rgb([124, 58, 237]);
    let card_bg = Rgb([255, 255, 255]);
    let card_border = Rgb([203, 213, 225]);
    let card_active_border = Rgb([37, 99, 235]);
    let win_bg = Rgb([220, 252, 231]);
    let text_dark = Rgb([17, 24, 39]);
    let text_muted = Rgb([100, 116, 139]);
    let line_color = Rgb([148, 163, 184]);

    draw_text_mut(
        &mut img,
        title_color,
        28,
        20,
        title_scale,
        &fonts.bold,
        &format!("{tournament_name} — 8-Team Double Elimination Bracket"),
    );

    draw_text_mut(
        &mut img,
        section_winners,
        28,
        62,
        section_scale,
        &fonts.bold,
        "WINNERS BRACKET",
    );
    draw_text_mut(
        &mut img,
        section_losers,
        28,
        490,
        section_scale,
        &fonts.bold,
        "LOSERS BRACKET",
    );
    draw_text_mut(
        &mut img,
        section_gf,
        1085,
        220,
        section_scale,
        &fonts.bold,
        "GRAND FINALS",
    );

    let card_w = 230i32;
    let card_h = 72i32;

    // Coordinates (x, y) for each slot
    let positions: &[(&str, i32, i32)] = &[
        // Winners QF (Round 1)
        ("WQ1", 28, 96),
        ("WQ2", 28, 186),
        ("WQ3", 28, 286),
        ("WQ4", 28, 376),
        // Winners SF
        ("WSF1", 315, 141),
        ("WSF2", 315, 331),
        // Winners Finals
        ("WF", 605, 236),
        // Losers R1
        ("LR1_1", 28, 526),
        ("LR1_2", 28, 696),
        // Losers R2
        ("LR2_1", 315, 526),
        ("LR2_2", 315, 696),
        // Losers SF
        ("LSF", 605, 611),
        // Losers Finals
        ("LF", 855, 611),
        // Grand Finals
        ("GF", 1085, 260),
    ];

    let pos_map: HashMap<&str, (i32, i32)> =
        positions.iter().map(|&(s, x, y)| (s, (x, y))).collect();

    // Draw orthogonal connector lines
    let connect = |img: &mut RgbImage, from: &str, to: &str| {
        if let (Some(&(x1, y1)), Some(&(x2, y2))) = (pos_map.get(from), pos_map.get(to)) {
            let sx = (x1 + card_w) as f32;
            let sy = (y1 + card_h / 2) as f32;
            let ex = x2 as f32;
            let ey = (y2 + card_h / 2) as f32;
            let mx = sx + (ex - sx) / 2.0;
            draw_line_segment_mut(img, (sx, sy), (mx, sy), line_color);
            draw_line_segment_mut(img, (mx, sy), (mx, ey), line_color);
            draw_line_segment_mut(img, (mx, ey), (ex, ey), line_color);
        }
    };

    for &(from, to) in &[
        ("WQ1", "WSF1"),
        ("WQ2", "WSF1"),
        ("WQ3", "WSF2"),
        ("WQ4", "WSF2"),
        ("WSF1", "WF"),
        ("WSF2", "WF"),
        ("WF", "GF"),
        ("LR1_1", "LR2_1"),
        ("LR1_2", "LR2_2"),
        ("LR2_1", "LSF"),
        ("LR2_2", "LSF"),
        ("LSF", "LF"),
        ("LF", "GF"),
    ] {
        connect(&mut img, from, to);
    }

    for &(slot, x, y) in positions {
        let card = card_map.get(slot).copied();
        let border = match card {
            Some(c) if matches!(c.status.as_str(), "active" | "scheduled") => card_active_border,
            _ => card_border,
        };

        draw_filled_rect_mut(
            &mut img,
            Rect::at(x - 1, y - 1).of_size((card_w + 2) as u32, (card_h + 2) as u32),
            border,
        );
        draw_filled_rect_mut(
            &mut img,
            Rect::at(x, y).of_size(card_w as u32, card_h as u32),
            card_bg,
        );

        let mid_y = y + 22;
        draw_line_segment_mut(
            &mut img,
            (x as f32, mid_y as f32),
            ((x + card_w) as f32, mid_y as f32),
            card_border,
        );

        let hdr_text = match card.and_then(|c| c.match_id) {
            Some(mid) => format!("{slot}  (#{mid})"),
            None => slot.to_string(),
        };
        draw_text_mut(
            &mut img,
            text_muted,
            x + 8,
            y + 5,
            slot_scale,
            &fonts.bold,
            &hdr_text,
        );

        if let Some(c) = card {
            let (st_w, _) = text_size(slot_scale, &fonts.regular, &c.status);
            draw_text_mut(
                &mut img,
                text_muted,
                x + card_w - st_w as i32 - 8,
                y + 5,
                slot_scale,
                &fonts.regular,
                &c.status,
            );
        }

        let row_h = (card_h - 22) / 2;
        if let Some(c) = card {
            if c.winner_side == Some(1) {
                draw_filled_rect_mut(
                    &mut img,
                    Rect::at(x + 1, mid_y + 1).of_size((card_w - 2) as u32, (row_h - 1) as u32),
                    win_bg,
                );
            } else if c.winner_side == Some(2) {
                draw_filled_rect_mut(
                    &mut img,
                    Rect::at(x + 1, mid_y + row_h + 1)
                        .of_size((card_w - 2) as u32, (row_h - 2) as u32),
                    win_bg,
                );
            }

            let t1 = truncate_chars(&c.team1_name, 16);
            let t2 = truncate_chars(&c.team2_name, 16);
            draw_text_mut(
                &mut img,
                text_dark,
                x + 8,
                mid_y + 6,
                team_scale,
                if c.winner_side == Some(1) {
                    &fonts.bold
                } else {
                    &fonts.regular
                },
                &t1,
            );
            let (s1w, _) = text_size(slot_scale, &fonts.bold, &c.score1);
            draw_text_mut(
                &mut img,
                text_dark,
                x + card_w - s1w as i32 - 8,
                mid_y + 7,
                slot_scale,
                &fonts.bold,
                &c.score1,
            );

            draw_text_mut(
                &mut img,
                text_dark,
                x + 8,
                mid_y + row_h + 6,
                team_scale,
                if c.winner_side == Some(2) {
                    &fonts.bold
                } else {
                    &fonts.regular
                },
                &t2,
            );
            let (s2w, _) = text_size(slot_scale, &fonts.bold, &c.score2);
            draw_text_mut(
                &mut img,
                text_dark,
                x + card_w - s2w as i32 - 8,
                mid_y + row_h + 7,
                slot_scale,
                &fonts.bold,
                &c.score2,
            );
        } else {
            draw_text_mut(
                &mut img,
                text_muted,
                x + 10,
                mid_y + 16,
                team_scale,
                &fonts.regular,
                "TBD — awaiting feeders",
            );
        }
    }

    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_bracket_png() {
        let cards = vec![BracketMatchCard {
            slot: "WQ1".into(),
            match_id: Some(12),
            team1_name: "Alpha Titans".into(),
            team2_name: "Omega Guardians".into(),
            score1: "25★ 100%".into(),
            score2: "24★ 95%".into(),
            winner_side: Some(1),
            status: "completed".into(),
        }];
        let bytes = render_bracket_png("Defensive Open S1", &cards).unwrap();
        assert!(bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]));
        assert!(bytes.len() > 2_000);
    }
}
