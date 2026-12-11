//! Theme preset tokens (Settings → Appearance → Preset).
//!
//! Values are the approved design tokens from the theme presets v2 mockups
//! (`PRESETS.md`), one light and one dark set per preset. `Default` is only
//! used to draw its picker card: applying Default keeps the stock theme.

use crate::download::FileTypeKind;
use crate::settings::ThemePreset;

/// One preset variant. Colors are `0xRRGGBB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresetTokens {
    /// Bold presets carry the accent into the primary button, the active nav
    /// item and the selected row.
    pub bold: bool,
    /// Window background, download list.
    pub bg: u32,
    /// Sidebar.
    pub side: u32,
    /// Fields, cards, search.
    pub surface: u32,
    /// Borders, bar tracks, row dividers.
    pub border: u32,
    /// Primary text.
    pub text: u32,
    /// Secondary text, icons, column headers.
    pub muted: u32,
    /// Accent fill: active marker, selected card, state dot.
    pub accent: u32,
    /// Accent used as text.
    pub accent_text: u32,
    /// Progress bar fill.
    pub progress: u32,
    /// Text or icon on an accent fill.
    pub ink: u32,
    /// Done state.
    pub ok: u32,
    /// Paused state.
    pub warn: u32,
    /// Failed state.
    pub err: u32,
    /// Selected download row background.
    pub rowsel: u32,
    /// Active nav item background.
    pub navsel: u32,
    /// Primary button background.
    pub btnbg: u32,
    /// Primary button text.
    pub btnfg: u32,
    /// Hover fill (surface mixed 7% toward text).
    pub hover: u32,
}

/// Tokens for `preset` in the dark or light variant. `None` for Customize,
/// which has no fixed palette.
pub fn preset_tokens(preset: ThemePreset, is_dark: bool) -> Option<&'static PresetTokens> {
    let (dark, light) = match preset {
        ThemePreset::Default => (&DEFAULT_DARK, &DEFAULT_LIGHT),
        ThemePreset::GraphiteAmber => (&GRAPHITE_AMBER_DARK, &GRAPHITE_AMBER_LIGHT),
        ThemePreset::Harbor => (&HARBOR_DARK, &HARBOR_LIGHT),
        ThemePreset::Paper => (&PAPER_DARK, &PAPER_LIGHT),
        ThemePreset::Linen => (&LINEN_DARK, &LINEN_LIGHT),
        ThemePreset::Moss => (&MOSS_DARK, &MOSS_LIGHT),
        ThemePreset::Copper => (&COPPER_DARK, &COPPER_LIGHT),
        ThemePreset::Cerise => (&CERISE_DARK, &CERISE_LIGHT),
        ThemePreset::Indigo => (&INDIGO_DARK, &INDIGO_LIGHT),
        ThemePreset::Custom => return None,
    };
    Some(if is_dark { dark } else { light })
}

/// Icon colour of a file-type group in the download list, as `0xRRGGBB`.
///
/// One dark and one light value per group, the same in every preset (approved
/// mockup `design/file-type-colours/COLOURS.md`). `Other` has no colour of its
/// own: it keeps the preset's `muted_foreground`, so it returns `None`.
pub fn file_type_color(kind: FileTypeKind, is_dark: bool) -> Option<u32> {
    let (dark, light) = match kind {
        FileTypeKind::Video => (0xE37C3A, 0x873E03),
        FileTypeKind::Audio => (0xABAAFD, 0x5C50B9),
        FileTypeKind::Compressed => (0xBB7FD8, 0x71388B),
        FileTypeKind::Images => (0x3ABDBE, 0x006A6B),
        FileTypeKind::Documents => (0x91D9FE, 0x0D77A0),
        FileTypeKind::Programs => (0xFFB4D9, 0xA64D7E),
        FileTypeKind::Other => return None,
    };
    Some(if is_dark { dark } else { light })
}

/// File-type colors for the picker card thumbnails, in sidebar order:
/// Video, Audio, Compressed, Images, Documents.
pub fn file_type_colors(is_dark: bool) -> [u32; 5] {
    if is_dark {
        [0xE8906E, 0x7FB2F0, 0xB79CF0, 0x6CCB9B, 0xD9BE6A]
    } else {
        [0xB0480F, 0x1F63B5, 0x6B46C1, 0x0F7B53, 0x8A6100]
    }
}

