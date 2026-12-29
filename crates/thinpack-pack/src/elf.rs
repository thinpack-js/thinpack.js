//! 64-bit ELF `.note.thinpack` (`SHT_NOTE`) payload reader and injector built on `object::elf`.
//!
//! Embedding the payload in a proper non-alloc `SHT_NOTE` section with a standard
//! `Elf64_Nhdr` (`NoteHeader32`) header keeps the payload intact across `strip`,
//! `strip --strip-all`, `strip --strip-unneeded`, and `eu-strip` (whereas EOF
//! overlays are truncated and non-alloc `SHT_PROGBITS` sections are dropped by
//! `eu-strip`).

use std::io::{self, Read, Seek, SeekFrom};

use object::Endianness;
use object::elf::{
    DataEncoding, ELFCLASS64, ELFDATA2LSB, ELFDATA2MSB, ELFMAG, FileHeader64, NoteHeader32,
    SHN_XINDEX, SHT_NOTE, SectionHeader64,
};
use object::pod::{from_bytes, slice_from_all_bytes};

#[cfg(feature = "encode")]
pub(crate) use encode::write_artifact_atomic;

use crate::{Error, PayloadLocation};

pub(crate) const ELF_PAYLOAD_SECTION: &str = ".note.thinpack";

const EHDR_SIZE: usize = size_of::<FileHeader64<Endianness>>();
const SHDR_SIZE: usize = size_of::<SectionHeader64<Endianness>>();
const NOTE_HDR_SIZE: usize = size_of::<NoteHeader32<Endianness>>();
const NOTE_NAME: &[u8; 12] = b"THINPACK\0\0\0\0";
const NOTE_NAME_LEN: u32 = 9; // "THINPACK\0"
const NOTE_HEADER_LEN: usize = NOTE_HDR_SIZE + NOTE_NAME.len();
const NOTE_TYPE: u32 = 0x5450_4b50; // "TPKP"
const MAX_SHSTRTAB_LEN: u64 = 16 * 1024 * 1024;
const MAX_SECTION_COUNT: u64 = 65_536;

const fn endian_from_ident(data: DataEncoding) -> Option<Endianness> {
    match data {
        ELFDATA2LSB => Some(Endianness::Little),
        ELFDATA2MSB => Some(Endianness::Big),
        _ => None,
    }
}

fn cstr_at(table: &[u8], offset: usize) -> Option<&str> {
    let tail = table.get(offset..)?;
    let end = tail.iter().position(|&byte| byte == 0)?;
    std::str::from_utf8(&tail[..end]).ok()
}

struct ParsedSections {
    #[cfg_attr(not(feature = "encode"), allow(dead_code))]
    ehdr: FileHeader64<Endianness>,
    endian: Endianness,
    #[cfg_attr(not(feature = "encode"), allow(dead_code))]
    shoff: u64,
    #[cfg_attr(not(feature = "encode"), allow(dead_code))]
    shstrndx: usize,
    shdrs: Vec<SectionHeader64<Endianness>>,
    shstrtab: Vec<u8>,
}

fn read_shstrtab(
    file: &mut (impl Read + Seek),
    file_len: u64,
    endian: Endianness,
    shdrs: &[SectionHeader64<Endianness>],
    shstrndx: usize,
    io_error: impl Fn(&io::Error) -> Error,
) -> Result<Vec<u8>, Error> {
    if shstrndx == 0 {
        return Ok(Vec::new());
    }
    let sh = shdrs
        .get(shstrndx)
        .ok_or_else(|| Error::Invalid("ELF shstrndx out of range".to_owned()))?;
    let str_off = sh.sh_offset.get(endian);
    let str_size = sh.sh_size.get(endian);
    let str_end = str_off
        .checked_add(str_size)
        .ok_or_else(|| Error::Invalid("ELF .shstrtab overflow".to_owned()))?;
    if str_end > file_len || str_size > MAX_SHSTRTAB_LEN {
        return Err(Error::Invalid("invalid ELF .shstrtab bounds".to_owned()));
    }
    let str_len = usize::try_from(str_size)
        .map_err(|_| Error::Invalid("ELF .shstrtab too large".to_owned()))?;
    let mut buf = vec![0u8; str_len];
    file.seek(SeekFrom::Start(str_off))
        .and_then(|_| file.read_exact(&mut buf))
        .map_err(|error| io_error(&error))?;
    Ok(buf)
}

