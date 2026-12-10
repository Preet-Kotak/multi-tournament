use serenity::all::{Colour, CreateEmbed};

pub fn ok_embed(title: impl Into<String>, desc: impl Into<String>) -> CreateEmbed {
    CreateEmbed::new()
        .title(format!("✅ {}", title.into()))
        .description(desc.into())
        .color(Colour::DARK_GREEN)
}

pub fn err_embed(title: impl Into<String>, desc: impl Into<String>) -> CreateEmbed {
    CreateEmbed::new()
        .title(format!("❌ {}", title.into()))
        .description(desc.into())
        .color(Colour::RED)
}

pub fn warn_embed(title: impl Into<String>, desc: impl Into<String>) -> CreateEmbed {
    CreateEmbed::new()
        .title(format!("⚠️ {}", title.into()))
        .description(desc.into())
        .color(Colour::ORANGE)
}

pub fn info_embed(title: impl Into<String>, desc: impl Into<String>) -> CreateEmbed {
    CreateEmbed::new()
        .title(title.into())
        .description(desc.into())
        .color(Colour::BLURPLE)
}

pub fn rank_badge(position: usize) -> String {
    match position {
        1 => "🥇".into(),
        2 => "🥈".into(),
        3 => "🥉".into(),
        n => format!("#{n}"),
    }
}

pub fn stage_label(stage: &str) -> &'static str {
    match stage {
        "winners_qf" => "Winners Quarterfinals",
        "winners_sf" => "Winners Semifinals",
        "winners_finals" => "Winners Finals (No Bans)",
        "losers_r1" => "Losers Round 1",
        "losers_r2" => "Losers Round 2",
        "losers_sf" => "Losers Semifinals",
        "losers_finals" => "Losers Finals (No Bans)",
        "grand_finals" => "Grand Finals (No Bans)",
        _ => "Standard Match",
    }
}
