use std::io;
use std::process::{Command, Stdio};

use cssparser::{Parser, ParserInput, Token};

use super::{Source, local_sources};
use crate::palette::{
    COLOR_TOKENS, MODAL_BACKGROUND, MODAL_FOOTER_BACKGROUND, ThemeColors, is_rgb,
};

pub(crate) fn open_folder() -> io::Result<()> {
    let directory = crate::preferences::directory()?.join("themes");
    std::fs::create_dir_all(&directory)?;
    let mut child = Command::new("xdg-open")
        .arg(&directory)
        .env_remove("LD_PRELOAD")
        .stdin(Stdio::null())
        .spawn()
        .map_err(|error| io::Error::other(format!("Could not open the themes folder: {error}")))?;
    // Desktop launchers can wait for the file manager to close. Reap the
    // process away from GPUI's event thread so Settings remains responsive.
    std::thread::spawn(move || match child.wait() {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("Flarecord: opening the themes folder failed: {status}"),
        Err(error) => eprintln!("Flarecord: could not wait for the themes folder opener: {error}"),
    });
    Ok(())
}

pub(crate) fn sources() -> io::Result<Vec<Source>> {
    let mut result = vec![
        Source {
            id: "builtin/blue-hour".into(),
            name: "Blue Hour".into(),
            text: Ok(include_str!("../../addons/themes/blue-hour.theme.css").into()),
        },
        Source {
            id: "builtin/catppuccin-macchiato".into(),
            name: "Catppuccin Macchiato".into(),
            text: Ok(include_str!("../../addons/themes/catppuccin-macchiato.theme.css").into()),
        },
    ];
    result.extend(local_sources("themes", ".theme.css")?);
    Ok(result)
}

