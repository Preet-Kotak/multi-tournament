use std::collections::HashSet;
use std::io::Cursor;

use ab_glyph::PxScale;
use anyhow::Result;
use image::{ImageFormat, Rgb, RgbImage};
use imageproc::drawing::{draw_filled_rect_mut, draw_line_segment_mut, draw_text_mut, text_size};
use imageproc::rect::Rect;

use crate::domain::districts::{DISTRICT_ABBRS, DISTRICT_COUNT};
use crate::domain::text::truncate_chars;
use crate::render::fonts::get_fonts;

pub struct BaseMatrixRow {
    pub match_id: i32,
    pub team_name: String,
    pub submitted: HashSet<i32>,
    pub link_only: HashSet<i32>,
    pub active: HashSet<i32>,
    pub banned: HashSet<i32>,
}

/// Render a clean PNG base submission matrix across pending/scheduled matches,
/// showing submitted (`OK`), missing (`--`), and banned/disabled (`BAN` / `-`) cells.
pub fn render_base_matrix_png(tournament_name: &str, rows: &[BaseMatrixRow]) -> Result<Vec<u8>> {
    let fonts = get_fonts();

    let padding = 20i32;
    let title_h = 46i32;
    let header_h = 40i32;
    let row_h = 38i32;
    let team_col_w = 320i32;
    let dist_col_w = 60i32;
    let gap_between_matches = 6i32;

    let match_breaks = rows
        .windows(2)
        .filter(|w| w[0].match_id != w[1].match_id)
        .count() as i32;

    let width = (padding * 2 + team_col_w + dist_col_w * DISTRICT_COUNT as i32) as u32;
    let height = (padding * 2
        + title_h
        + header_h
        + row_h * rows.len().max(1) as i32
        + gap_between_matches * match_breaks
        + 24) as u32;

    let mut img = RgbImage::from_pixel(width, height, Rgb([255, 255, 255]));

    let title_scale = PxScale::from(22.0);
    let hdr_scale = PxScale::from(14.0);
    let row_scale = PxScale::from(14.0);
    let cell_scale = PxScale::from(13.0);

    let title_color = Rgb([30, 64, 175]);
    let hdr_bg = Rgb([219, 234, 254]);
    let dark = Rgb([30, 41, 59]);
    let alt_bg = Rgb([248, 250, 252]);
    let white = Rgb([255, 255, 255]);
    let green = Rgb([22, 163, 74]);
    let red = Rgb([220, 38, 38]);
    let muted = Rgb([107, 114, 128]);
    let sep = Rgb([147, 197, 253]);

    draw_text_mut(
        &mut img,
        title_color,
        padding,
        padding + 4,
        title_scale,
        &fonts.bold,
        &format!("Base Submission Status — {tournament_name}"),
    );

    let mut y = padding + title_h;
    draw_filled_rect_mut(
        &mut img,
        Rect::at(padding, y).of_size(width - (padding * 2) as u32, header_h as u32),
        hdr_bg,
    );
    draw_text_mut(
        &mut img,
        dark,
        padding + 10,
        y + 12,
        hdr_scale,
        &fonts.bold,
        "Match / Team",
    );

    for (i, abbr) in DISTRICT_ABBRS.iter().enumerate() {
        let cx = padding + team_col_w + (i as i32) * dist_col_w;
        let (tw, _) = text_size(hdr_scale, &fonts.bold, abbr);
        draw_text_mut(
            &mut img,
            dark,
            cx + (dist_col_w - tw as i32) / 2,
            y + 12,
            hdr_scale,
            &fonts.bold,
            abbr,
        );
    }

    y += header_h;
    let mut prev_match: Option<i32> = None;
    for (idx, row) in rows.iter().enumerate() {
        if let Some(pm) = prev_match
            && pm != row.match_id
        {
            draw_line_segment_mut(
                &mut img,
                (padding as f32, (y + 2) as f32),
                ((width as i32 - padding) as f32, (y + 2) as f32),
                sep,
            );
            y += gap_between_matches;
        }
        prev_match = Some(row.match_id);

        let bg = if idx % 2 == 0 { alt_bg } else { white };
        draw_filled_rect_mut(
            &mut img,
            Rect::at(padding, y).of_size(width - (padding * 2) as u32, row_h as u32),
            bg,
        );

        let active_done = row
            .active
            .iter()
            .filter(|d| row.submitted.contains(d))
            .count();
        let label = format!(
            "#{} {} ({}/{})",
            row.match_id,
            truncate_chars(&row.team_name, 22),
            active_done,
            row.active.len()
        );
        draw_text_mut(
            &mut img,
            dark,
            padding + 10,
            y + 11,
            row_scale,
            &fonts.regular,
            &label,
        );

        for d in 0..DISTRICT_COUNT as i32 {
            let cx = padding + team_col_w + d * dist_col_w;
            let (txt, color) = if row.banned.contains(&d) {
                ("BAN", muted)
            } else if !row.active.contains(&d) {
                ("-", muted)
            } else if row.submitted.contains(&d) {
                ("OK", green)
            } else if row.link_only.contains(&d) {
                ("LINK", Rgb([217, 119, 6]))
            } else {
                ("MISS", red)
            };

            let (tw, _) = text_size(cell_scale, &fonts.bold, txt);
            draw_text_mut(
                &mut img,
                color,
                cx + (dist_col_w - tw as i32) / 2,
                y + 12,
                cell_scale,
                &fonts.bold,
                txt,
            );
        }
        y += row_h;
    }

    draw_text_mut(
        &mut img,
        muted,
        padding,
        y + 5,
        cell_scale,
        &fonts.regular,
        "OK = Ready (Link+Img)  |  LINK = Needs Screenshot  |  MISS = Missing  |  BAN = Banned  |  - = Disabled",
    );

    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_base_matrix_png_with_bans() {
        let rows = vec![BaseMatrixRow {
            match_id: 7,
            team_name: "Phoenix Clan".into(),
            submitted: [0, 1].into_iter().collect(),
            link_only: [2].into_iter().collect(),
            active: [0, 1, 2, 3, 4, 6, 7, 8].into_iter().collect(),
            banned: [5].into_iter().collect(),
        }];
        let bytes = render_base_matrix_png("Defensive Cup 1", &rows).unwrap();
        assert!(bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]));
        assert!(bytes.len() > 1_000);
    }
}
