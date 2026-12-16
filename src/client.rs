use std::fs::File;
use std::io;

use object::elf::{DT_NEEDED, PF_R, PT_LOAD, PT_PHDR};
use object::read::ReadCache;
use object::read::elf::{ElfFile64, FileHeader, ProgramHeader};
use object::{Architecture, LittleEndian, Object, ObjectKind, ObjectSection};
use serde::Deserialize;

use crate::palette::{BACKGROUND_TOKENS, recolor_palette};

const MANA_HEADER: &[u8] = b"{\n  \"name\": \"Mana\",\n  \"author\": \"Discord\",";
const MAX_RODATA: u64 = 256 * 1024 * 1024;
const MAX_PALETTE: usize = 1024 * 1024;
pub(crate) const FLARECORD_DEPENDENCY: &str = "$ORIGIN/.flarecord/libflarecord.so";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeBuild {
    V101321,
    V101652,
    Unknown,
}

impl NativeBuild {
    fn from_id(id: Option<&[u8]>) -> Self {
        match id {
            Some(
                b"\x26\xe9\xf2\x36\x45\x2a\x9e\x79\x54\xf2\x9f\xdb\x32\x6c\x02\xc4\xd2\x9a\xda\x31",
            ) => Self::V101321,
            Some(
                b"\xe1\xe9\x7e\x73\x3f\x12\x49\x61\x39\xc4\x53\xc9\x00\x37\x39\xaf\x10\xb7\xee\x64",
            ) => Self::V101652,
            _ => Self::Unknown,
        }
    }

    #[allow(dead_code, reason = "used by the preload library")]
    pub fn offset(self, old: usize, new: usize) -> usize {
        match self {
            Self::V101321 => old,
            Self::V101652 => new,
            Self::Unknown => unreachable!("an unverified build cannot use native offsets"),
        }
    }
}

pub(crate) struct Client {
    pub build: NativeBuild,
    pub installed: bool,
    #[allow(dead_code, reason = "used by the preload library")]
    pub phdr: usize,
    pub palette: io::Result<Palette>,
}

pub(crate) struct Palette {
    #[allow(dead_code, reason = "used by the launcher")]
    pub offset: u64,
    #[allow(dead_code, reason = "used by the preload library")]
    pub address: usize,
    pub bytes: Vec<u8>,
}

impl Client {
    pub fn read(file: &File) -> io::Result<Self> {
        let cache = ReadCache::new(file);
        let elf = ElfFile64::<LittleEndian, _>::parse(&cache).map_err(io::Error::other)?;
        if elf.architecture() != Architecture::X86_64 || elf.kind() != ObjectKind::Dynamic {
            return Err(io::Error::other(
                "expected a Linux x86-64 Phoenix executable",
            ));
        }
        let endian = elf.endian();
        let dynamic = elf
            .elf_section_table()
            .dynamic_table(endian, &cache)
            .map_err(io::Error::other)?;
        let mut installed = false;
        for entry in dynamic.iter().filter(|entry| entry.tag == DT_NEEDED) {
            if dynamic.string(entry).map_err(io::Error::other)? == FLARECORD_DEPENDENCY.as_bytes() {
                installed = true;
            }
        }
        let headers = elf.elf_program_headers();
        let phdr = headers
            .iter()
            .find(|header| {
                header.p_type(endian) == PT_PHDR
                    && header.p_offset(endian) == elf.elf_header().e_phoff(endian)
            })
            .ok_or_else(|| io::Error::other("missing Phoenix program header mapping"))?
            .p_vaddr(endian) as usize;
        let build = NativeBuild::from_id(elf.build_id().map_err(io::Error::other)?);
        let rodata = elf
            .section_by_name(".rodata")
            .filter(|section| section.size() <= MAX_RODATA)
            .ok_or_else(|| io::Error::other("missing or oversized Phoenix read-only section"))?;
        let (offset, size) = rodata
            .file_range()
            .ok_or_else(|| io::Error::other("Phoenix read-only section is missing on disk"))?;
        let address = rodata.address();
        let end = offset
            .checked_add(size)
            .ok_or_else(|| io::Error::other("invalid Phoenix read-only section range"))?;
        let readonly = headers.iter().any(|header| {
            let start = header.p_offset(endian);
            header.p_type(endian) == PT_LOAD
                && header.p_flags(endian) == PF_R
                && header.p_filesz(endian) <= header.p_memsz(endian)
                && start
                    .checked_add(header.p_filesz(endian))
                    .is_some_and(|limit| end <= limit)
                && offset
                    .checked_sub(start)
                    .and_then(|relative| header.p_vaddr(endian).checked_add(relative))
                    == Some(address)
        });
        if !readonly {
            return Err(io::Error::other("Phoenix resource does not map read-only"));
        }
        let bytes = rodata.data().map_err(io::Error::other)?;
        if build == NativeBuild::Unknown
            && memchr::memmem::find(bytes, b"discord-desktop-platform/src/").is_none()
        {
            return Err(io::Error::other("expected a Discord Phoenix executable"));
        }
        let palette = find_palette(bytes).and_then(|(start, bytes)| {
            Ok(Palette {
                offset: offset + start as u64,
                address: usize::try_from(
                    address
                        .checked_add(start as u64)
                        .ok_or_else(|| io::Error::other("invalid Phoenix palette address"))?,
                )
                .map_err(io::Error::other)?,
                bytes,
            })
        });
        Ok(Self {
            build,
            installed,
            phdr,
            palette,
        })
    }
}

