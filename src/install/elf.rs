use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

use object::elf::{
    DT_NEEDED, DT_NULL, DT_STRSZ, DT_STRTAB, Dyn64, PF_R, PF_W, PT_DYNAMIC, PT_LOAD, PT_PHDR,
    ProgramHeader64, SHT_DYNAMIC, SHT_STRTAB, SectionHeader64,
};
use object::pod::{bytes_of, bytes_of_slice};
use object::read::ReadCache;
use object::read::elf::{ElfFile64, ProgramHeader};
use object::{LittleEndian, Object, ObjectSection, U32, U64};

use crate::client::FLARECORD_DEPENDENCY;

const PAGE: u64 = 4096;
const ADDRESS_LIMIT: u64 = 1 << 47;
const MAX_STRINGS: u64 = 1024 * 1024;

pub(super) fn add_dependency(file: &File) -> io::Result<()> {
    let cache = ReadCache::new(file);
    let elf = ElfFile64::<LittleEndian, _>::parse(&cache).map_err(io::Error::other)?;
    let endian = elf.endian();
    let mut header = *elf.elf_header();
    let mut programs = elf.elf_program_headers().to_vec();
    // Only the small, conventional header tables of the supported PIEs are
    // handled here. Linux also bounds the program header array to one page.
    if programs.len() as u64 != u64::from(header.e_phnum.get(endian))
        || (programs.len() + 1) * size_of::<ProgramHeader64<LittleEndian>>() > PAGE as usize
    {
        return Err(layout_error());
    }
    let program_table = unique_index(&programs, |entry| entry.p_type.get(endian) == PT_PHDR)?;
    let dynamic_table = unique_index(&programs, |entry| entry.p_type.get(endian) == PT_DYNAMIC)?;
    let virtual_end = programs
        .iter()
        .filter(|entry| entry.p_type.get(endian) == PT_LOAD)
        .try_fold(0, |highest, entry| {
            entry
                .p_vaddr
                .get(endian)
                .checked_add(entry.p_memsz.get(endian))
                .filter(|end| *end < ADDRESS_LIMIT)
                .map(|end| highest.max(end))
                .ok_or_else(layout_error)
        })?;
    let file_size = file.metadata()?.len();
    if virtual_end == 0 || file_size >= ADDRESS_LIMIT {
        return Err(layout_error());
    }

    let strings = elf.section_by_name(".dynstr").ok_or_else(layout_error)?;
    let dynamic = elf.section_by_name(".dynamic").ok_or_else(layout_error)?;
    let mut string_header = *strings.elf_section_header();
    let mut dynamic_header = *dynamic.elf_section_header();
    let original_dynamic = &programs[dynamic_table];
    if string_header.sh_type.get(endian) != SHT_STRTAB
        || strings.size() > MAX_STRINGS
        || dynamic_header.sh_type.get(endian) != SHT_DYNAMIC
        || dynamic_header.sh_link.get(endian) as usize != strings.index().0
        || dynamic.file_range() != Some(original_dynamic.file_range(endian))
        || dynamic.address() != original_dynamic.p_vaddr.get(endian)
        || dynamic.size() > PAGE
    {
        return Err(layout_error());
    }

    let mut entries = original_dynamic
        .dynamic(endian, &cache)
        .map_err(io::Error::other)?
        .ok_or_else(layout_error)?
        .to_vec();
    let terminator = entries
        .iter()
        .position(|entry| entry.d_tag.get(endian) == DT_NULL)
        .ok_or_else(layout_error)?;
    entries.truncate(terminator + 1);
    let string_address = unique_index(&entries, |entry| entry.d_tag.get(endian) == DT_STRTAB)?;
    let string_size = unique_index(&entries, |entry| entry.d_tag.get(endian) == DT_STRSZ)?;
    if entries[string_address].d_val.get(endian) != strings.address()
        || entries[string_size].d_val.get(endian) != strings.size()
    {
        return Err(layout_error());
    }
    let original_strings = strings.data().map_err(io::Error::other)?;
    if original_strings.last() != Some(&0) {
        return Err(layout_error());
    }

    // Append a mapped copy of the loader tables. Existing load ranges, symbol
    // string offsets, relocations, and every native code address stay fixed.
    let offset = file_size.next_multiple_of(PAGE);
    let address = virtual_end.next_multiple_of(PAGE);
    let program_size = ((programs.len() + 1) * size_of::<ProgramHeader64<LittleEndian>>()) as u64;
    let dynamic_size = ((entries.len() + 1) * size_of::<Dyn64<LittleEndian>>()) as u64;
    let strings_start = program_size + dynamic_size;
    let strings_size = strings.size() + FLARECORD_DEPENDENCY.len() as u64 + 1;
    let segment_size = strings_start + strings_size;
    if address + segment_size > ADDRESS_LIMIT {
        return Err(layout_error());
    }

    entries[string_address]
        .d_val
        .set(endian, address + strings_start);
    entries[string_size].d_val.set(endian, strings_size);
    entries.insert(
        0,
        Dyn64 {
            d_tag: object::I64::new(endian, DT_NEEDED),
            d_val: U64::new(endian, strings.size()),
        },
    );
    let load = ProgramHeader64 {
        p_type: U32::new(endian, PT_LOAD),
        p_flags: U32::new(endian, PF_R | PF_W),
        p_offset: U64::new(endian, offset),
        p_vaddr: U64::new(endian, address),
        p_paddr: U64::new(endian, address),
        p_filesz: U64::new(endian, segment_size),
        p_memsz: U64::new(endian, segment_size),
        p_align: U64::new(endian, PAGE),
    };
    for (index, start, size) in [
        (program_table, 0, program_size),
        (dynamic_table, program_size, dynamic_size),
    ] {
        let entry = &mut programs[index];
        entry.p_offset.set(endian, offset + start);
        entry.p_vaddr.set(endian, address + start);
        entry.p_paddr.set(endian, address + start);
        entry.p_filesz.set(endian, size);
        entry.p_memsz.set(endian, size);
    }
    programs.push(load);
    header.e_phoff.set(endian, offset);
    header.e_phnum.set(endian, programs.len() as u16);

    file.write_all_at(bytes_of_slice(&programs), offset)?;
    file.write_all_at(bytes_of_slice(&entries), offset + program_size)?;
    file.write_all_at(original_strings, offset + strings_start)?;
    file.write_all_at(
        FLARECORD_DEPENDENCY.as_bytes(),
        offset + strings_start + strings.size(),
    )?;
    file.write_all_at(&[0], offset + segment_size - 1)?;

    let section_table = header.e_shoff.get(endian);
    for (section, entry, start, size) in [
        (dynamic, &mut dynamic_header, program_size, dynamic_size),
        (strings, &mut string_header, strings_start, strings_size),
    ] {
        entry.sh_offset.set(endian, offset + start);
        entry.sh_addr.set(endian, address + start);
        entry.sh_size.set(endian, size);
        let position =
            section_table + (section.index().0 * size_of::<SectionHeader64<LittleEndian>>()) as u64;
        file.write_all_at(bytes_of(entry), position)?;
    }
    file.write_all_at(bytes_of(&header), 0)
}

fn unique_index<T>(entries: &[T], mut matches: impl FnMut(&T) -> bool) -> io::Result<usize> {
    let mut matches = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| matches(entry).then_some(index));
    let index = matches.next().ok_or_else(layout_error)?;
    if matches.next().is_some() {
        return Err(layout_error());
    }
    Ok(index)
}

fn layout_error() -> io::Error {
    io::Error::other("unexpected Phoenix ELF loader table layout")
}