fn read_sections(
    file: &mut (impl Read + Seek),
    file_len: u64,
    io_error: impl Fn(&io::Error) -> Error,
) -> Result<Option<ParsedSections>, Error> {
    if file_len < EHDR_SIZE as u64 {
        return Ok(None);
    }
    let mut ehdr_bytes = [0u8; EHDR_SIZE];
    file.rewind()
        .and_then(|()| file.read_exact(&mut ehdr_bytes))
        .map_err(|error| io_error(&error))?;
    let (ehdr, _) = from_bytes::<FileHeader64<Endianness>>(&ehdr_bytes)
        .map_err(|()| Error::Invalid("invalid ELF header".to_owned()))?;
    if ehdr.e_ident.magic != ELFMAG || ehdr.e_ident.class != ELFCLASS64 {
        return Ok(None);
    }
    let Some(endian) = endian_from_ident(ehdr.e_ident.data) else {
        return Ok(None);
    };

    let shoff = ehdr.e_shoff.get(endian);
    let shentsize = usize::from(ehdr.e_shentsize.get(endian));
    let raw_shnum = ehdr.e_shnum.get(endian);
    let raw_shstrndx = ehdr.e_shstrndx.get(endian);
    if shoff == 0 || shentsize != SHDR_SIZE {
        return Ok(Some(ParsedSections {
            ehdr: *ehdr,
            endian,
            shoff: 0,
            shstrndx: 0,
            shdrs: Vec::new(),
            shstrtab: Vec::new(),
        }));
    }

    if shoff
        .checked_add(SHDR_SIZE as u64)
        .is_none_or(|end| end > file_len)
    {
        return Err(Error::Invalid(
            "ELF section header table exceeds file size".to_owned(),
        ));
    }
    let mut null_bytes = [0u8; SHDR_SIZE];
    file.seek(SeekFrom::Start(shoff))
        .and_then(|_| file.read_exact(&mut null_bytes))
        .map_err(|error| io_error(&error))?;
    let (null_shdr, _) = from_bytes::<SectionHeader64<Endianness>>(&null_bytes)
        .map_err(|()| Error::Invalid("invalid ELF null section header".to_owned()))?;

    let shnum_u64 = if raw_shnum == 0 {
        null_shdr.sh_size.get(endian)
    } else {
        u64::from(raw_shnum)
    };
    if shnum_u64 == 0 || shnum_u64 > MAX_SECTION_COUNT {
        return Err(Error::Invalid("invalid ELF section count".to_owned()));
    }
    let shstrndx_u64 = if raw_shstrndx == SHN_XINDEX {
        u64::from(null_shdr.sh_link.get(endian))
    } else {
        u64::from(raw_shstrndx.0)
    };

    let table_len = shnum_u64
        .checked_mul(SHDR_SIZE as u64)
        .ok_or_else(|| Error::Invalid("ELF section header table overflow".to_owned()))?;
    if shoff
        .checked_add(table_len)
        .is_none_or(|end| end > file_len)
    {
        return Err(Error::Invalid(
            "ELF section header table exceeds file size".to_owned(),
        ));
    }
    let table_bytes_len = usize::try_from(table_len)
        .map_err(|_| Error::Invalid("ELF section header table too large".to_owned()))?;
    let mut raw_shdrs = vec![0u8; table_bytes_len];
    file.seek(SeekFrom::Start(shoff))
        .and_then(|_| file.read_exact(&mut raw_shdrs))
        .map_err(|error| io_error(&error))?;
    let shdrs = slice_from_all_bytes::<SectionHeader64<Endianness>>(&raw_shdrs)
        .map_err(|()| Error::Invalid("invalid ELF section header table".to_owned()))?
        .to_vec();

    let shstrndx = usize::try_from(shstrndx_u64)
        .map_err(|_| Error::Invalid("ELF shstrndx overflow".to_owned()))?;
    let shstrtab = read_shstrtab(file, file_len, endian, &shdrs, shstrndx, io_error)?;

    Ok(Some(ParsedSections {
        ehdr: *ehdr,
        endian,
        shoff,
        shstrndx,
        shdrs,
        shstrtab,
    }))
}