const DEFAULT_DARK: PresetTokens = PresetTokens {
    bold: false,
    bg: 0x0A0A0A,
    side: 0x0A0A0A,
    surface: 0x161616,
    border: 0x262626,
    text: 0xF5F5F5,
    muted: 0xA3A3A3,
    accent: 0xE5E5E5,
    accent_text: 0xE5E5E5,
    progress: 0xE5E5E5,
    ink: 0x0A0A0A,
    ok: 0x4ADE80,
    warn: 0xFBBF24,
    err: 0xF87171,
    rowsel: 0x262626,
    navsel: 0x262626,
    btnbg: 0xF5F5F5,
    btnfg: 0x0A0A0A,
    hover: 0x262626,
};
const DEFAULT_LIGHT: PresetTokens = PresetTokens {
    bold: false,
    bg: 0xFFFFFF,
    side: 0xFAFAFA,
    surface: 0xFAFAFA,
    border: 0xE5E5E5,
    text: 0x171717,
    muted: 0x525252,
    accent: 0x171717,
    accent_text: 0x171717,
    progress: 0x171717,
    ink: 0xFAFAFA,
    ok: 0x15803D,
    warn: 0xA16207,
    err: 0xB91C1C,
    rowsel: 0xEAEAEA,
    navsel: 0xEAEAEA,
    btnbg: 0x171717,
    btnfg: 0xFFFFFF,
    hover: 0xEAEAEA,
};
const GRAPHITE_AMBER_DARK: PresetTokens = PresetTokens {
    bold: false,
    bg: 0x17181A,
    side: 0x121315,
    surface: 0x1E2022,
    border: 0x2B2E32,
    text: 0xECEDEE,
    muted: 0xA9AEB4,
    accent: 0xE5A63B,
    accent_text: 0xE5A63B,
    progress: 0xE5A63B,
    ink: 0x17181A,
    ok: 0x5FC48A,
    warn: 0x8FA6CF,
    err: 0xF0707A,
    rowsel: 0x2C2E30,
    navsel: 0x2C2E30,
    btnbg: 0xECEDEE,
    btnfg: 0x17181A,
    hover: 0x2C2E30,
};
const GRAPHITE_AMBER_LIGHT: PresetTokens = PresetTokens {
    bold: false,
    bg: 0xFBFBFB,
    side: 0xF2F2F3,
    surface: 0xFFFFFF,
    border: 0xE0E2E5,
    text: 0x17181A,
    muted: 0x55595F,
    accent: 0xBF790A,
    accent_text: 0x8A5A00,
    // Darker than the accent at the same hue (L 39.4% -> 37.3%) so the fill
    // keeps 3:1 against its track (`border`): 2.72 with #BF790A, 3.01 now.
    progress: 0xB57209,
    ink: 0x17181A,
    ok: 0x1B7F46,
    warn: 0x3F5F9E,
    err: 0xB42335,
    rowsel: 0xEFEFEF,
    navsel: 0xEFEFEF,
    btnbg: 0x17181A,
    btnfg: 0xFBFBFB,
    hover: 0xEFEFEF,
};
const HARBOR_DARK: PresetTokens = PresetTokens {
    bold: false,
    bg: 0x0F1720,
    side: 0x0B121A,
    surface: 0x152130,
    border: 0x243447,
    text: 0xE6EDF3,
    muted: 0x9FB1C2,
    accent: 0x3FC1BA,
    accent_text: 0x3FC1BA,
    progress: 0x3FC1BA,
    ink: 0x04201F,
    ok: 0x5BC98A,
    warn: 0xE0B04C,
    err: 0xF28B82,
    rowsel: 0x242F3E,
    navsel: 0x242F3E,
    btnbg: 0xE6EDF3,
    btnfg: 0x0F1720,
    hover: 0x242F3E,
};
const HARBOR_LIGHT: PresetTokens = PresetTokens {
    bold: false,
    bg: 0xFFFFFF,
    side: 0xF1F4F7,
    surface: 0xF8FAFC,
    border: 0xD9E0E7,
    text: 0x15212C,
    muted: 0x455768,
    accent: 0x0B7F7A,
    accent_text: 0x0A6C68,
    progress: 0x0B7F7A,
    ink: 0xFFFFFF,
    ok: 0x1B7F46,
    warn: 0x9A5B00,
    err: 0xB42335,
    rowsel: 0xE8EBED,
    navsel: 0xE8EBED,
    btnbg: 0x15212C,
    btnfg: 0xFFFFFF,
    hover: 0xE8EBED,
};
const PAPER_DARK: PresetTokens = PresetTokens {
    bold: false,
    bg: 0x1C1B1A,
    side: 0x171615,
    surface: 0x262524,
    border: 0x373533,
    text: 0xF5F5F4,
    muted: 0xB8B3AD,
    accent: 0x8FA8FF,
    accent_text: 0x8FA8FF,
    progress: 0x8FA8FF,
    ink: 0x0F1730,
    ok: 0x5BC98A,
    warn: 0xE0B04C,
    err: 0xF28B82,
    rowsel: 0x343433,
    navsel: 0x343433,
    btnbg: 0xF5F5F4,
    btnfg: 0x1C1B1A,
    hover: 0x343433,
};
const PAPER_LIGHT: PresetTokens = PresetTokens {
    bold: false,
    bg: 0xFAFAF9,
    side: 0xF3F2F0,
    surface: 0xFFFFFF,
    border: 0xE7E5E4,
    text: 0x1C1917,
    muted: 0x57534E,
    accent: 0x2F54D6,
    accent_text: 0x2F54D6,
    progress: 0x2F54D6,
    ink: 0xFFFFFF,
    ok: 0x15803D,
    warn: 0xA16207,
    err: 0xB91C1C,
    rowsel: 0xEFEFEF,
    navsel: 0xEFEFEF,
    btnbg: 0x1C1917,
    btnfg: 0xFAFAF9,
    hover: 0xEFEFEF,
};
const LINEN_DARK: PresetTokens = PresetTokens {
    bold: false,
    bg: 0x1F1C19,
    side: 0x191714,
    surface: 0x28241F,
    border: 0x3A352E,
    text: 0xF3EEE4,
    muted: 0xBDB5A6,
    accent: 0xD3A1D6,
    accent_text: 0xD3A1D6,
    progress: 0xD3A1D6,
    ink: 0x2A1230,
    ok: 0x6FC08F,
    warn: 0xE0B04C,
    err: 0xF28B82,
    rowsel: 0x36322D,
    navsel: 0x36322D,
    btnbg: 0xF3EEE4,
    btnfg: 0x1F1C19,
    hover: 0x36322D,
};
const LINEN_LIGHT: PresetTokens = PresetTokens {
    bold: false,
    bg: 0xFBFAF7,
    side: 0xF2F0EB,
    surface: 0xFFFFFF,
    border: 0xE3DFD6,
    text: 0x26231E,
    muted: 0x5A554B,
    accent: 0x7B3F7E,
    accent_text: 0x7B3F7E,
    progress: 0x7B3F7E,
    ink: 0xFFFFFF,
    ok: 0x2F7A4F,
    warn: 0x94600B,
    err: 0xB3392E,
    rowsel: 0xF0F0EF,
    navsel: 0xF0F0EF,
    btnbg: 0x26231E,
    btnfg: 0xFBFAF7,
    hover: 0xF0F0EF,
};
const MOSS_DARK: PresetTokens = PresetTokens {
    bold: true,
    bg: 0x11170F,
    side: 0x1A2A15,
    surface: 0x182216,
    border: 0x2C3E27,
    text: 0xEAF0E6,
    muted: 0xAEBCA6,
    accent: 0x6AC059,
    accent_text: 0x6AC059,
    progress: 0x6AC059,
    ink: 0x0E1A0A,
    ok: 0x6FC79A,
    warn: 0xE0B04C,
    err: 0xF28B82,
    rowsel: 0x243B1E,
    navsel: 0x243B1E,
    btnbg: 0x6AC059,
    btnfg: 0x0E1A0A,
    hover: 0x273025,
};
const MOSS_LIGHT: PresetTokens = PresetTokens {
    bold: true,
    bg: 0xF8FAF6,
    side: 0xE3EDDD,
    surface: 0xFFFFFF,
    border: 0xD3E0CC,
    text: 0x17200F,
    muted: 0x4C5A45,
    accent: 0x296E1C,
    accent_text: 0x296E1C,
    progress: 0x296E1C,
    ink: 0xFFFFFF,
    ok: 0x1B7F46,
    warn: 0x94600B,
    err: 0xB42335,
    rowsel: 0xDCEBD4,
    navsel: 0xD2E5C8,
    btnbg: 0x296E1C,
    btnfg: 0xFFFFFF,
    hover: 0xEFEFEE,
};
const COPPER_DARK: PresetTokens = PresetTokens {
    bold: true,
    bg: 0x1A1410,
    side: 0x2E211A,
    surface: 0x241B15,
    border: 0x43332A,
    text: 0xF3EAE3,
    muted: 0xC4AFA1,
    accent: 0xE08A4F,
    // OKLCH L 0.7122 -> 0.7153 (lightness only) so the extension's accent
    // text clears 4.5:1 on the pressed row (rowsel): 4.46 -> 4.51.
    accent_text: 0xE18B50,
    progress: 0xE08A4F,
    ink: 0x22120A,
    ok: 0x6FC79A,
    warn: 0xE0B04C,
    err: 0xF28B82,
    rowsel: 0x4A3226,
    navsel: 0x4A3226,
    btnbg: 0xE08A4F,
    btnfg: 0x22120A,
    hover: 0x322923,
};
const COPPER_LIGHT: PresetTokens = PresetTokens {
    bold: true,
    bg: 0xFDFAF8,
    side: 0xF5E7DD,
    surface: 0xFFFFFF,
    border: 0xEAD8CB,
    text: 0x241811,
    muted: 0x644E41,
    accent: 0xA8501C,
    // OKLCH L 0.5334 -> 0.5207 (lightness only) so the extension's accent
    // text clears 4.5:1 on the pressed row (rowsel): 4.26 -> 4.50.
    accent_text: 0xA44C17,
    progress: 0xA8501C,
    ink: 0xFFFFFF,
    ok: 0x1B7F46,
    warn: 0x94600B,
    err: 0xB42335,
    rowsel: 0xF4DFD1,
    navsel: 0xF0D6C5,
    btnbg: 0xA8501C,
    btnfg: 0xFFFFFF,
    hover: 0xF0EFEE,
};

