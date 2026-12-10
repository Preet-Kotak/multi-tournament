use std::sync::OnceLock;

use ab_glyph::FontRef;

static BOLD_BYTES: &[u8] = include_bytes!("../../assets/fonts/Roboto-Bold.ttf");
static REGULAR_BYTES: &[u8] = include_bytes!("../../assets/fonts/Roboto-Regular.ttf");

pub struct Fonts {
    pub bold: FontRef<'static>,
    pub regular: FontRef<'static>,
}

pub fn get_fonts() -> &'static Fonts {
    static FONTS: OnceLock<Fonts> = OnceLock::new();
    FONTS.get_or_init(|| Fonts {
        bold: FontRef::try_from_slice(BOLD_BYTES).expect("valid embedded Roboto-Bold.ttf"),
        regular: FontRef::try_from_slice(REGULAR_BYTES).expect("valid embedded Roboto-Regular.ttf"),
    })
}