/// Locates an embedded thinpack payload in a 64-bit ELF `.note.thinpack` section.
pub(crate) fn payload_location(
    file: &mut (impl Read + Seek),
    file_len: u64,
    io_error: impl Fn(&io::Error) -> Error,
) -> Result<Option<PayloadLocation>, Error> {
    let Some(parsed) = read_sections(file, file_len, &io_error)? else {
        return Ok(None);
    };
    if parsed.shdrs.is_empty() || parsed.shstrtab.is_empty() {
        return Ok(None);
    }

    for sh in &parsed.shdrs {
        let name_off = sh.sh_name.get(parsed.endian) as usize;
        if sh.sh_type.get(parsed.endian) != SHT_NOTE
            || cstr_at(&parsed.shstrtab, name_off) != Some(ELF_PAYLOAD_SECTION)
        {
            continue;
        }
        let sh_offset = sh.sh_offset.get(parsed.endian);
        let sh_size = sh.sh_size.get(parsed.endian);
        let sh_end = sh_offset
            .checked_add(sh_size)
            .ok_or_else(|| Error::Invalid("ELF payload section offset overflow".to_owned()))?;
        if sh_end > file_len || sh_size < NOTE_HEADER_LEN as u64 {
            return Err(Error::Invalid(
                "ELF .note.thinpack section is truncated".to_owned(),
            ));
        }

        let mut note_bytes = [0u8; NOTE_HEADER_LEN];
        file.seek(SeekFrom::Start(sh_offset))
            .and_then(|_| file.read_exact(&mut note_bytes))
            .map_err(|error| io_error(&error))?;
        let (note, name) = from_bytes::<NoteHeader32<Endianness>>(&note_bytes)
            .map_err(|()| Error::Invalid("invalid ELF note header".to_owned()))?;
        if note.n_namesz.get(parsed.endian) != NOTE_NAME_LEN
            || note.n_type.get(parsed.endian).0 != NOTE_TYPE
            || name != NOTE_NAME
        {
            return Err(Error::Invalid(
                "ELF .note.thinpack has an invalid note header".to_owned(),
            ));
        }
        let payload_len = u64::from(note.n_descsz.get(parsed.endian));
        let payload_end = (NOTE_HEADER_LEN as u64)
            .checked_add(payload_len)
            .ok_or_else(|| Error::Invalid("ELF payload size overflow".to_owned()))?;
        if payload_end > sh_size {
            return Err(Error::Invalid(
                "ELF .note.thinpack payload exceeds section size".to_owned(),
            ));
        }
        return Ok(Some(PayloadLocation {
            start: sh_offset + NOTE_HEADER_LEN as u64,
            len: payload_len,
        }));
    }
    Ok(None)
}

#[cfg(feature = "encode")]
mod encode {
    use std::fs::File;
    use std::io::{self, BufWriter, IoSlice, Read, Seek, SeekFrom, Write};
    use std::path::Path;

    use object::elf::{
        FileHeader64, NoteHeader32, NoteType, ProgramHeader64, SHF_ALLOC, SHN_LORESERVE,
        SHN_XINDEX, SHT_NOBITS, SHT_NOTE, SHT_STRTAB, SectionFlags, SectionHeader64, SectionType,
        SymbolSection,
    };
    use object::pod::{bytes_of, bytes_of_slice, slice_from_all_bytes};
    use object::{Endianness, U32, U64};