// Bold themes (design/bold-themes/THEMES.md): Cerise from round 1, Indigo from round 2.
const CERISE_DARK: PresetTokens = PresetTokens {
    bold: true,
    bg: 0x2C0D1B,
    side: 0x4E092E,
    surface: 0x3A0D23,
    border: 0x6C2E4A,
    text: 0xFBF0F4,
    muted: 0xC5BEC0,
    accent: 0xFF77B4,
    accent_text: 0xFF77B4,
    progress: 0xFF77B4,
    ink: 0x1E0410,
    ok: 0x6FC79A,
    warn: 0xE0B04C,
    err: 0xF28B82,
    rowsel: 0x66153F,
    navsel: 0x7F1D4F,
    btnbg: 0xFF77B4,
    btnfg: 0x1E0410,
    hover: 0x4D2235,
};
const CERISE_LIGHT: PresetTokens = PresetTokens {
    bold: true,
    bg: 0xFFF2F6,
    side: 0xFFC7DC,
    surface: 0xFFFAFC,
    border: 0xEFACC6,
    text: 0x250C17,
    muted: 0x46393E,
    accent: 0xB1086B,
    accent_text: 0xB1086B,
    progress: 0xB1086B,
    ink: 0xFFF8FA,
    ok: 0x1B7F46,
    warn: 0x94600B,
    err: 0xB42335,
    rowsel: 0xFFD4E4,
    navsel: 0xFEABCC,
    btnbg: 0xB1086B,
    btnfg: 0xFFF8FA,
    hover: 0xFFE5EE,
};
const INDIGO_DARK: PresetTokens = PresetTokens {
    bold: true,
    bg: 0x1B0548,
    side: 0x250460,
    surface: 0x24075B,
    border: 0x4B1AAD,
    text: 0xF3F2FB,
    muted: 0xA9A9AE,
    accent: 0x9B8BFC,
    accent_text: 0x9B8BFC,
    progress: 0x9B8BFC,
    ink: 0x0E0922,
    ok: 0x6FC79A,
    warn: 0xE0B04C,
    err: 0xF28B82,
    rowsel: 0x310778,
    navsel: 0x3D0794,
    btnbg: 0x9B8BFC,
    btnfg: 0x0E0922,
    hover: 0x290A64,
};
const INDIGO_LIGHT: PresetTokens = PresetTokens {
    bold: true,
    bg: 0xEBEAFE,
    side: 0xA497FC,
    surface: 0xF6F6FD,
    border: 0x9280F5,
    text: 0x151229,
    muted: 0x232136,
    accent: 0x41079D,
    accent_text: 0x41079D,
    progress: 0x41079D,
    ink: 0xFAF9FF,
    ok: 0x166A39,
    warn: 0x94600B,
    err: 0xB42335,
    rowsel: 0xCBC7FD,
    navsel: 0xA497FC,
    btnbg: 0x41079D,
    btnfg: 0xFAF9FF,
    hover: 0xDDDCFC,
};

