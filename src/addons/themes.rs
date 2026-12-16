use std::io;
use std::process::{Command, Stdio};

use cssparser::{Parser, ParserInput, Token};

use super::{Source, local_sources};
use crate::palette::{
    BACKGROUND_TOKENS, BackgroundColors, MODAL_BACKGROUND, MODAL_FOOTER_BACKGROUND, is_rgb,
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
    let mut result = vec![Source {
        id: "builtin/blue-hour".into(),
        name: "Blue Hour".into(),
        text: Ok(include_str!("../../addons/themes/blue-hour.theme.css").into()),
    }];
    result.extend(local_sources("themes", ".theme.css")?);
    Ok(result)
}

pub(crate) fn parse(text: &str) -> io::Result<BackgroundColors> {
    let mut input = ParserInput::new(text);
    let mut css = Parser::new(&mut input);
    let mut colors: BackgroundColors = [None; BACKGROUND_TOKENS.len()];
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a :root block with supported Mana background tokens and #RRGGBB colors",
        )
    };
    css.expect_colon().map_err(|_| invalid())?;
    css.expect_ident_matching("root").map_err(|_| invalid())?;
    css.expect_curly_bracket_block().map_err(|_| invalid())?;
    css.parse_nested_block(|body| {
        while !body.is_exhausted() {
            let name = body.expect_ident_cloned()?;
            let index = BACKGROUND_TOKENS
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
}