    use super::{
        EHDR_SIZE, ELF_PAYLOAD_SECTION, NOTE_HEADER_LEN, NOTE_NAME, NOTE_NAME_LEN, NOTE_TYPE,
        ParsedSections, SHDR_SIZE, cstr_at, read_sections,
    };
    use crate::{
        ArtifactSize, Error, PatchingReader, create_temp_output, find_packed_marker_offset,
        persist_temp_output, write_all_vectored,
    };

    const PHDR_SIZE: usize = size_of::<ProgramHeader64<Endianness>>();
    const COPY_BUF_LEN: usize = 64 * 1024;

    fn align_up(value: u64, align: u64) -> Result<u64, Error> {
        value
            .checked_add(align - 1)
            .map(|aligned| aligned & !(align - 1))
            .ok_or_else(|| Error::Invalid("ELF alignment overflow".to_owned()))
    }

    fn zero_shdr(endian: Endianness) -> SectionHeader64<Endianness> {
        SectionHeader64 {
            sh_name: U32::new(endian, 0),
            sh_type: U32::new(endian, SectionType(0)),
            sh_flags: U64::new(endian, SectionFlags(0)),
            sh_addr: U64::new(endian, 0),
            sh_offset: U64::new(endian, 0),
            sh_size: U64::new(endian, 0),
            sh_link: U32::new(endian, 0),
            sh_info: U32::new(endian, 0),
            sh_addralign: U64::new(endian, 0),
            sh_entsize: U64::new(endian, 0),
        }
    }

    fn max_program_header_end(
        file: &mut File,
        ehdr: &FileHeader64<Endianness>,
        endian: Endianness,
        file_len: u64,
    ) -> Result<u64, Error> {
        let phoff = ehdr.e_phoff.get(endian);
        let phentsize = usize::from(ehdr.e_phentsize.get(endian));
        let phnum = usize::from(ehdr.e_phnum.get(endian));
        if phoff == 0 || phnum == 0 {
            return Ok(EHDR_SIZE as u64);
        }
        if phentsize != PHDR_SIZE {
            return Err(Error::Invalid(
                "unsupported ELF program header entry size".to_owned(),
            ));
        }
        let table_len = (phnum as u64)
            .checked_mul(PHDR_SIZE as u64)
            .ok_or_else(|| Error::Invalid("ELF program header table overflow".to_owned()))?;
        let table_end = phoff
            .checked_add(table_len)
            .filter(|&end| end <= file_len)
            .ok_or_else(|| {
                Error::Invalid("ELF program header table exceeds file size".to_owned())
            })?;
        let mut raw_phdrs = vec![0u8; phnum * PHDR_SIZE];
        file.seek(SeekFrom::Start(phoff))
            .and_then(|_| file.read_exact(&mut raw_phdrs))
            .map_err(|error| Error::Invalid(format!("cannot read ELF program headers: {error}")))?;
        let phdrs = slice_from_all_bytes::<ProgramHeader64<Endianness>>(&raw_phdrs)
            .map_err(|()| Error::Invalid("invalid ELF program headers".to_owned()))?;
        let mut max_end = table_end.max(EHDR_SIZE as u64);
        for ph in phdrs {
            let filesz = ph.p_filesz.get(endian);
            if filesz > 0 {
                let end = ph
                    .p_offset
                    .get(endian)
                    .checked_add(filesz)
                    .ok_or_else(|| Error::Invalid("ELF segment offset overflow".to_owned()))?;
                max_end = max_end.max(end);
            }
        }
        Ok(max_end)
    }

    struct NoteLayout {
        prefix_len: u64,
        note_pad: usize,
        desc_pad: usize,
        shdr_pad: usize,
        note_hdr: NoteHeader32<Endianness>,
        total: u64,
    }