#[cfg(test)]
mod tests {
    use super::{file_type_color, preset_tokens, PresetTokens};
    use crate::download::FileTypeKind;
    use crate::settings::ThemePreset;

    /// `(kind, dark, light)` exactly as in design/file-type-colours/COLOURS.md "Tokens".
    const TABLE: [(FileTypeKind, u32, u32); 6] = [
        (FileTypeKind::Video, 0xE37C3A, 0x873E03),
        (FileTypeKind::Audio, 0xABAAFD, 0x5C50B9),
        (FileTypeKind::Compressed, 0xBB7FD8, 0x71388B),
        (FileTypeKind::Images, 0x3ABDBE, 0x006A6B),
        (FileTypeKind::Documents, 0x91D9FE, 0x0D77A0),
        (FileTypeKind::Programs, 0xFFB4D9, 0xA64D7E),
    ];

    #[test]
    fn video_colour_per_mode() {
        assert_eq!(file_type_color(FileTypeKind::Video, true), Some(0xE37C3A));
        assert_eq!(file_type_color(FileTypeKind::Video, false), Some(0x873E03));
    }

    #[test]
    fn audio_colour_per_mode() {
        assert_eq!(file_type_color(FileTypeKind::Audio, true), Some(0xABAAFD));
        assert_eq!(file_type_color(FileTypeKind::Audio, false), Some(0x5C50B9));
    }

