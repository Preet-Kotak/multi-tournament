use std::io::Cursor;

use ab_glyph::PxScale;
use anyhow::Result;
use image::{ImageFormat, Rgb, RgbImage};
use imageproc::drawing::{draw_filled_rect_mut, draw_line_segment_mut, draw_text_mut, text_size};
use imageproc::rect::Rect;

use crate::domain::schedule::offset_to_local_time;
use crate::domain::text::truncate_chars;
use crate::render::fonts::get_fonts;

pub struct TimezonePlayerEntry {
    pub display_name: String,
    pub offset_minutes: Option<i32>,
    pub timezone_display: Option<String>,
}

pub struct TimezoneTeamGroup {
    pub team_name: String,
    pub players: Vec<TimezonePlayerEntry>,
}

/// Check if `local_hour` lies inside the inclusive/wrapping window `[start_hour, end_hour]`.
fn hour_in_window(local_hour: i32, start_hour: i32, end_hour: i32) -> bool {
    let h = local_hour.rem_euclid(24);
    let s = start_hour.rem_euclid(24);
    let e = end_hour.rem_euclid(24);
    if s <= e {
        (s..=e).contains(&h)
    } else {
        h >= s || h <= e
    }
}

/// Render a high-contrast PNG timezone grid for a match across 09:00–21:00 UTC.
/// Highlights columns where every player with a known timezone is inside the tournament's configured optimal window.
pub fn render_match_timezone_png(
    match_title: &str,
    groups: &[TimezoneTeamGroup],
) -> Result<Vec<u8>> {
    render_match_timezone_png_with_window(match_title, groups, 8, 22)
}