    fn reclaimable_prefix_len(
        parsed: &ParsedSections,
        file_len: u64,
        ph_max_end: u64,
        marker_offset: Option<u64>,
    ) -> Result<(u64, bool), Error> {
        let endian = parsed.endian;
        let mut preserved_end = ph_max_end;
        if let Some(marker) = marker_offset {
            preserved_end = preserved_end.max(marker.saturating_add(1));
        }

        let mut old_shstrtab_reclaimable = false;
        for (index, sh) in parsed.shdrs.iter().enumerate() {
            let sh_type = sh.sh_type.get(endian);
            let sh_flags = sh.sh_flags.get(endian);
            let sh_offset = sh.sh_offset.get(endian);
            let sh_size = sh.sh_size.get(endian);
            if index == parsed.shstrndx && parsed.shstrndx != 0 {
                old_shstrtab_reclaimable = sh_type == SHT_STRTAB && (sh_flags.0 & SHF_ALLOC.0) == 0;
                if !old_shstrtab_reclaimable && sh_type != SHT_NOBITS && sh_size > 0 {
                    preserved_end = preserved_end.max(sh_offset.saturating_add(sh_size));
                }
                continue;
            }
            if sh_type != SHT_NOBITS && sh_size > 0 {
                let end = sh_offset
                    .checked_add(sh_size)
                    .ok_or_else(|| Error::Invalid("ELF section offset overflow".to_owned()))?;
                preserved_end = preserved_end.max(end);
            }
        }

        let old_shdrs_reclaimable = parsed.shoff >= preserved_end;
        let old_strtab_after_preserved = parsed.shstrndx == 0
            || (old_shstrtab_reclaimable
                && parsed.shdrs[parsed.shstrndx].sh_offset.get(endian) >= preserved_end);
        let prefix_len = if old_shdrs_reclaimable && old_strtab_after_preserved {
            preserved_end.min(file_len)
        } else {
            file_len
        };
        Ok((prefix_len, old_shstrtab_reclaimable))
    }

    fn ensure_shstrtab_and_add_note_name(
        parsed: &mut ParsedSections,
        old_shstrtab_reclaimable: bool,
    ) -> Result<u32, Error> {
        let endian = parsed.endian;
        if parsed.shdrs.is_empty() {
            let mut strtab_sh = zero_shdr(endian);
            strtab_sh.sh_name.set(endian, 1);
            strtab_sh.sh_type.set(endian, SHT_STRTAB);
            strtab_sh.sh_addralign.set(endian, 1);
            parsed.shdrs = vec![zero_shdr(endian), strtab_sh];
            parsed.shstrndx = 1;
            parsed.shstrtab = b"\0.shstrtab\0".to_vec();
        } else if parsed.shstrndx == 0 || !old_shstrtab_reclaimable {
            let new_idx = parsed.shdrs.len();
            let mut new_strtab = if parsed.shstrtab.is_empty() {
                vec![0u8]
            } else {
                parsed.shstrtab.clone()
            };
            if new_strtab.last() != Some(&0) {
                new_strtab.push(0);
            }
            let strtab_name_off = u32::try_from(new_strtab.len())
                .map_err(|_| Error::Invalid("ELF .shstrtab too large".to_owned()))?;
            new_strtab.extend_from_slice(b".shstrtab\0");
            let mut strtab_sh = zero_shdr(endian);
            strtab_sh.sh_name.set(endian, strtab_name_off);
            strtab_sh.sh_type.set(endian, SHT_STRTAB);
            strtab_sh.sh_addralign.set(endian, 1);
            parsed.shdrs.push(strtab_sh);
            parsed.shstrndx = new_idx;
            parsed.shstrtab = new_strtab;
        }

        if parsed.shstrtab.is_empty() || parsed.shstrtab.last() != Some(&0) {
            parsed.shstrtab.push(0);
        }
        let note_name_off = u32::try_from(parsed.shstrtab.len())
            .map_err(|_| Error::Invalid("ELF .shstrtab too large".to_owned()))?;
        parsed
            .shstrtab
            .extend_from_slice(ELF_PAYLOAD_SECTION.as_bytes());
        parsed.shstrtab.push(0);
        Ok(note_name_off)
    }