    #[test]
    fn compressed_colour_per_mode() {
        assert_eq!(
            file_type_color(FileTypeKind::Compressed, true),
            Some(0xBB7FD8)
        );
        assert_eq!(
            file_type_color(FileTypeKind::Compressed, false),
            Some(0x71388B)
        );
    }

    #[test]
    fn images_colour_per_mode() {
        assert_eq!(file_type_color(FileTypeKind::Images, true), Some(0x3ABDBE));
        assert_eq!(file_type_color(FileTypeKind::Images, false), Some(0x006A6B));
    }

    #[test]
    fn documents_colour_per_mode() {
        assert_eq!(
            file_type_color(FileTypeKind::Documents, true),
            Some(0x91D9FE)
        );
        assert_eq!(
            file_type_color(FileTypeKind::Documents, false),
            Some(0x0D77A0)
        );
    }

    #[test]
    fn programs_colour_per_mode() {
        assert_eq!(
            file_type_color(FileTypeKind::Programs, true),
            Some(0xFFB4D9)
        );
        assert_eq!(
            file_type_color(FileTypeKind::Programs, false),
            Some(0xA64D7E)
        );
    }

    #[test]
    fn other_has_no_colour_of_its_own() {
        assert_eq!(file_type_color(FileTypeKind::Other, true), None);
        assert_eq!(file_type_color(FileTypeKind::Other, false), None);
    }

    #[test]
    fn every_kind_is_covered_by_the_table() {
        for kind in FileTypeKind::ALL {
            let in_table = TABLE.iter().any(|(k, _, _)| *k == kind);
            assert_eq!(in_table, kind != FileTypeKind::Other, "{kind:?}");
            for dark in [true, false] {
                assert_eq!(file_type_color(kind, dark).is_some(), in_table, "{kind:?}");
            }
        }
    }

