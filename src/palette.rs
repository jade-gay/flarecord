use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

// Discord Phoenix 2.0.101321 for Linux x86-64. The GNU build ID and the
// embedded Mana JSON are both in the read-only part of this ELF.
const BUILD_ID_OFFSET: u64 = 0x32c;
const BUILD_ID: [u8; 20] = [
    0x26, 0xe9, 0xf2, 0x36, 0x45, 0x2a, 0x9e, 0x79, 0x54, 0xf2, 0x9f, 0xdb, 0x32, 0x6c, 0x02, 0xc4,
    0xd2, 0x9a, 0xda, 0x31,
];
pub const PALETTE_OFFSET: u64 = 0x5c7922d;
pub const PALETTE_SIZE: usize = 0x3693e;
pub const BACKGROUND_TOKENS: [&str; 5] = [
    "background-base-low",
    "background-base-lower",
    "background-base-lowest",
    "modal-background",
    "modal-footer-background",
];
pub const MODAL_BACKGROUND: usize = 3;
pub const MODAL_FOOTER_BACKGROUND: usize = 4;
pub type BackgroundColors = [Option<[u8; 6]>; BACKGROUND_TOKENS.len()];

pub fn is_rgb(color: &[u8]) -> bool {
    color.len() == 6 && color.iter().all(u8::is_ascii_hexdigit)
}

pub fn recolor_palette(palette: &mut [u8], rgb: &[u8], include_dialogs: bool) -> io::Result<()> {
    let rgb = rgb
        .try_into()
        .map_err(|_| io::Error::other("invalid background color"))?;
    let mut colors = [Some(rgb); BACKGROUND_TOKENS.len()];
    if !include_dialogs {
        colors[MODAL_BACKGROUND] = None;
        colors[MODAL_FOOTER_BACKGROUND] = None;
    }
    apply_colors(palette, colors, false)
}

pub fn apply_colors(palette: &mut [u8], colors: BackgroundColors, muted: bool) -> io::Result<()> {
    for (token, color) in BACKGROUND_TOKENS.into_iter().zip(colors) {
        let Some(color) = color else { continue };
        let entry = format!("\"{token}\": \"#");
        let key = entry.as_bytes();
        let entries: Vec<_> = palette
            .windows(key.len())
            .enumerate()
            .filter_map(|(start, window)| (window == key).then_some(start + key.len()))
            .collect();
        // The JSON has an entry for each stock appearance (Dark, Light,
        // Midnight, Darker). Keep each entry's alpha and the JSON size.
        if entries.len() != 4 {
            return Err(io::Error::other("unexpected Mana palette structure"));
        }
        for start in entries {
            let rgba = palette
                .get_mut(start..start + 9)
                .filter(|rgba| is_rgb(&rgba[..6]) && &rgba[6..] == b"ff\"")
                .ok_or_else(|| io::Error::other("unexpected Mana background color"))?;
            if muted {
                for (original, theme) in rgba[..6].chunks_exact_mut(2).zip(color.chunks_exact(2)) {
                    let decode = |hex: &[u8]| {
                        u16::from_str_radix(std::str::from_utf8(hex).unwrap(), 16).unwrap()
                    };
                    let channel = (decode(original) + decode(theme)).div_ceil(2);
                    original.copy_from_slice(format!("{channel:02x}").as_bytes());
                }
            } else {
                rgba[..6].copy_from_slice(&color);
            }
        }
    }
    Ok(())
}

pub fn read_palette(file: &File) -> io::Result<Vec<u8>> {
    let mut elf = [0; 4];
    file.read_exact_at(&mut elf, 0)?;
    let mut build_id = [0; BUILD_ID.len()];
    file.read_exact_at(&mut build_id, BUILD_ID_OFFSET)?;
    if &elf != b"\x7fELF" || build_id != BUILD_ID {
        return Err(io::Error::other(
            "expected Discord Phoenix 2.0.101321 for Linux x86-64",
        ));
    }

    let mut palette = vec![0; PALETTE_SIZE];
    file.read_exact_at(&mut palette, PALETTE_OFFSET)?;
    if !palette.starts_with(b"{\n  \"name\": \"Mana\",") {
        return Err(io::Error::other("could not find the embedded Mana palette"));
    }
    Ok(palette)
}

#[cfg(test)]
mod tests {
    use super::{apply_colors, recolor_palette};

    const COLORS: &str = r##"{
        "background-base-low": "#36373eff",
        "background-base-lower": "#323339ff",
        "background-base-lowest": "#2c2d32ff",
        "text-default": "#36373eff"
    }"##;

    #[test]
    fn changes_only_the_three_background_entries_in_each_appearance() {
        let palette = COLORS.repeat(4);
        let mut themed = palette.as_bytes().to_vec();
        let expected = palette
            .replace(
                "background-base-low\": \"#36373eff",
                "background-base-low\": \"#28384aff",
            )
            .replace("323339ff", "28384aff")
            .replace("2c2d32ff", "28384aff");
        recolor_palette(&mut themed, b"28384a", false).unwrap();
        assert_eq!(themed, expected.as_bytes());
    }

    #[test]
    fn rejects_an_unexpected_appearance_count() {
        let mut incomplete = COLORS.repeat(3).into_bytes();
        assert!(recolor_palette(&mut incomplete, b"28384a", false).is_err());
    }

    #[test]
    fn blends_only_the_tokens_the_theme_defines() {
        let mut themed = COLORS.repeat(4).into_bytes();
        apply_colors(
            &mut themed,
            [None, Some(*b"122319"), None, None, None],
            true,
        )
        .unwrap();
        assert_eq!(
            themed,
            COLORS.replace("323339ff", "222b29ff").repeat(4).as_bytes()
        );
    }

    #[test]
    fn recolors_native_dialog_surfaces_at_launch() {
        let modal = r##""modal-background": "#393a41ff",
"modal-footer-background": "#393a41ff""##;
        let mut themed = format!("{COLORS}{modal}").repeat(4).into_bytes();
        recolor_palette(&mut themed, b"28384a", true).unwrap();
        let themed = String::from_utf8(themed).unwrap();
        assert_eq!(
            themed
                .matches(r##""modal-background": "#28384aff""##)
                .count(),
            4
        );
        assert_eq!(
            themed
                .matches(r##""modal-footer-background": "#28384aff""##)
                .count(),
            4
        );
    }
}