    fn prepare_note_layout(
        parsed: &mut ParsedSections,
        prefix_len: u64,
        note_name_off: u32,
        payload_len: u64,
        payload_len_u32: u32,
    ) -> Result<NoteLayout, Error> {
        let endian = parsed.endian;
        let note_off = align_up(prefix_len, 4)?;
        let note_pad = usize::try_from(note_off - prefix_len).expect("alignment pad <= 3");
        let desc_pad = usize::try_from((4 - (payload_len % 4)) % 4).expect("alignment pad <= 3");
        let note_size = (NOTE_HEADER_LEN as u64)
            .checked_add(payload_len)
            .and_then(|size| size.checked_add(desc_pad as u64))
            .ok_or_else(|| Error::Invalid("ELF note section size overflow".to_owned()))?;

        let shstrtab_off = note_off
            .checked_add(note_size)
            .ok_or_else(|| Error::Invalid("ELF .shstrtab offset overflow".to_owned()))?;
        let shstrtab_size = parsed.shstrtab.len() as u64;
        let shdr_off = align_up(
            shstrtab_off
                .checked_add(shstrtab_size)
                .ok_or_else(|| Error::Invalid("ELF section header offset overflow".to_owned()))?,
            8,
        )?;
        let shdr_pad =
            usize::try_from(shdr_off - (shstrtab_off + shstrtab_size)).expect("alignment pad <= 7");

        let strtab_sh = &mut parsed.shdrs[parsed.shstrndx];
        strtab_sh.sh_offset.set(endian, shstrtab_off);
        strtab_sh.sh_size.set(endian, shstrtab_size);

        let mut note_sh = zero_shdr(endian);
        note_sh.sh_name.set(endian, note_name_off);
        note_sh.sh_type.set(endian, SHT_NOTE);
        note_sh.sh_offset.set(endian, note_off);
        note_sh.sh_size.set(endian, note_size);
        note_sh.sh_addralign.set(endian, 4);
        parsed.shdrs.push(note_sh);
        let new_shnum = parsed.shdrs.len();

        parsed.ehdr.e_shoff.set(endian, shdr_off);
        parsed.ehdr.e_shentsize.set(
            endian,
            u16::try_from(SHDR_SIZE).expect("SHDR_SIZE fits u16"),
        );
        if new_shnum >= usize::from(SHN_LORESERVE) {
            parsed.ehdr.e_shnum.set(endian, 0);
            parsed.shdrs[0].sh_size.set(endian, new_shnum as u64);
        } else {
            parsed.ehdr.e_shnum.set(
                endian,
                u16::try_from(new_shnum).expect("shnum < SHN_LORESERVE"),
            );
        }
        if parsed.shstrndx >= usize::from(SHN_LORESERVE) {
            parsed.ehdr.e_shstrndx.set(endian, SHN_XINDEX);
            parsed.shdrs[0].sh_link.set(
                endian,
                u32::try_from(parsed.shstrndx)
                    .map_err(|_| Error::Invalid("ELF shstrndx overflow".to_owned()))?,
            );
        } else {
            parsed.ehdr.e_shstrndx.set(
                endian,
                SymbolSection(u16::try_from(parsed.shstrndx).expect("shstrndx < SHN_LORESERVE")),
            );
        }

        let note_hdr = NoteHeader32 {
            n_namesz: U32::new(endian, NOTE_NAME_LEN),
            n_descsz: U32::new(endian, payload_len_u32),
            n_type: U32::new(endian, NoteType(NOTE_TYPE)),
        };

        let shdrs_byte_len = (parsed.shdrs.len() * SHDR_SIZE) as u64;
        let total = shdr_off
            .checked_add(shdrs_byte_len)
            .ok_or_else(|| Error::Invalid("artifact too large".to_owned()))?;
        Ok(NoteLayout {
            prefix_len,
            note_pad,
            desc_pad,
            shdr_pad,
            note_hdr,
            total,
        })
    }

