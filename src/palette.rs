use std::io;

use serde::Deserialize;
use serde_json::value::RawValue;

#[derive(Deserialize)]
struct Resource<'a> {
    #[serde(borrow)]
    themes: Vec<ColorMaps<'a>>,
}

#[derive(Deserialize)]
struct ColorMaps<'a> {
    id: &'a str,
    #[serde(borrow)]
    colors: &'a RawValue,
    #[serde(borrow, default)]
    high_contrast: Option<&'a RawValue>,
}

pub const BACKGROUND_TOKENS: [&str; 5] = [
    "background-base-low",
    "background-base-lower",
    "background-base-lowest",
    "modal-background",
    "modal-footer-background",
];
pub const MODAL_BACKGROUND: usize = 3;
pub const MODAL_FOOTER_BACKGROUND: usize = 4;
pub const COLOR_TOKENS: [&str; 752] = include!("palette/tokens.rs");
pub type ThemeColors = [Option<[u8; 6]>; COLOR_TOKENS.len()];

pub fn is_rgb(color: &[u8]) -> bool {
    color.len() == 6 && color.iter().all(u8::is_ascii_hexdigit)
}

pub fn recolor_palette(palette: &mut [u8], rgb: &[u8], include_dialogs: bool) -> io::Result<()> {
    let rgb = rgb
        .try_into()
        .map_err(|_| io::Error::other("invalid background color"))?;
    let mut colors = [None; COLOR_TOKENS.len()];
    colors[..BACKGROUND_TOKENS.len()].fill(Some(rgb));
    if !include_dialogs {
        colors[MODAL_BACKGROUND] = None;
        colors[MODAL_FOOTER_BACKGROUND] = None;
    }
    apply_colors(palette, colors, false)
}