#[derive(Deserialize)]
struct Mana<'a> {
    generated: &'a str,
    #[serde(borrow)]
    themes: Vec<Appearance<'a>>,
}

#[derive(Deserialize)]
struct Appearance<'a> {
    id: &'a str,
    #[serde(borrow)]
    colors: std::collections::BTreeMap<&'a str, &'a str>,
}

fn find_palette(rodata: &[u8]) -> io::Result<(usize, Vec<u8>)> {
    let mut hits = memchr::memmem::find_iter(rodata, MANA_HEADER);
    let start = hits
        .next()
        .ok_or_else(|| io::Error::other("could not find the embedded Mana palette"))?;
    if hits.next().is_some() {
        return Err(io::Error::other("multiple embedded Mana palette headers"));
    }
    let resource = &rodata[start..rodata.len().min(start.saturating_add(MAX_PALETTE))];
    let mut json = serde_json::Deserializer::from_slice(resource).into_iter::<Mana>();
    let mana = json
        .next()
        .ok_or_else(|| io::Error::other("missing embedded Mana JSON"))??;
    let mut ids: Vec<_> = mana.themes.iter().map(|theme| theme.id).collect();
    ids.sort_unstable();
    if mana.generated != "mana-gpui/tools/gen_tokens.py; do not edit"
        || ids != ["dark", "darker", "light", "midnight"]
        || mana.themes.iter().any(|theme| {
            BACKGROUND_TOKENS
                .iter()
                .any(|token| !theme.colors.contains_key(token))
        })
    {
        return Err(io::Error::other("unexpected Mana palette structure"));
    }
    let mut end = json.byte_offset();
    if resource.get(end) == Some(&b'\n') {
        end += 1;
    }
    let bytes = resource[..end].to_vec();
    // Validate the original token widths and values through the same edit path
    // used by launch and file mode before accepting the discovered resource.
    recolor_palette(&mut bytes.clone(), b"000000", true)?;
    // Background discovery remains strict even though theme edits preserve any alpha.
    if mana.themes.iter().any(|theme| {
        BACKGROUND_TOKENS
            .iter()
            .any(|token| !theme.colors[token].ends_with("ff"))
    }) {
        return Err(io::Error::other("unexpected Mana background alpha"));
    }
    Ok((start, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_one_complete_palette_independently_of_its_offset() {
        let colors = BACKGROUND_TOKENS
            .map(|token| format!("\"{token}\": \"#112233ff\""))
            .join(", ");
        let themes = ["dark", "darker", "light", "midnight"]
            .map(|id| format!("{{\"id\":\"{id}\",\"colors\":{{{colors}}}}}"))
            .join(", ");
        let header = std::str::from_utf8(MANA_HEADER).unwrap();
        let resource = format!(
            "{header}\n  \"generated\": \"mana-gpui/tools/gen_tokens.py; do not edit\",\n  \"themes\": [{themes}]\n}}\n"
        );
        let rodata = format!("prefix\0{resource}\0unrelated");
        let (offset, palette) = find_palette(rodata.as_bytes()).unwrap();
        assert_eq!(offset, 7);
        assert_eq!(palette, resource.as_bytes());
        assert!(find_palette(resource.repeat(2).as_bytes()).is_err());

        let invalid = resource.replacen("#112233ff", "#11223380", 1);
        assert!(find_palette(invalid.as_bytes()).is_err());
        let wrong_appearance = resource.replace("midnight", "unknown");
        assert!(find_palette(wrong_appearance.as_bytes()).is_err());
    }
}