    pub(crate) fn write_artifact_atomic(
        template_path: &Path,
        mut template_file: File,
        payload_slices: &[IoSlice<'_>],
        payload_len: u64,
        output_path: &Path,
    ) -> Result<ArtifactSize, Error> {
        let payload_len_u32 = u32::try_from(payload_len)
            .map_err(|_| Error::Invalid("ELF payload exceeds 4 GiB note limit".to_owned()))?;
        let file_len = template_file
            .metadata()
            .map_err(|error| Error::Invalid(format!("stat {}: {error}", template_path.display())))?
            .len();

        let io_err = |error: &io::Error| {
            Error::Invalid(format!("read {}: {error}", template_path.display()))
        };
        let mut parsed = read_sections(&mut template_file, file_len, io_err)?.ok_or_else(|| {
            Error::Invalid("template is not a supported 64-bit ELF binary".to_owned())
        })?;

        for sh in &parsed.shdrs {
            let name_off = sh.sh_name.get(parsed.endian) as usize;
            if cstr_at(&parsed.shstrtab, name_off) == Some(ELF_PAYLOAD_SECTION) {
                return Err(Error::Invalid(
                    "ELF template already contains a .note.thinpack section".to_owned(),
                ));
            }
        }

        let marker_offset = find_packed_marker_offset(&mut template_file, file_len)?;
        let ph_max_end =
            max_program_header_end(&mut template_file, &parsed.ehdr, parsed.endian, file_len)?;
        let (prefix_len, old_shstrtab_reclaimable) =
            reclaimable_prefix_len(&parsed, file_len, ph_max_end, marker_offset)?;
        let note_name_off =
            ensure_shstrtab_and_add_note_name(&mut parsed, old_shstrtab_reclaimable)?;
        let layout = prepare_note_layout(
            &mut parsed,
            prefix_len,
            note_name_off,
            payload_len,
            payload_len_u32,
        )?;

        let mut temp = create_temp_output(output_path)?;
        let write_err = |error: io::Error| {
            Error::Invalid(format!(
                "cannot write output {}: {error}",
                output_path.display()
            ))
        };
        {
            let mut writer = BufWriter::with_capacity(COPY_BUF_LEN, &mut temp);
            writer
                .write_all(bytes_of(&parsed.ehdr))
                .map_err(write_err)?;

            let remaining_prefix = layout
                .prefix_len
                .checked_sub(EHDR_SIZE as u64)
                .ok_or_else(|| Error::Invalid("ELF template is truncated".to_owned()))?;
            template_file
                .seek(SeekFrom::Start(EHDR_SIZE as u64))
                .map_err(write_err)?;
            let mut reader = PatchingReader::new(
                Read::by_ref(&mut template_file).take(remaining_prefix),
                EHDR_SIZE as u64,
                marker_offset,
            );
            let copied = io::copy(&mut reader, &mut writer).map_err(write_err)?;
            if copied != remaining_prefix {
                return Err(Error::Invalid(
                    "ELF template was truncated while reading".to_owned(),
                ));
            }

            let zeros = [0u8; 8];
            if layout.note_pad > 0 {
                writer
                    .write_all(&zeros[..layout.note_pad])
                    .map_err(write_err)?;
            }
            writer
                .write_all(bytes_of(&layout.note_hdr))
                .map_err(write_err)?;
            writer.write_all(NOTE_NAME).map_err(write_err)?;
            let mut slices = payload_slices.to_vec();
            write_all_vectored(&mut writer, &mut slices).map_err(write_err)?;
            if layout.desc_pad > 0 {
                writer
                    .write_all(&zeros[..layout.desc_pad])
                    .map_err(write_err)?;
            }
            writer.write_all(&parsed.shstrtab).map_err(write_err)?;
            if layout.shdr_pad > 0 {
                writer
                    .write_all(&zeros[..layout.shdr_pad])
                    .map_err(write_err)?;
            }
            writer
                .write_all(bytes_of_slice(&parsed.shdrs))
                .map_err(write_err)?;
            writer.flush().map_err(write_err)?;
        }
        drop(template_file);
        persist_temp_output(temp, output_path)?;

        Ok(ArtifactSize {
            payload: payload_len,
            total: layout.total,
        })
    }
}

#[cfg(all(test, feature = "encode"))]
mod tests {
    use std::fs::{self, File};
    use std::io::IoSlice;