pub fn apply_colors(palette: &mut [u8], colors: ThemeColors, muted: bool) -> io::Result<()> {
    // Validate every requested edit before touching the palette. An incomplete
    // or changed resource must never leave a partially transformed buffer.
    let resource: Resource<'_> = serde_json::from_slice(palette)?;
    let mut ids: Vec<_> = resource.themes.iter().map(|theme| theme.id).collect();
    ids.sort_unstable();
    if ids != ["dark", "darker", "light", "midnight"] {
        return Err(io::Error::other("unexpected Mana appearances"));
    }
    let mut edits = Vec::new();
    for theme in &resource.themes {
        for (map, required) in
            std::iter::once((theme.colors, true)).chain(theme.high_contrast.map(|map| (map, false)))
        {
            let values: std::collections::BTreeMap<&str, &str> = serde_json::from_str(map.get())?;
            let bytes = map.get().as_bytes();
            let origin = bytes.as_ptr().addr() - palette.as_ptr().addr();
            for (token, color) in COLOR_TOKENS.into_iter().zip(colors) {
                let Some(color) = color else { continue };
                if !is_rgb(&color) {
                    return Err(io::Error::other("invalid theme color"));
                }
                let key = format!("\"{token}\": \"#");
                let entries: Vec<_> = memchr::memmem::find_iter(bytes, key.as_bytes())
                    .map(|start| start + key.len())
                    .collect();
                let present = values.contains_key(token);
                if (required && !present) || entries.len() != usize::from(present) {
                    return Err(io::Error::other(format!(
                        "unexpected Mana entry for {token}"
                    )));
                }
                for start in entries {
                    bytes
                        .get(start..start + 9)
                        .filter(|rgba| {
                            rgba[..8].iter().all(u8::is_ascii_hexdigit) && rgba[8] == b'"'
                        })
                        .ok_or_else(|| {
                            io::Error::other(format!("invalid Mana color for {token}"))
                        })?;
                    edits.push((origin + start, color));
                }
            }
        }
    }
    for (start, color) in edits {
        // Override RGB only; retain the native opacity and resource length.
        let rgba = &mut palette[start..start + 6];
        if muted {
            for (original, theme) in rgba[..6]
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(color.as_chunks::<2>().0)
            {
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{COLOR_TOKENS, apply_colors, recolor_palette};

    const COLORS: &str = r##"{
        "background-base-low": "#36373eff",
        "background-base-lower": "#323339ff",
        "background-base-lowest": "#2c2d32ff",
        "text-default": "#36373eff"
    }"##;

    fn resource(colors: &str) -> String {
        let themes = ["dark", "light", "midnight", "darker"]
            .map(|id| format!("{{\"id\":\"{id}\",\"colors\":{colors}}}"));
        format!("{{\"themes\":[{}]}}", themes.join(","))
    }

    #[test]
    fn changes_only_the_three_background_entries_in_each_appearance() {
        let palette = resource(COLORS);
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
        let mut incomplete: serde_json::Value = serde_json::from_str(&resource(COLORS)).unwrap();
        incomplete["themes"].as_array_mut().unwrap().pop();
        let mut bytes = serde_json::to_vec(&incomplete).unwrap();
        assert!(recolor_palette(&mut bytes, b"28384a", false).is_err());
    }

    #[test]
    fn blends_only_the_tokens_the_theme_defines() {
        let mut themed = resource(COLORS).into_bytes();
        let mut colors = [None; COLOR_TOKENS.len()];
        colors[1] = Some(*b"122319");
        apply_colors(&mut themed, colors, true).unwrap();
        assert_eq!(
            themed,
            resource(&COLORS.replace("323339ff", "222b29ff")).as_bytes()
        );
    }

    #[test]
    fn recolors_native_dialog_surfaces_at_launch() {
        let modal = r##""modal-background": "#393a41ff",
"modal-footer-background": "#393a41ff""##;
        let mut themed = resource(&COLORS.replacen("{", &format!("{{{modal},"), 1)).into_bytes();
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

    #[test]
    fn token_registry_is_unique_and_preserves_legacy_indices() {
        assert_eq!(&COLOR_TOKENS[..5], &super::BACKGROUND_TOKENS);
        let unique: std::collections::BTreeSet<_> = COLOR_TOKENS.into_iter().collect();
        assert_eq!(unique.len(), COLOR_TOKENS.len());
    }

    #[test]
    fn rejects_missing_or_invalid_colors_without_partial_edits() {
        let mut colors = [None; COLOR_TOKENS.len()];
        colors[0] = Some(*b"24273a");
        colors[COLOR_TOKENS
            .iter()
            .position(|token| *token == "text-default")
            .unwrap()] = Some(*b"cad3f5");
        for original in [
            resource(COLORS).replace("text-default", "unrelated"),
            resource(COLORS).replacen("#36373eff", "#36373egf", 1),
        ] {
            let mut bytes = original.as_bytes().to_vec();
            assert!(apply_colors(&mut bytes, colors, false).is_err());
            assert_eq!(bytes, original.as_bytes());
        }
    }

    #[test]
    fn edits_normal_and_optional_contrast_maps_without_touching_metadata() {
        let token = COLOR_TOKENS
            .iter()
            .position(|token| *token == "text-default")
            .unwrap();
        let mut colors = [None; COLOR_TOKENS.len()];
        colors[token] = Some(*b"cad3f5");
        let themes = ["dark", "light", "midnight", "darker"].map(|id| {
            format!(r##"{{"id":"{id}","colors":{{"text-default": "#12345680"}},"high_contrast":{{"text-default": "#abcdefa0","border-focus": "#112233ff"}}}}"##)
        });
        let original = format!(
            r##"{{"metadata":{{"text-default": "#765432ff"}},"themes":[{}]}}"##,
            themes.join(",")
        );
        let mut bytes = original.as_bytes().to_vec();
        apply_colors(&mut bytes, colors, false).unwrap();
        let expected = original
            .replace("#12345680", "#cad3f580")
            .replace("#abcdefa0", "#cad3f5a0");
        assert_eq!(bytes, expected.as_bytes());
        let mut blended = original.as_bytes().to_vec();
        apply_colors(&mut blended, colors, true).unwrap();
        let blended: serde_json::Value = serde_json::from_slice(&blended).unwrap();
        for theme in blended["themes"].as_array().unwrap() {
            assert_eq!(theme["colors"]["text-default"], "#6e84a680");
            assert_eq!(theme["high_contrast"]["text-default"], "#bbd0f2a0");
        }
    }
}