pub fn render_match_timezone_png_with_window(
    match_title: &str,
    groups: &[TimezoneTeamGroup],
    optimal_start_hour: i32,
    optimal_end_hour: i32,
) -> Result<Vec<u8>> {
    let fonts = get_fonts();
    let gmt_hours: Vec<i32> = (9..=21).collect();

    let col_player = 175i32;
    let col_tz = 82i32;
    let col_hour = 54i32;
    let padding = 20i32;
    let title_h = 34i32;
    let header_h = 44i32;
    let team_hdr_h = 26i32;
    let row_h = 34i32;
    let sep_h = 10i32;

    let total_players: i32 = groups.iter().map(|g| g.players.len().max(1) as i32).sum();
    let total_seps = (groups.len().saturating_sub(1)) as i32;

    let width = (padding * 2 + col_player + col_tz + col_hour * gmt_hours.len() as i32) as u32;
    let height = (padding * 2
        + title_h
        + header_h
        + team_hdr_h * groups.len() as i32
        + row_h * total_players
        + sep_h * total_seps
        + 40) as u32;

    let mut img = RgbImage::from_pixel(width, height, Rgb([255, 255, 255]));

    let bold_scale = PxScale::from(16.0);
    let reg_scale = PxScale::from(14.0);
    let small_scale = PxScale::from(12.0);

    let text_dark = Rgb([17, 24, 39]);
    let text_med = Rgb([55, 65, 81]);
    let header_bg = Rgb([31, 41, 55]);
    let white = Rgb([255, 255, 255]);
    let row_alt = Rgb([243, 244, 246]);
    let team_bg = Rgb([229, 231, 235]);
    let sep_color = Rgb([209, 213, 219]);
    let good_slot_bg = Rgb([220, 252, 231]);

    // Check how many players are in comfortable window for each UTC hour
    let known_offsets: Vec<i32> = groups
        .iter()
        .flat_map(|g| g.players.iter().filter_map(|p| p.offset_minutes))
        .collect();
    let total_known = known_offsets.len();
    let hour_fit_counts: Vec<usize> = gmt_hours
        .iter()
        .map(|&h| {
            known_offsets
                .iter()
                .filter(|&&off| {
                    let local_mins = (h * 60 + off).rem_euclid(24 * 60);
                    hour_in_window(local_mins / 60, optimal_start_hour, optimal_end_hour)
                })
                .count()
        })
        .collect();
    let good_hour_flags: Vec<bool> = hour_fit_counts
        .iter()
        .map(|&cnt| total_known > 0 && cnt == total_known)
        .collect();

    let mut ranked_hours: Vec<(i32, usize)> = gmt_hours
        .iter()
        .copied()
        .zip(hour_fit_counts.iter().copied())
        .collect();
    ranked_hours.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top_summary = if total_known == 0 {
        "Best Mutual UTC Windows: Set timezones via /tz set to compute mutual availability."
            .to_string()
    } else {
        let best: Vec<String> = ranked_hours
            .into_iter()
            .take(3)
            .map(|(h, cnt)| format!("{h:02}:00 UTC ({cnt}/{total_known})"))
            .collect();
        format!(
            "Best Mutual Windows ({optimal_start_hour:02}:00-{optimal_end_hour:02}:59 local): {}",
            best.join("  |  ")
        )
    };

    // Title
    let title_text = format!("{match_title} — Availability Grid (UTC Columns)");
    let (tw, _) = text_size(bold_scale, &fonts.bold, &title_text);
    draw_text_mut(
        &mut img,
        text_dark,
        ((width as i32 - tw as i32) / 2).max(padding),
        padding,
        bold_scale,
        &fonts.bold,
        &title_text,
    );

    // Header bar
    let header_y = padding + title_h;
    draw_filled_rect_mut(
        &mut img,
        Rect::at(padding, header_y).of_size(width - (padding * 2) as u32, header_h as u32),
        header_bg,
    );

    let mut x = padding;
    draw_text_mut(
        &mut img,
        white,
        x + 8,
        header_y + 14,
        reg_scale,
        &fonts.bold,
        "Player",
    );
    x += col_player;
    draw_text_mut(
        &mut img,
        white,
        x + 6,
        header_y + 14,
        reg_scale,
        &fonts.bold,
        "TZ",
    );
    x += col_tz;
    for (idx, &h) in gmt_hours.iter().enumerate() {
        let lbl = format!("{h:02}:00");
        let (lw, _) = text_size(small_scale, &fonts.bold, &lbl);
        let hdr_color = if good_hour_flags[idx] {
            Rgb([134, 239, 172])
        } else {
            white
        };
        draw_text_mut(
            &mut img,
            hdr_color,
            x + (col_hour - lw as i32) / 2,
            header_y + 15,
            small_scale,
            &fonts.bold,
            &lbl,
        );
        x += col_hour;
    }

    let mut y = header_y + header_h;
    for (g_idx, group) in groups.iter().enumerate() {
        draw_filled_rect_mut(
            &mut img,
            Rect::at(padding, y).of_size(width - (padding * 2) as u32, team_hdr_h as u32),
            team_bg,
        );
        draw_text_mut(
            &mut img,
            text_dark,
            padding + 8,
            y + 5,
            reg_scale,
            &fonts.bold,
            &format!("▸ {}", truncate_chars(&group.team_name, 40)),
        );
        y += team_hdr_h;

        let iter_players: Vec<TimezonePlayerEntry> = if group.players.is_empty() {
            vec![TimezonePlayerEntry {
                display_name: "(No members)".into(),
                offset_minutes: None,
                timezone_display: None,
            }]
        } else {
            Vec::new()
        };
        let slice: &[TimezonePlayerEntry] = if group.players.is_empty() {
            &iter_players
        } else {
            &group.players
        };

        for (r_idx, p) in slice.iter().enumerate() {
            let bg = if r_idx % 2 == 0 { white } else { row_alt };
            draw_filled_rect_mut(
                &mut img,
                Rect::at(padding, y).of_size(width - (padding * 2) as u32, row_h as u32),
                bg,
            );

            let mut cx = padding;
            let pname = truncate_chars(&p.display_name, 20);
            draw_text_mut(
                &mut img,
                text_dark,
                cx + 8,
                y + 9,
                reg_scale,
                &fonts.regular,
                &pname,
            );
            cx += col_player;

            let tz_lbl = p.timezone_display.as_deref().unwrap_or("--");
            draw_text_mut(
                &mut img,
                text_med,
                cx + 6,
                y + 9,
                reg_scale,
                &fonts.regular,
                tz_lbl,
            );
            cx += col_tz;

            for (h_idx, &h) in gmt_hours.iter().enumerate() {
                if good_hour_flags[h_idx] {
                    draw_filled_rect_mut(
                        &mut img,
                        Rect::at(cx + 1, y + 1).of_size((col_hour - 2) as u32, (row_h - 2) as u32),
                        good_slot_bg,
                    );
                }
                let cell = match p.offset_minutes {
                    Some(off) => offset_to_local_time(h, off),
                    None => "--".into(),
                };
                let (cw, _) = text_size(small_scale, &fonts.regular, &cell);
                draw_text_mut(
                    &mut img,
                    text_dark,
                    cx + (col_hour - cw as i32) / 2,
                    y + 10,
                    small_scale,
                    &fonts.regular,
                    &cell,
                );
                draw_line_segment_mut(
                    &mut img,
                    (cx as f32, y as f32),
                    (cx as f32, (y + row_h) as f32),
                    sep_color,
                );
                cx += col_hour;
            }

            draw_line_segment_mut(
                &mut img,
                (padding as f32, (y + row_h) as f32),
                ((width as i32 - padding) as f32, (y + row_h) as f32),
                sep_color,
            );
            y += row_h;
        }

        if g_idx + 1 < groups.len() {
            y += sep_h;
        }
    }

    draw_text_mut(
        &mut img,
        text_med,
        padding,
        y + 6,
        small_scale,
        &fonts.regular,
        &top_summary,
    );
    draw_text_mut(
        &mut img,
        text_med,
        padding,
        y + 22,
        small_scale,
        &fonts.regular,
        "Green columns = all listed players with set timezones fall inside the configured local window.",
    );

    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_png_with_mixed_timezones() {
        let groups = vec![
            TimezoneTeamGroup {
                team_name: "Alpha Squad".into(),
                players: vec![
                    TimezonePlayerEntry {
                        display_name: "LeaderOne".into(),
                        offset_minutes: Some(330),
                        timezone_display: Some("+05:30".into()),
                    },
                    TimezonePlayerEntry {
                        display_name: "PlayerTwo".into(),
                        offset_minutes: None,
                        timezone_display: None,
                    },
                ],
            },
            TimezoneTeamGroup {
                team_name: "Bravo Defenders".into(),
                players: vec![TimezonePlayerEntry {
                    display_name: "DefenderA".into(),
                    offset_minutes: Some(0),
                    timezone_display: Some("UTC".into()),
                }],
            },
        ];
        let bytes = render_match_timezone_png("Match #1: Alpha vs Bravo", &groups).unwrap();
        // PNG magic signature: 89 50 4E 47 0D 0A 1A 0A
        assert!(bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]));
        assert!(bytes.len() > 1_000);
    }
}