pub(crate) fn parse(text: &str) -> io::Result<ThemeColors> {
    let mut input = ParserInput::new(text);
    let mut css = Parser::new(&mut input);
    let mut colors: ThemeColors = [None; COLOR_TOKENS.len()];
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a :root block with supported Mana color tokens and #RRGGBB colors",
        )
    };
    css.expect_colon().map_err(|_| invalid())?;
    css.expect_ident_matching("root").map_err(|_| invalid())?;
    css.expect_curly_bracket_block().map_err(|_| invalid())?;
    css.parse_nested_block(|body| {
        while !body.is_exhausted() {
            let name = body.expect_ident_cloned()?;
            let index = COLOR_TOKENS
                .iter()
                .position(|token| name.strip_prefix("--") == Some(token));
            let Some(index) = index else {
                return Err(body.new_custom_error(()));
            };
            body.expect_colon()?;
            let value = body.next()?.clone();
            let (Token::IDHash(rgb) | Token::Hash(rgb)) = value else {
                return Err(body.new_custom_error(()));
            };
            if !is_rgb(rgb.as_bytes()) {
                return Err(body.new_custom_error(()));
            }
            colors[index] = Some(rgb.as_bytes().try_into().unwrap());
            if !body.is_exhausted() {
                body.expect_semicolon()?;
            }
        }
        Ok(())
    })
    .map_err(|_: cssparser::ParseError<'_, ()>| invalid())?;
    css.expect_exhausted().map_err(|_| invalid())?;
    if colors.iter().all(Option::is_none) {
        return Err(invalid());
    }
    let base = colors[..MODAL_BACKGROUND].iter().copied().flatten().next();
    colors[MODAL_BACKGROUND] = colors[MODAL_BACKGROUND].or(base);
    colors[MODAL_FOOTER_BACKGROUND] = colors[MODAL_FOOTER_BACKGROUND].or(colors[MODAL_BACKGROUND]);
    Ok(colors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_supported_colors_and_rejects_browser_css() {
        let theme = sources().unwrap().remove(0).text.unwrap();
        assert_eq!(parse(&theme).unwrap()[0], Some(*b"29384a"));
        assert_eq!(parse(&theme).unwrap()[MODAL_BACKGROUND], Some(*b"324459"));
        let base_only = parse(":root { --background-base-lower: #222f3e; }").unwrap();
        assert_eq!(base_only[MODAL_BACKGROUND], Some(*b"222f3e"));
        assert_eq!(base_only[MODAL_FOOTER_BACKGROUND], Some(*b"222f3e"));
        let custom =
            parse(":root { --background-base-low: #29384a; --modal-background: #35475d; }")
                .unwrap();
        assert_eq!(custom[MODAL_BACKGROUND], Some(*b"35475d"));
        assert_eq!(custom[MODAL_FOOTER_BACKGROUND], Some(*b"35475d"));
        assert!(parse(":root { --background-base-low: url(a); }").is_err());
        assert!(parse(".app { background: #ffffff; }").is_err());
        assert!(parse(":root { --unknown: #ffffff; }").is_err());
    }

    #[test]
    fn bundled_macchiato_changes_only_requested_rgb_and_blends_from_stock() {
        let source = sources()
            .unwrap()
            .into_iter()
            .find(|source| source.id == "builtin/catppuccin-macchiato")
            .unwrap();
        let colors = parse(&source.text.unwrap()).unwrap();
        assert_eq!(colors.iter().flatten().count(), 430);
        let index = |name| {
            COLOR_TOKENS
                .iter()
                .position(|token| *token == name)
                .unwrap()
        };
        assert_eq!(colors[index("text-default")], Some(*b"cad3f5"));
        assert_eq!(
            colors[index("control-primary-background-default")],
            Some(*b"c6a0f6")
        );
        assert_eq!(
            colors[index("control-primary-text-default")],
            Some(*b"24273a")
        );
        assert_eq!(colors[index("background-base-low")], Some(*b"24273a"));
        let appearances = ["dark", "light", "midnight", "darker"].map(|id| {
            let entries = COLOR_TOKENS
                .iter()
                .enumerate()
                .map(|(i, token)| {
                    // Different native opacities, including transparent colors.
                    format!("\"{token}\": \"#123456{:02x}\"", i % 256)
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("{{\"id\":\"{id}\",\"colors\":{{{entries}}}}}")
        });
        let original = format!("{{\"themes\":[{}]}}", appearances.join(",")).into_bytes();
        for blend in [false, true] {
            let mut bytes = original.clone();
            crate::palette::apply_colors(&mut bytes, colors, blend).unwrap();
            assert_eq!(bytes.len(), original.len());
            let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            for appearance in result["themes"].as_array().unwrap() {
                for (i, token) in COLOR_TOKENS.iter().enumerate() {
                    let expected = match colors[i] {
                        None => "123456".to_string(),
                        Some(rgb) if !blend => String::from_utf8(rgb.to_vec()).unwrap(),
                        Some(rgb) => [0x12u16, 0x34, 0x56]
                            .into_iter()
                            .zip(rgb.as_chunks::<2>().0)
                            .map(|(stock, hex)| {
                                format!(
                                    "{:02x}",
                                    (stock
                                        + u16::from_str_radix(
                                            std::str::from_utf8(hex).unwrap(),
                                            16
                                        )
                                        .unwrap())
                                    .div_ceil(2)
                                )
                            })
                            .collect::<String>(),
                    };
                    assert_eq!(
                        appearance["colors"][token],
                        format!("#{expected}{:02x}", i % 256)
                    );
                }
            }
        }
    }

    #[test]
    fn text_only_themes_leave_backgrounds_unchanged_and_reject_browser_rules() {
        let colors = parse(":root { --text-default: #cad3f5; }").unwrap();
        assert!(
            colors[..=MODAL_FOOTER_BACKGROUND]
                .iter()
                .all(Option::is_none)
        );
        assert_eq!(colors.iter().flatten().count(), 1);
        for text in [
            "@import url(https://example.com/theme.css);",
            ":root { --text-default: var(--ctp-text); }",
            ":root { --text-default: #cad3f580; }",
            ":root { --text-default: #cad3f5; } .app { color: red; }",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }
}