    #[test]
    fn colours_are_distinct_within_a_mode() {
        for dark in [true, false] {
            let mut seen: Vec<u32> = Vec::new();
            for (kind, _, _) in TABLE {
                let c = file_type_color(kind, dark).unwrap();
                assert!(!seen.contains(&c), "{kind:?} dark={dark} repeats {c:06X}");
                seen.push(c);
            }
        }
    }

    /// Cerise (THEMES.md "Cerise" table) and Indigo (THEMES.md "Indigo (the only pass), tokens"),
    /// all 19 `PresetTokens` fields per variant, copied from the mockup.
    #[test]
    fn bold_theme_tokens_match_themes_md() {
        let want = [
            (
                ThemePreset::Cerise,
                true,
                PresetTokens {
                    bold: true,
                    bg: 0x2C0D1B,
                    side: 0x4E092E,
                    surface: 0x3A0D23,
                    border: 0x6C2E4A,
                    text: 0xFBF0F4,
                    muted: 0xC5BEC0,
                    accent: 0xFF77B4,
                    accent_text: 0xFF77B4,
                    progress: 0xFF77B4,
                    ink: 0x1E0410,
                    ok: 0x6FC79A,
                    warn: 0xE0B04C,
                    err: 0xF28B82,
                    rowsel: 0x66153F,
                    navsel: 0x7F1D4F,
                    btnbg: 0xFF77B4,
                    btnfg: 0x1E0410,
                    hover: 0x4D2235,
                },
            ),
            (
                ThemePreset::Cerise,
                false,
                PresetTokens {
                    bold: true,
                    bg: 0xFFF2F6,
                    side: 0xFFC7DC,
                    surface: 0xFFFAFC,
                    border: 0xEFACC6,
                    text: 0x250C17,
                    muted: 0x46393E,
                    accent: 0xB1086B,
                    accent_text: 0xB1086B,
                    progress: 0xB1086B,
                    ink: 0xFFF8FA,
                    ok: 0x1B7F46,
                    warn: 0x94600B,
                    err: 0xB42335,
                    rowsel: 0xFFD4E4,
                    navsel: 0xFEABCC,
                    btnbg: 0xB1086B,
                    btnfg: 0xFFF8FA,
                    hover: 0xFFE5EE,
                },
            ),
            (
                ThemePreset::Indigo,
                true,
                PresetTokens {
                    bold: true,
                    bg: 0x1B0548,
                    side: 0x250460,
                    surface: 0x24075B,
                    border: 0x4B1AAD,
                    text: 0xF3F2FB,
                    muted: 0xA9A9AE,
                    accent: 0x9B8BFC,
                    accent_text: 0x9B8BFC,
                    progress: 0x9B8BFC,
                    ink: 0x0E0922,
                    ok: 0x6FC79A,
                    warn: 0xE0B04C,
                    err: 0xF28B82,
                    rowsel: 0x310778,
                    navsel: 0x3D0794,
                    btnbg: 0x9B8BFC,
                    btnfg: 0x0E0922,
                    hover: 0x290A64,
                },
            ),
            (
                ThemePreset::Indigo,
                false,
                PresetTokens {
                    bold: true,
                    bg: 0xEBEAFE,
                    side: 0xA497FC,
                    surface: 0xF6F6FD,
                    border: 0x9280F5,
                    text: 0x151229,
                    muted: 0x232136,
                    accent: 0x41079D,
                    accent_text: 0x41079D,
                    progress: 0x41079D,
                    ink: 0xFAF9FF,
                    ok: 0x166A39,
                    warn: 0x94600B,
                    err: 0xB42335,
                    rowsel: 0xCBC7FD,
                    navsel: 0xA497FC,
                    btnbg: 0x41079D,
                    btnfg: 0xFAF9FF,
                    hover: 0xDDDCFC,
                },
            ),
        ];
        for (preset, dark, tokens) in want {
            assert_eq!(
                preset_tokens(preset, dark),
                Some(&tokens),
                "{preset:?} dark={dark}"
            );
        }
    }
}
