/// Convert ASCII letters and digits into Unicode mathematical sans-serif bold for embed headings.
pub fn to_sans_serif_bold(input: &str) -> String {
    input
        .chars()
        .map(|c| match c {
            'A'..='Z' => char::from_u32(0x1D5D4 + (c as u32 - 'A' as u32)).unwrap_or(c),
            'a'..='z' => char::from_u32(0x1D5EE + (c as u32 - 'a' as u32)).unwrap_or(c),
            '0'..='9' => char::from_u32(0x1D7EC + (c as u32 - '0' as u32)).unwrap_or(c),
            _ => c,
        })
        .collect()
}

/// Convert ASCII letters and digits into Unicode mathematical bold serif for Discord channel/category names.
pub fn to_bold_serif(input: &str) -> String {
    input
        .chars()
        .map(|c| match c {
            'A'..='Z' => char::from_u32(0x1D400 + (c as u32 - 'A' as u32)).unwrap_or(c),
            'a'..='z' => char::from_u32(0x1D41A + (c as u32 - 'a' as u32)).unwrap_or(c),
            '0'..='9' => char::from_u32(0x1D7CE + (c as u32 - '0' as u32)).unwrap_or(c),
            _ => c,
        })
        .collect()
}

/// Format a clickable Discord profile link without pinging the user.
pub fn player_link(user_id: i64, display_name: &str) -> String {
    format!("[{display_name}](<https://discord.com/users/{user_id}>)")
}

/// Truncate a string cleanly to at most `max_chars` characters, appending `…` if truncated.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}