    use object::write::Object;
    use object::{Architecture, BinaryFormat, Endianness, SectionKind};

    use super::*;
    use crate::{Backend, Compression, FileRecord, Manifest, Template, packed_marker_prefix};

    fn minimal_elf64(endian: Endianness, embed_marker_at_chunk_boundary: bool) -> Vec<u8> {
        let arch = match endian {
            Endianness::Little => Architecture::X86_64,
            Endianness::Big => Architecture::S390x,
        };
        let mut obj = Object::new(BinaryFormat::Elf, arch, endian);
        let section = obj.add_section(Vec::new(), b".data".to_vec(), SectionKind::Data);
        let data_len = if embed_marker_at_chunk_boundary {
            64 * 1024 + 64
        } else {
            128
        };
        let mut data = vec![0x90u8; data_len];
        let prefix = packed_marker_prefix();
        let marker_pos = if embed_marker_at_chunk_boundary {
            64 * 1024 - 16
        } else {
            16
        };
        data[marker_pos..marker_pos + prefix.len()].copy_from_slice(&prefix);
        data[marker_pos + prefix.len()] = 0;
        obj.append_section_data(section, &data, 16);
        obj.write().expect("build minimal ELF via object::write")
    }

    #[test]
    fn elf64_note_injection_roundtrips_le_be_and_patches_marker_across_chunk_boundary() {
        for (endian, boundary) in [
            (Endianness::Little, false),
            (Endianness::Big, false),
            (Endianness::Little, true),
        ] {
            let dir = tempfile::tempdir().expect("create temp dir");
            let template_path = dir.path().join("template");
            let output_path = dir.path().join("packed");
            fs::write(&template_path, minimal_elf64(endian, boundary)).expect("write template");

            let blob = b"console.log('elf note ok');\n";
            let manifest = Manifest {
                entry: "index.js".to_owned(),
                capabilities: vec!["console".to_owned()],
                conditions: Vec::new(),
                template: Template {
                    version: "0.0.0-test".to_owned(),
                    backend: Backend::QuickJs,
                    capabilities_hash: 42,
                },
                files: vec![FileRecord {
                    path: "index.js".to_owned(),
                    offset: 0,
                    length: u32::try_from(blob.len()).expect("len fits u32"),
                }],
                formats: Vec::new(),
                assets: Vec::new(),
                symlinks: Vec::new(),
                bytecode: Vec::new(),
                bytecode_cache: false,
            };

            let written = crate::write_artifact(
                &template_path,
                &manifest,
                blob,
                Compression::None,
                &output_path,
            )
            .expect("write ELF artifact");
            assert!(written.total > 0);

            let read_back = crate::read_from_executable(&output_path)
                .expect("read ELF artifact")
                .expect("payload present in .note.thinpack");
            assert_eq!(read_back.manifest.entry, "index.js");
            assert_eq!(
                read_back
                    .slice_of(&read_back.manifest.files[0])
                    .expect("read file slice")
                    .as_ref(),
                blob
            );

            // Verify packed-mode marker was flipped from 0 to 1 in output.
            let output_bytes = fs::read(&output_path).expect("read packed ELF");
            let prefix = packed_marker_prefix();
            let pos = memchr::memmem::find(&output_bytes, &prefix)
                .expect("packed marker exists in output");
            assert_eq!(output_bytes[pos + prefix.len()], 1);

            // Re-injecting into an already-packed ELF must be rejected.
            let second_out = dir.path().join("double-packed");
            let mut already_packed = File::open(&output_path).expect("open packed");
            let slices = [IoSlice::new(b"x")];
            assert!(
                encode::write_artifact_atomic(
                    &output_path,
                    already_packed,
                    &slices,
                    1,
                    &second_out
                )
                .is_err()
            );
            already_packed = File::open(&output_path).expect("reopen packed");
            let loc = payload_location(&mut already_packed, output_bytes.len() as u64, |e| {
                Error::Invalid(e.to_string())
            })
            .expect("locate note section")
            .expect("note section present");
            assert_eq!(loc.len, written.payload);
        }
    }
}
