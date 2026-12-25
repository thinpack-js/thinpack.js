#[cfg(feature = "encode")]
use std::fs::{self, File, OpenOptions};
#[cfg(feature = "encode")]
use std::io::SeekFrom;
use std::io::{self, Read, Seek};
#[cfg(feature = "encode")]
use std::io::{BufWriter, IoSlice, Write};
#[cfg(feature = "encode")]
use std::path::{Path, PathBuf};
#[cfg(feature = "encode")]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(feature = "encode")]
use sha2::{Digest as _, Sha256};

#[cfg(feature = "encode")]
use crate::ArtifactSize;
use crate::{
    Error, MACHO_INJECTED_SEGMENT, MACHO_PAYLOAD_SECTION, MACHO_PAYLOAD_SEGMENT, PayloadLocation,
};

pub(crate) const MH_MAGIC_64: u32 = 0xfeed_facf;

#[cfg(feature = "encode")]
const MH_EXECUTE: u32 = 0x2;

#[cfg(feature = "encode")]
const CPU_TYPE_X86_64: u32 = 0x0100_0007;
#[cfg(feature = "encode")]
const CPU_TYPE_ARM64: u32 = 0x0100_000c;

const MACH_HEADER_64_SIZE: usize = 32;
const LOAD_COMMAND_HEADER_SIZE: usize = 8;
const SEGMENT_COMMAND_64_SIZE: usize = 72;
const SECTION_64_SIZE: usize = 80;
const LC_SEGMENT_64: u32 = 0x19;

const SECTION_TYPE_MASK: u32 = 0x0000_00ff;
const S_ZEROFILL: u32 = 0x1;
const S_GB_ZEROFILL: u32 = 0xc;
const S_THREAD_LOCAL_ZEROFILL: u32 = 0x12;

#[cfg(feature = "encode")]
const LC_SYMTAB: u32 = 0x02;
#[cfg(feature = "encode")]
const LC_DYSYMTAB: u32 = 0x0b;
#[cfg(feature = "encode")]
const LC_CODE_SIGNATURE: u32 = 0x1d;
#[cfg(feature = "encode")]
const LC_SEGMENT_SPLIT_INFO: u32 = 0x1e;
#[cfg(feature = "encode")]
const LC_DYLD_INFO: u32 = 0x22;
#[cfg(feature = "encode")]
const LC_DYLD_INFO_ONLY: u32 = 0x8000_0022;
#[cfg(feature = "encode")]
const LC_FUNCTION_STARTS: u32 = 0x26;
#[cfg(feature = "encode")]
const LC_DATA_IN_CODE: u32 = 0x29;
#[cfg(feature = "encode")]
const LC_DYLIB_CODE_SIGN_DRS: u32 = 0x2b;
#[cfg(feature = "encode")]
const LC_LINKER_OPTIMIZATION_HINT: u32 = 0x2e;
#[cfg(feature = "encode")]
const LC_NOTE: u32 = 0x31;
#[cfg(feature = "encode")]
const LC_DYLD_EXPORTS_TRIE: u32 = 0x8000_0033;
#[cfg(feature = "encode")]
const LC_DYLD_CHAINED_FIXUPS: u32 = 0x8000_0034;
#[cfg(feature = "encode")]
const LC_ATOM_INFO: u32 = 0x36;

#[cfg(feature = "encode")]
const SYMTAB_COMMAND_SIZE: usize = 24;
#[cfg(feature = "encode")]
const DYSYMTAB_COMMAND_SIZE: usize = 80;
#[cfg(feature = "encode")]
const DYLD_INFO_COMMAND_SIZE: usize = 48;
#[cfg(feature = "encode")]
const LINKEDIT_DATA_COMMAND_SIZE: usize = 16;
#[cfg(feature = "encode")]
const NOTE_COMMAND_SIZE: usize = 40;

#[cfg(feature = "encode")]
const NLIST_64_SIZE: u64 = 16;
#[cfg(feature = "encode")]
const DYLIB_TOC_SIZE: u64 = 8;
#[cfg(feature = "encode")]
const DYLIB_MODULE_64_SIZE: u64 = 56;
#[cfg(feature = "encode")]
const DYLIB_REFERENCE_SIZE: u64 = 4;
#[cfg(feature = "encode")]
const INDIRECT_SYM_SIZE: u64 = 4;
#[cfg(feature = "encode")]
const RELOCATION_INFO_SIZE: u64 = 8;

#[cfg(feature = "encode")]
const VM_PROT_READ: u32 = 0x1;

#[cfg(feature = "encode")]
const PAGE_SIZE_X86_64: u64 = 0x1000;
#[cfg(feature = "encode")]
const PAGE_SIZE_ARM64: u64 = 0x4000;

#[cfg(feature = "encode")]
const CSMAGIC_EMBEDDED_SIGNATURE: u32 = 0xfade_0cc0;
#[cfg(feature = "encode")]
const CSMAGIC_CODEDIRECTORY: u32 = 0xfade_0c02;
#[cfg(feature = "encode")]
const CSSLOT_CODEDIRECTORY: u32 = 0;
#[cfg(feature = "encode")]
const CS_SUPPORTSEXECSEG: u32 = 0x0002_0400;
#[cfg(feature = "encode")]
const CS_ADHOC: u32 = 0x0000_0002;
#[cfg(feature = "encode")]
const CS_LINKER_SIGNED: u32 = 0x0002_0000;
#[cfg(feature = "encode")]
const CS_HASHTYPE_SHA256: u8 = 2;
#[cfg(feature = "encode")]
const CS_HASH_LEN_SHA256: usize = 32;
#[cfg(feature = "encode")]
const CS_PAGE_SHIFT: u8 = 12;
#[cfg(feature = "encode")]
const CS_PAGE_SIZE: usize = 1 << CS_PAGE_SHIFT;
#[cfg(feature = "encode")]
const CS_EXECSEG_MAIN_BINARY: u64 = 0x1;
#[cfg(feature = "encode")]
const CS_SUPERBLOB_HEADER_LEN: usize = 12;
#[cfg(feature = "encode")]
const CS_BLOB_INDEX_LEN: usize = 8;
#[cfg(feature = "encode")]
const CS_CODE_DIRECTORY_HEADER_LEN: usize = 88;
#[cfg(feature = "encode")]
const CS_SIGNATURE_ALIGN: u64 = 16;

#[cfg(feature = "encode")]
const THINPACK_SECTION_ALIGN_LOG2: u32 = 3; // 2^3 = 8 bytes
#[cfg(feature = "encode")]
const FALLBACK_IDENTIFIER: &str = "a.out";
#[cfg(feature = "encode")]
const COPY_BUF_LEN: usize = 64 * 1024;

#[cfg(feature = "encode")]
static NEXT_TEMP_SERIAL: AtomicU64 = AtomicU64::new(0);

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .expect("four bytes for u32"),
    )
}

fn read_u64_le(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .expect("eight bytes for u64"),
    )
}

#[cfg(feature = "encode")]
fn write_u32_le(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(feature = "encode")]
fn write_u64_le(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn macho_name(raw: &[u8]) -> Option<&str> {
    let end = raw.iter().position(|&byte| byte == 0).unwrap_or(raw.len());
    std::str::from_utf8(&raw[..end]).ok()
}

#[cfg(feature = "encode")]
fn encode_macho_name(name: &str) -> [u8; 16] {
    let mut encoded = [0u8; 16];
    let bytes = name.as_bytes();
    debug_assert!(bytes.len() <= encoded.len());
    encoded[..bytes.len()].copy_from_slice(bytes);
    encoded
}

const fn is_zerofill_section(flags: u32) -> bool {
    matches!(
        flags & SECTION_TYPE_MASK,
        S_ZEROFILL | S_GB_ZEROFILL | S_THREAD_LOCAL_ZEROFILL
    )
}

/// Locates an embedded thinpack payload section inside a 64-bit little-endian
/// Mach-O binary (`__THINPACK,__thinpack` or legacy `__DATA_CONST,__thinpack`).
///
/// Returns `Ok(None)` when the file does not start with `MH_MAGIC_64` or
/// contains no thinpack payload section.
pub(crate) fn payload_location(
    file: &mut (impl Read + Seek),
    file_len: u64,
    io_error: impl Fn(&io::Error) -> Error,
) -> Result<Option<PayloadLocation>, Error> {
    if file_len < MACH_HEADER_64_SIZE as u64 {
        return Ok(None);
    }
    let mut header = [0u8; MACH_HEADER_64_SIZE];
    file.rewind()
        .and_then(|()| file.read_exact(&mut header))
        .map_err(|error| io_error(&error))?;
    if read_u32_le(&header, 0) != MH_MAGIC_64 {
        return Ok(None);
    }

    let ncmds = read_u32_le(&header, 16) as usize;
    let sizeofcmds = read_u32_le(&header, 20) as usize;
    if (MACH_HEADER_64_SIZE as u64)
        .checked_add(sizeofcmds as u64)
        .is_none_or(|end| end > file_len)
    {
        return Err(Error::Invalid(
            "Mach-O load commands exceed the executable size".into(),
        ));
    }

    let mut cmd_bytes = vec![0u8; sizeofcmds];
    file.read_exact(&mut cmd_bytes)
        .map_err(|error| io_error(&error))?;

    let mut cursor = 0usize;
    let mut legacy_location = None;
    for _ in 0..ncmds {
        if cursor
            .checked_add(LOAD_COMMAND_HEADER_SIZE)
            .is_none_or(|end| end > cmd_bytes.len())
        {
            return Err(Error::Invalid("truncated Mach-O load command".into()));
        }
        let cmd = read_u32_le(&cmd_bytes, cursor);
        let cmdsize = read_u32_le(&cmd_bytes, cursor + 4) as usize;
        let cmd_end = cursor
            .checked_add(cmdsize)
            .filter(|&end| cmdsize >= LOAD_COMMAND_HEADER_SIZE && end <= cmd_bytes.len())
            .ok_or_else(|| Error::Invalid("invalid Mach-O load command size".into()))?;

        if cmd == LC_SEGMENT_64
            && let Some((is_dedicated, location)) =
                find_payload_section_in_segment(&cmd_bytes[cursor..cmd_end], file_len)?
        {
            if is_dedicated {
                return Ok(Some(location));
            }
            if legacy_location.is_none() {
                legacy_location = Some(location);
            }
        }
        cursor = cmd_end;
    }

    Ok(legacy_location)
}

fn find_payload_section_in_segment(
    segment: &[u8],
    file_len: u64,
) -> Result<Option<(bool, PayloadLocation)>, Error> {
    if segment.len() < SEGMENT_COMMAND_64_SIZE {
        return Err(Error::Invalid("truncated Mach-O LC_SEGMENT_64".into()));
    }
    let seg_fileoff = read_u64_le(segment, 40);
    let seg_filesize = read_u64_le(segment, 48);
    let nsects = read_u32_le(segment, 64) as usize;
    if nsects
        .checked_mul(SECTION_64_SIZE)
        .and_then(|len| SEGMENT_COMMAND_64_SIZE.checked_add(len))
        .is_none_or(|end| end > segment.len())
    {
        return Err(Error::Invalid(
            "Mach-O segment section count overflows command".into(),
        ));
    }
    let seg_file_end = seg_fileoff
        .checked_add(seg_filesize)
        .filter(|&end| end <= file_len)
        .ok_or_else(|| Error::Invalid("Mach-O segment exceeds the executable size".into()))?;

    let mut legacy = None;
    for index in 0..nsects {
        let base = SEGMENT_COMMAND_64_SIZE + index * SECTION_64_SIZE;
        let sect = &segment[base..base + SECTION_64_SIZE];
        let Some(sectname) = macho_name(&sect[0..16]) else {
            continue;
        };
        if sectname != MACHO_PAYLOAD_SECTION {
            continue;
        }
        let Some(segname) = macho_name(&sect[16..32]) else {
            continue;
        };
        let is_dedicated = if segname == MACHO_INJECTED_SEGMENT {
            true
        } else if segname == MACHO_PAYLOAD_SEGMENT {
            false
        } else {
            continue;
        };

        let location = validate_payload_section(sect, seg_fileoff, seg_file_end, file_len)?;
        if is_dedicated {
            return Ok(Some((true, location)));
        }
        if legacy.is_none() {
            legacy = Some((false, location));
        }
    }
    Ok(legacy)
}

fn validate_payload_section(
    sect: &[u8],
    seg_fileoff: u64,
    seg_file_end: u64,
    file_len: u64,
) -> Result<PayloadLocation, Error> {
    let size = read_u64_le(sect, 40);
    let offset = u64::from(read_u32_le(sect, 48));
    let align = read_u32_le(sect, 52);
    let flags = read_u32_le(sect, 64);

    if is_zerofill_section(flags) {
        return Err(Error::Invalid(
            "Mach-O payload section must not be zerofill".into(),
        ));
    }
    if offset
        .checked_add(size)
        .is_none_or(|end| offset < seg_fileoff || end > seg_file_end || end > file_len)
    {
        return Err(Error::Invalid(
            "Mach-O payload exceeds the executable size".into(),
        ));
    }
    if align > 30 {
        return Err(Error::Invalid(
            "Mach-O payload section alignment is invalid".into(),
        ));
    }
    if size > 0 && align > 0 {
        let align_bytes = 1u64 << align;
        if !offset.is_multiple_of(align_bytes) {
            return Err(Error::Invalid(format!(
                "Mach-O payload section offset {offset:#x} is not {align_bytes}-byte aligned"
            )));
        }
    }
    Ok(PayloadLocation {
        start: offset,
        len: size,
    })
}

#[cfg(feature = "encode")]
fn align_up(value: u64, align: u64) -> Result<u64, Error> {
    debug_assert!(align.is_power_of_two());
    let mask = align - 1;
    value
        .checked_add(mask)
        .map(|rounded| rounded & !mask)
        .ok_or_else(|| Error::Invalid("Mach-O offset alignment overflow".into()))
}

#[cfg(feature = "encode")]
fn checked_u32(value: u64, context: &str) -> Result<u32, Error> {
    u32::try_from(value)
        .map_err(|_| Error::Invalid(format!("Mach-O {context} exceeds 4 GiB limit")))
}

#[cfg(feature = "encode")]
fn normalize_identifier(identifier: &str) -> String {
    let cleaned: String = identifier.chars().filter(|&ch| ch != '\0').collect();
    if cleaned.is_empty() {
        FALLBACK_IDENTIFIER.to_owned()
    } else {
        cleaned
    }
}

#[cfg(feature = "encode")]
fn identifier_from_path(path: &Path) -> String {
    path.file_name().map_or_else(
        || FALLBACK_IDENTIFIER.to_owned(),
        |name| normalize_identifier(&name.to_string_lossy()),
    )
}

#[cfg(feature = "encode")]
#[derive(Debug)]
struct RawCommand {
    cmd: u32,
    bytes: Vec<u8>,
}

#[cfg(feature = "encode")]
#[derive(Debug, Clone, Copy)]
struct SegmentRange {
    vmaddr: u64,
    vmsize: u64,
    fileoff: u64,
    filesize: u64,
}

#[cfg(feature = "encode")]
#[derive(Debug)]
struct ParsedTemplate {
    header: [u8; MACH_HEADER_64_SIZE],
    filetype: u32,
    page_size: u64,
    text: SegmentRange,
    linkedit_cmd_index: usize,
    linkedit: SegmentRange,
    linkedit_data_end: u64,
    available_header_space: u64,
    commands: Vec<RawCommand>,
}

#[cfg(feature = "encode")]
#[derive(Debug)]
struct InjectionPlan {
    payload_len: u64,
    thinpack_seg_size: u64,
    delta: u64,
    new_linkedit_vmaddr: u64,
    new_linkedit_vmsize: u64,
    new_linkedit_fileoff: u64,
    new_linkedit_filesize: u64,
    stripped_linkedit_len: u64,
    sig_offset: u64,
    sig_pad: usize,
    sig_len: u32,
    code_dir_len: u32,
    hash_offset: u32,
    n_code_slots: u32,
    new_ncmds: u32,
    new_sizeofcmds: u32,
    total_len: u64,
    identifier: String,
}

#[cfg(feature = "encode")]
#[derive(Default)]
struct SegmentAccumulator {
    text: Option<SegmentRange>,
    linkedit: Option<(usize, SegmentRange)>,
    prior_segments: Vec<SegmentRange>,
    available_header_space: u64,
}

#[cfg(feature = "encode")]
impl SegmentAccumulator {
    fn record(&mut self, cmd_index: usize, raw: &[u8], file_len: u64) -> Result<(), Error> {
        let (segname, range, min_section_offset) = inspect_segment_command(raw, file_len)?;
        if let Some(offset) = min_section_offset {
            self.available_header_space = self.available_header_space.min(offset);
        }
        if range.fileoff > 0 && range.filesize > 0 {
            self.available_header_space = self.available_header_space.min(range.fileoff);
        }
        if segname == "__LINKEDIT" {
            if self.linkedit.is_some() {
                return Err(Error::Invalid(
                    "Mach-O template has duplicate __LINKEDIT segments".into(),
                ));
            }
            if read_u32_le(raw, 64) != 0 {
                return Err(Error::Invalid(
                    "Mach-O __LINKEDIT segment must not contain sections".into(),
                ));
            }
            self.linkedit = Some((cmd_index, range));
            return Ok(());
        }
        if self.linkedit.is_some() {
            return Err(Error::Invalid(
                "Mach-O __LINKEDIT must be the last segment".into(),
            ));
        }
        if segname == "__TEXT" {
            if self.text.is_some() {
                return Err(Error::Invalid(
                    "Mach-O template has duplicate __TEXT segments".into(),
                ));
            }
            if range.fileoff != 0 || range.filesize == 0 {
                return Err(Error::Invalid(
                    "Mach-O __TEXT segment must start at file offset 0".into(),
                ));
            }
            self.available_header_space = self.available_header_space.min(range.filesize);
            self.text = Some(range);
        }
        self.prior_segments.push(range);
        Ok(())
    }
}

#[cfg(feature = "encode")]
fn parse_template(file: &mut (impl Read + Seek), file_len: u64) -> Result<ParsedTemplate, Error> {
    if file_len < MACH_HEADER_64_SIZE as u64 {
        return Err(Error::Invalid("Mach-O template is truncated".into()));
    }
    let mut header = [0u8; MACH_HEADER_64_SIZE];
    file.rewind()
        .and_then(|()| file.read_exact(&mut header))
        .map_err(|error| Error::Invalid(format!("cannot read Mach-O header: {error}")))?;
    if read_u32_le(&header, 0) != MH_MAGIC_64 {
        return Err(Error::Invalid(
            "template is not a 64-bit little-endian Mach-O binary".into(),
        ));
    }

    let cputype = read_u32_le(&header, 4);
    let page_size = match cputype {
        CPU_TYPE_ARM64 => PAGE_SIZE_ARM64,
        CPU_TYPE_X86_64 => PAGE_SIZE_X86_64,
        other => {
            return Err(Error::Invalid(format!(
                "unsupported Mach-O CPU architecture {other:#x}"
            )));
        }
    };
    let filetype = read_u32_le(&header, 12);
    let ncmds = read_u32_le(&header, 16) as usize;
    let sizeofcmds = read_u32_le(&header, 20) as usize;
    if (MACH_HEADER_64_SIZE as u64)
        .checked_add(sizeofcmds as u64)
        .is_none_or(|end| end > file_len)
    {
        return Err(Error::Invalid(
            "Mach-O load commands exceed file size".into(),
        ));
    }

    let mut cmd_bytes = vec![0u8; sizeofcmds];
    file.read_exact(&mut cmd_bytes)
        .map_err(|error| Error::Invalid(format!("cannot read Mach-O load commands: {error}")))?;

    parse_load_commands(header, filetype, page_size, ncmds, &cmd_bytes, file_len)
}

#[cfg(feature = "encode")]
fn parse_load_commands(
    header: [u8; MACH_HEADER_64_SIZE],
    filetype: u32,
    page_size: u64,
    ncmds: usize,
    cmd_bytes: &[u8],
    file_len: u64,
) -> Result<ParsedTemplate, Error> {
    let mut cursor = 0usize;
    let mut commands = Vec::with_capacity(ncmds);
    let mut segments = SegmentAccumulator {
        available_header_space: file_len,
        ..SegmentAccumulator::default()
    };
    let mut old_code_sig: Option<(u32, u32)> = None;

    for _ in 0..ncmds {
        if cursor
            .checked_add(LOAD_COMMAND_HEADER_SIZE)
            .is_none_or(|end| end > cmd_bytes.len())
        {
            return Err(Error::Invalid("truncated Mach-O load command".into()));
        }
        let cmd = read_u32_le(cmd_bytes, cursor);
        let cmdsize = read_u32_le(cmd_bytes, cursor + 4) as usize;
        let cmd_end = cursor
            .checked_add(cmdsize)
            .filter(|&end| {
                cmdsize >= LOAD_COMMAND_HEADER_SIZE
                    && cmdsize.is_multiple_of(4)
                    && end <= cmd_bytes.len()
            })
            .ok_or_else(|| Error::Invalid("invalid Mach-O load command size".into()))?;
        let raw = &cmd_bytes[cursor..cmd_end];
        cursor = cmd_end;

        if cmd == LC_CODE_SIGNATURE {
            if cmdsize != LINKEDIT_DATA_COMMAND_SIZE {
                return Err(Error::Invalid("invalid LC_CODE_SIGNATURE size".into()));
            }
            if old_code_sig.is_some() {
                return Err(Error::Invalid(
                    "Mach-O template has duplicate LC_CODE_SIGNATURE commands".into(),
                ));
            }
            old_code_sig = Some((read_u32_le(raw, 8), read_u32_le(raw, 12)));
            continue;
        }
        if cmd == LC_SEGMENT_64 {
            segments.record(commands.len(), raw, file_len)?;
        }
        commands.push(RawCommand {
            cmd,
            bytes: raw.to_vec(),
        });
    }

    if cursor != cmd_bytes.len() {
        return Err(Error::Invalid(
            "Mach-O sizeofcmds does not match load command sizes".into(),
        ));
    }

    let text = segments
        .text
        .ok_or_else(|| Error::Invalid("Mach-O template has no __TEXT segment".into()))?;
    let (linkedit_cmd_index, linkedit) = segments
        .linkedit
        .ok_or_else(|| Error::Invalid("Mach-O template has no __LINKEDIT segment".into()))?;

    validate_segment_layout(linkedit, &segments.prior_segments, page_size)?;
    let linkedit_data_end = resolve_linkedit_data_end(linkedit, old_code_sig)?;
    validate_linkedit_commands(&commands, linkedit, linkedit_data_end)?;

    Ok(ParsedTemplate {
        header,
        filetype,
        page_size,
        text,
        linkedit_cmd_index,
        linkedit,
        linkedit_data_end,
        available_header_space: segments.available_header_space,
        commands,
    })
}

#[cfg(feature = "encode")]
fn inspect_segment_command(
    raw: &[u8],
    file_len: u64,
) -> Result<(&str, SegmentRange, Option<u64>), Error> {
    if raw.len() < SEGMENT_COMMAND_64_SIZE {
        return Err(Error::Invalid("truncated Mach-O LC_SEGMENT_64".into()));
    }
    let segname = macho_name(&raw[8..24])
        .ok_or_else(|| Error::Invalid("Mach-O segment name is not valid UTF-8".into()))?;
    if segname == MACHO_INJECTED_SEGMENT {
        return Err(Error::Invalid(
            "Mach-O template already contains a __THINPACK segment".into(),
        ));
    }
    let vmaddr = read_u64_le(raw, 24);
    let vmsize = read_u64_le(raw, 32);
    let fileoff = read_u64_le(raw, 40);
    let filesize = read_u64_le(raw, 48);
    let nsects = read_u32_le(raw, 64) as usize;

    let expected_len = nsects
        .checked_mul(SECTION_64_SIZE)
        .and_then(|len| SEGMENT_COMMAND_64_SIZE.checked_add(len))
        .ok_or_else(|| Error::Invalid("Mach-O segment section count overflow".into()))?;
    if expected_len != raw.len() {
        return Err(Error::Invalid(
            "Mach-O LC_SEGMENT_64 cmdsize does not match nsects".into(),
        ));
    }
    if fileoff
        .checked_add(filesize)
        .is_none_or(|end| end > file_len)
    {
        return Err(Error::Invalid("Mach-O segment exceeds file size".into()));
    }
    vmaddr
        .checked_add(vmsize)
        .ok_or_else(|| Error::Invalid("Mach-O segment virtual address overflow".into()))?;

    let mut min_section_offset: Option<u64> = None;
    for index in 0..nsects {
        let base = SEGMENT_COMMAND_64_SIZE + index * SECTION_64_SIZE;
        let sect = &raw[base..base + SECTION_64_SIZE];
        let sectname = macho_name(&sect[0..16]);
        let sect_segname = macho_name(&sect[16..32]);
        if sectname == Some(MACHO_PAYLOAD_SECTION)
            && matches!(
                sect_segname,
                Some(MACHO_INJECTED_SEGMENT | MACHO_PAYLOAD_SEGMENT)
            )
        {
            return Err(Error::Invalid(
                "Mach-O template already contains a __thinpack payload section".into(),
            ));
        }
        let size = read_u64_le(sect, 40);
        let offset = u64::from(read_u32_le(sect, 48));
        let flags = read_u32_le(sect, 64);
        if size > 0 && !is_zerofill_section(flags) {
            min_section_offset = Some(min_section_offset.map_or(offset, |min| min.min(offset)));
        }
    }

    Ok((
        segname,
        SegmentRange {
            vmaddr,
            vmsize,
            fileoff,
            filesize,
        },
        min_section_offset,
    ))
}

#[cfg(feature = "encode")]
fn validate_segment_layout(
    linkedit: SegmentRange,
    prior_segments: &[SegmentRange],
    page_size: u64,
) -> Result<(), Error> {
    if !linkedit.fileoff.is_multiple_of(page_size) {
        return Err(Error::Invalid(format!(
            "Mach-O __LINKEDIT fileoff {:#x} is not {page_size:#x}-byte aligned",
            linkedit.fileoff
        )));
    }
    if !linkedit.vmaddr.is_multiple_of(page_size) {
        return Err(Error::Invalid(format!(
            "Mach-O __LINKEDIT vmaddr {:#x} is not {page_size:#x}-byte aligned",
            linkedit.vmaddr
        )));
    }
    for segment in prior_segments {
        if segment.filesize > 0 && segment.fileoff + segment.filesize > linkedit.fileoff {
            return Err(Error::Invalid(
                "Mach-O segment overlaps __LINKEDIT file range".into(),
            ));
        }
        if segment.vmsize > 0 && segment.vmaddr + segment.vmsize > linkedit.vmaddr {
            return Err(Error::Invalid(
                "Mach-O segment overlaps __LINKEDIT virtual address range".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(feature = "encode")]
fn resolve_linkedit_data_end(
    linkedit: SegmentRange,
    old_code_sig: Option<(u32, u32)>,
) -> Result<u64, Error> {
    let linkedit_end = linkedit.fileoff + linkedit.filesize;
    let Some((sig_off, sig_size)) = old_code_sig else {
        return Ok(linkedit_end);
    };
    let sig_off = u64::from(sig_off);
    let sig_size = u64::from(sig_size);
    if sig_size == 0 && sig_off == 0 {
        return Ok(linkedit_end);
    }
    if sig_off
        .checked_add(sig_size)
        .is_none_or(|end| sig_off < linkedit.fileoff || end > linkedit_end)
    {
        return Err(Error::Invalid(
            "existing LC_CODE_SIGNATURE lies outside __LINKEDIT".into(),
        ));
    }
    Ok(sig_off)
}

#[cfg(feature = "encode")]
fn check_linkedit_range(
    off: u64,
    len: u64,
    linkedit_start: u64,
    linkedit_data_end: u64,
    label: &str,
) -> Result<(), Error> {
    if len == 0 {
        if off != 0 && (off < linkedit_start || off > linkedit_data_end) {
            return Err(Error::Invalid(format!(
                "Mach-O {label} offset {off:#x} lies outside __LINKEDIT"
            )));
        }
        return Ok(());
    }
    if off
        .checked_add(len)
        .is_none_or(|end| off < linkedit_start || end > linkedit_data_end)
    {
        return Err(Error::Invalid(format!(
            "Mach-O {label} range {off:#x}..+{len:#x} extends past stripped __LINKEDIT"
        )));
    }
    Ok(())
}

#[cfg(feature = "encode")]
fn validate_linkedit_commands(
    commands: &[RawCommand],
    linkedit: SegmentRange,
    linkedit_data_end: u64,
) -> Result<(), Error> {
    for command in commands {
        validate_linkedit_command(command, linkedit.fileoff, linkedit_data_end)?;
    }
    Ok(())
}

#[cfg(feature = "encode")]
fn check_u32_tables(
    raw: &[u8],
    tables: &[(usize, u64, &str)],
    start: u64,
    linkedit_data_end: u64,
) -> Result<(), Error> {
    for &(pos, entry_size, label) in tables {
        let off = u64::from(read_u32_le(raw, pos));
        let count = u64::from(read_u32_le(raw, pos + 4));
        check_linkedit_range(off, count * entry_size, start, linkedit_data_end, label)?;
    }
    Ok(())
}

#[cfg(feature = "encode")]
fn validate_linkedit_command(
    command: &RawCommand,
    start: u64,
    linkedit_data_end: u64,
) -> Result<(), Error> {
    let raw = &command.bytes;
    match command.cmd {
        LC_SYMTAB => {
            if raw.len() != SYMTAB_COMMAND_SIZE {
                return Err(Error::Invalid("invalid LC_SYMTAB size".into()));
            }
            check_u32_tables(
                raw,
                &[
                    (8, NLIST_64_SIZE, "LC_SYMTAB symtab"),
                    (16, 1, "LC_SYMTAB strtab"),
                ],
                start,
                linkedit_data_end,
            )?;
        }
        LC_DYSYMTAB => {
            if raw.len() != DYSYMTAB_COMMAND_SIZE {
                return Err(Error::Invalid("invalid LC_DYSYMTAB size".into()));
            }
            check_u32_tables(
                raw,
                &[
                    (32, DYLIB_TOC_SIZE, "LC_DYSYMTAB toc"),
                    (40, DYLIB_MODULE_64_SIZE, "LC_DYSYMTAB modtab"),
                    (48, DYLIB_REFERENCE_SIZE, "LC_DYSYMTAB extrefsym"),
                    (56, INDIRECT_SYM_SIZE, "LC_DYSYMTAB indirectsym"),
                    (64, RELOCATION_INFO_SIZE, "LC_DYSYMTAB extrel"),
                    (72, RELOCATION_INFO_SIZE, "LC_DYSYMTAB locrel"),
                ],
                start,
                linkedit_data_end,
            )?;
        }
        LC_DYLD_INFO | LC_DYLD_INFO_ONLY => {
            if raw.len() != DYLD_INFO_COMMAND_SIZE {
                return Err(Error::Invalid("invalid LC_DYLD_INFO size".into()));
            }
            check_u32_tables(
                raw,
                &[
                    (8, 1, "LC_DYLD_INFO rebase"),
                    (16, 1, "LC_DYLD_INFO bind"),
                    (24, 1, "LC_DYLD_INFO weak_bind"),
                    (32, 1, "LC_DYLD_INFO lazy_bind"),
                    (40, 1, "LC_DYLD_INFO export"),
                ],
                start,
                linkedit_data_end,
            )?;
        }
        LC_SEGMENT_SPLIT_INFO
        | LC_FUNCTION_STARTS
        | LC_DATA_IN_CODE
        | LC_DYLIB_CODE_SIGN_DRS
        | LC_LINKER_OPTIMIZATION_HINT
        | LC_DYLD_EXPORTS_TRIE
        | LC_DYLD_CHAINED_FIXUPS
        | LC_ATOM_INFO => {
            if raw.len() != LINKEDIT_DATA_COMMAND_SIZE {
                return Err(Error::Invalid(
                    "invalid Mach-O linkedit data command size".into(),
                ));
            }
            check_u32_tables(raw, &[(8, 1, "linkedit data")], start, linkedit_data_end)?;
        }
        LC_NOTE => {
            if raw.len() != NOTE_COMMAND_SIZE {
                return Err(Error::Invalid("invalid LC_NOTE size".into()));
            }
            let off = read_u64_le(raw, 24);
            if off >= start {
                check_linkedit_range(
                    off,
                    read_u64_le(raw, 32),
                    start,
                    linkedit_data_end,
                    "LC_NOTE",
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(feature = "encode")]
fn build_plan(
    parsed: &ParsedTemplate,
    payload_len: u64,
    identifier: &str,
) -> Result<InjectionPlan, Error> {
    let identifier = normalize_identifier(identifier);
    let thinpack_seg_size = align_up(payload_len.max(1), parsed.page_size)?;
    let delta = thinpack_seg_size;

    let new_linkedit_fileoff = parsed
        .linkedit
        .fileoff
        .checked_add(delta)
        .ok_or_else(|| Error::Invalid("Mach-O __LINKEDIT fileoff overflow".into()))?;
    let new_linkedit_vmaddr = parsed
        .linkedit
        .vmaddr
        .checked_add(thinpack_seg_size)
        .ok_or_else(|| Error::Invalid("Mach-O __LINKEDIT vmaddr overflow".into()))?;
    let stripped_linkedit_len = parsed.linkedit_data_end - parsed.linkedit.fileoff;
    let unaligned_sig_offset = new_linkedit_fileoff
        .checked_add(stripped_linkedit_len)
        .ok_or_else(|| Error::Invalid("Mach-O signature offset overflow".into()))?;
    let sig_offset = align_up(unaligned_sig_offset, CS_SIGNATURE_ALIGN)?;
    let sig_pad = usize::try_from(sig_offset - unaligned_sig_offset)
        .expect("16-byte alignment padding fits in usize");
    // Mach-O LC_CODE_SIGNATURE.dataoff and CodeDirectory.codeLimit are 32-bit.
    checked_u32(sig_offset, "code signature offset")?;
    checked_u32(parsed.linkedit.fileoff, "__THINPACK section offset")?;

    let n_code_slots_u64 = sig_offset.div_ceil(CS_PAGE_SIZE as u64);
    let n_code_slots = checked_u32(n_code_slots_u64, "code signature slot count")?;
    let ident_bytes_len = identifier
        .len()
        .checked_add(1)
        .ok_or_else(|| Error::Invalid("Mach-O code signature identifier too long".into()))?;
    let hash_offset_u64 = (CS_CODE_DIRECTORY_HEADER_LEN as u64)
        .checked_add(ident_bytes_len as u64)
        .ok_or_else(|| Error::Invalid("Mach-O code directory overflow".into()))?;
    let hash_offset = checked_u32(hash_offset_u64, "code directory hashOffset")?;
    let hashes_len = n_code_slots_u64
        .checked_mul(CS_HASH_LEN_SHA256 as u64)
        .ok_or_else(|| Error::Invalid("Mach-O code signature hashes overflow".into()))?;
    let code_dir_len_u64 = hash_offset_u64
        .checked_add(hashes_len)
        .ok_or_else(|| Error::Invalid("Mach-O code directory length overflow".into()))?;
    let code_dir_len = checked_u32(code_dir_len_u64, "code directory length")?;
    let superblob_prefix = (CS_SUPERBLOB_HEADER_LEN + CS_BLOB_INDEX_LEN) as u64;
    let sig_len_u64 = superblob_prefix
        .checked_add(code_dir_len_u64)
        .ok_or_else(|| Error::Invalid("Mach-O code signature length overflow".into()))?;
    let sig_len = checked_u32(sig_len_u64, "code signature length")?;

    let new_linkedit_filesize = stripped_linkedit_len
        .checked_add(sig_pad as u64)
        .and_then(|len| len.checked_add(sig_len_u64))
        .ok_or_else(|| Error::Invalid("Mach-O __LINKEDIT filesize overflow".into()))?;
    let new_linkedit_vmsize = align_up(new_linkedit_filesize.max(1), parsed.page_size)?;
    let total_len = sig_offset
        .checked_add(sig_len_u64)
        .ok_or_else(|| Error::Invalid("Mach-O output file size overflow".into()))?;

    let existing_cmds_size: usize = parsed.commands.iter().map(|cmd| cmd.bytes.len()).sum();
    let thinpack_cmd_size = SEGMENT_COMMAND_64_SIZE + SECTION_64_SIZE;
    let new_sizeofcmds_usize = existing_cmds_size
        .checked_add(thinpack_cmd_size)
        .and_then(|size| size.checked_add(LINKEDIT_DATA_COMMAND_SIZE))
        .ok_or_else(|| Error::Invalid("Mach-O sizeofcmds overflow".into()))?;
    let new_sizeofcmds = checked_u32(new_sizeofcmds_usize as u64, "sizeofcmds")?;
    let new_ncmds = checked_u32((parsed.commands.len() + 2) as u64, "ncmds")?;
    let new_header_end = (MACH_HEADER_64_SIZE as u64)
        .checked_add(u64::from(new_sizeofcmds))
        .ok_or_else(|| Error::Invalid("Mach-O header size overflow".into()))?;
    if new_header_end > parsed.available_header_space {
        return Err(Error::Invalid(format!(
            "Mach-O header has insufficient padding for __THINPACK segment \
             (need {new_header_end} bytes, first content starts at {}; relink template with -headerpad)",
            parsed.available_header_space
        )));
    }

    Ok(InjectionPlan {
        payload_len,
        thinpack_seg_size,
        delta,
        new_linkedit_vmaddr,
        new_linkedit_vmsize,
        new_linkedit_fileoff,
        new_linkedit_filesize,
        stripped_linkedit_len,
        sig_offset,
        sig_pad,
        sig_len,
        code_dir_len,
        hash_offset,
        n_code_slots,
        new_ncmds,
        new_sizeofcmds,
        total_len,
        identifier,
    })
}

#[cfg(feature = "encode")]
fn build_thinpack_segment_command(parsed: &ParsedTemplate, plan: &InjectionPlan) -> Vec<u8> {
    let cmdsize = SEGMENT_COMMAND_64_SIZE + SECTION_64_SIZE;
    let mut bytes = vec![0u8; cmdsize];

    // segment_command_64 (72 bytes)
    write_u32_le(&mut bytes, 0, LC_SEGMENT_64);
    write_u32_le(&mut bytes, 4, u32::try_from(cmdsize).expect("152 fits u32"));
    bytes[8..24].copy_from_slice(&encode_macho_name(MACHO_INJECTED_SEGMENT));
    write_u64_le(&mut bytes, 24, parsed.linkedit.vmaddr);
    write_u64_le(&mut bytes, 32, plan.thinpack_seg_size);
    write_u64_le(&mut bytes, 40, parsed.linkedit.fileoff);
    write_u64_le(&mut bytes, 48, plan.thinpack_seg_size);
    write_u32_le(&mut bytes, 56, VM_PROT_READ);
    write_u32_le(&mut bytes, 60, VM_PROT_READ);
    write_u32_le(&mut bytes, 64, 1); // nsects
    write_u32_le(&mut bytes, 68, 0); // flags

    // section_64 (80 bytes)
    let sect = &mut bytes[SEGMENT_COMMAND_64_SIZE..];
    sect[0..16].copy_from_slice(&encode_macho_name(MACHO_PAYLOAD_SECTION));
    sect[16..32].copy_from_slice(&encode_macho_name(MACHO_INJECTED_SEGMENT));
    write_u64_le(sect, 32, parsed.linkedit.vmaddr);
    write_u64_le(sect, 40, plan.payload_len);
    write_u32_le(
        sect,
        48,
        u32::try_from(parsed.linkedit.fileoff).expect("validated against u32"),
    );
    write_u32_le(sect, 52, THINPACK_SECTION_ALIGN_LOG2);
    // reloff, nreloc, flags (S_REGULAR = 0), reserved1..3 remain 0.

    bytes
}

#[cfg(feature = "encode")]
fn build_code_signature_command(plan: &InjectionPlan) -> [u8; LINKEDIT_DATA_COMMAND_SIZE] {
    let mut bytes = [0u8; LINKEDIT_DATA_COMMAND_SIZE];
    write_u32_le(&mut bytes, 0, LC_CODE_SIGNATURE);
    write_u32_le(
        &mut bytes,
        4,
        u32::try_from(LINKEDIT_DATA_COMMAND_SIZE).expect("16 fits u32"),
    );
    write_u32_le(
        &mut bytes,
        8,
        u32::try_from(plan.sig_offset).expect("validated against u32"),
    );
    write_u32_le(&mut bytes, 12, plan.sig_len);
    bytes
}

#[cfg(feature = "encode")]
fn shift_u32_offset(
    raw: &mut [u8],
    pos: usize,
    old_linkedit_start: u64,
    delta: u64,
    label: &str,
) -> Result<(), Error> {
    let old = u64::from(read_u32_le(raw, pos));
    if old != 0 && old >= old_linkedit_start {
        let shifted = old
            .checked_add(delta)
            .ok_or_else(|| Error::Invalid(format!("Mach-O {label} offset overflow")))?;
        write_u32_le(raw, pos, checked_u32(shifted, label)?);
    }
    Ok(())
}

#[cfg(feature = "encode")]
fn patch_command_for_shift(
    command: &RawCommand,
    is_linkedit: bool,
    parsed: &ParsedTemplate,
    plan: &InjectionPlan,
) -> Result<Vec<u8>, Error> {
    let mut bytes = command.bytes.clone();
    let old_start = parsed.linkedit.fileoff;
    let delta = plan.delta;

    if is_linkedit {
        write_u64_le(&mut bytes, 24, plan.new_linkedit_vmaddr);
        write_u64_le(&mut bytes, 32, plan.new_linkedit_vmsize);
        write_u64_le(&mut bytes, 40, plan.new_linkedit_fileoff);
        write_u64_le(&mut bytes, 48, plan.new_linkedit_filesize);
        return Ok(bytes);
    }

    match command.cmd {
        LC_SYMTAB => {
            shift_u32_offset(&mut bytes, 8, old_start, delta, "LC_SYMTAB symoff")?;
            shift_u32_offset(&mut bytes, 16, old_start, delta, "LC_SYMTAB stroff")?;
        }
        LC_DYSYMTAB => {
            for (pos, label) in [
                (32, "LC_DYSYMTAB tocoff"),
                (40, "LC_DYSYMTAB modtaboff"),
                (48, "LC_DYSYMTAB extrefsymoff"),
                (56, "LC_DYSYMTAB indirectsymoff"),
                (64, "LC_DYSYMTAB extreloff"),
                (72, "LC_DYSYMTAB locreloff"),
            ] {
                shift_u32_offset(&mut bytes, pos, old_start, delta, label)?;
            }
        }
        LC_DYLD_INFO | LC_DYLD_INFO_ONLY => {
            for (pos, label) in [
                (8, "LC_DYLD_INFO rebase_off"),
                (16, "LC_DYLD_INFO bind_off"),
                (24, "LC_DYLD_INFO weak_bind_off"),
                (32, "LC_DYLD_INFO lazy_bind_off"),
                (40, "LC_DYLD_INFO export_off"),
            ] {
                shift_u32_offset(&mut bytes, pos, old_start, delta, label)?;
            }
        }
        LC_SEGMENT_SPLIT_INFO
        | LC_FUNCTION_STARTS
        | LC_DATA_IN_CODE
        | LC_DYLIB_CODE_SIGN_DRS
        | LC_LINKER_OPTIMIZATION_HINT
        | LC_DYLD_EXPORTS_TRIE
        | LC_DYLD_CHAINED_FIXUPS
        | LC_ATOM_INFO => {
            shift_u32_offset(&mut bytes, 8, old_start, delta, "linkedit dataoff")?;
        }
        LC_NOTE => {
            let old = read_u64_le(&bytes, 24);
            if old != 0 && old >= old_start {
                let shifted = old
                    .checked_add(delta)
                    .ok_or_else(|| Error::Invalid("Mach-O LC_NOTE offset overflow".into()))?;
                write_u64_le(&mut bytes, 24, shifted);
            }
        }
        _ => {}
    }

    Ok(bytes)
}

#[cfg(feature = "encode")]
fn rebuild_header_and_commands(
    parsed: &ParsedTemplate,
    plan: &InjectionPlan,
) -> Result<([u8; MACH_HEADER_64_SIZE], Vec<u8>), Error> {
    let mut header = parsed.header;
    write_u32_le(&mut header, 16, plan.new_ncmds);
    write_u32_le(&mut header, 20, plan.new_sizeofcmds);

    let mut commands = Vec::with_capacity(plan.new_sizeofcmds as usize);
    for (index, command) in parsed.commands.iter().enumerate() {
        if index == parsed.linkedit_cmd_index {
            commands.extend_from_slice(&build_thinpack_segment_command(parsed, plan));
        }
        let patched =
            patch_command_for_shift(command, index == parsed.linkedit_cmd_index, parsed, plan)?;
        commands.extend_from_slice(&patched);
    }
    commands.extend_from_slice(&build_code_signature_command(plan));
    debug_assert_eq!(commands.len(), plan.new_sizeofcmds as usize);
    Ok((header, commands))
}

#[cfg(feature = "encode")]
struct HashingWriter<W> {
    inner: W,
    page: [u8; CS_PAGE_SIZE],
    page_len: usize,
    hashes: Vec<[u8; CS_HASH_LEN_SHA256]>,
    written: u64,
}

#[cfg(feature = "encode")]
impl<W: Write> HashingWriter<W> {
    fn new(inner: W, expected_slots: usize) -> Self {
        Self {
            inner,
            page: [0u8; CS_PAGE_SIZE],
            page_len: 0,
            hashes: Vec::with_capacity(expected_slots),
            written: 0,
        }
    }

    fn write_bytes(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        self.inner.write_all(bytes)?;
        self.written += bytes.len() as u64;

        if self.page_len > 0 {
            let take = (CS_PAGE_SIZE - self.page_len).min(bytes.len());
            self.page[self.page_len..self.page_len + take].copy_from_slice(&bytes[..take]);
            self.page_len += take;
            bytes = &bytes[take..];
            if self.page_len == CS_PAGE_SIZE {
                self.hashes.push(Sha256::digest(self.page).into());
                self.page_len = 0;
            }
        }

        while bytes.len() >= CS_PAGE_SIZE {
            let (chunk, rest) = bytes.split_at(CS_PAGE_SIZE);
            self.hashes.push(Sha256::digest(chunk).into());
            bytes = rest;
        }

        if !bytes.is_empty() {
            self.page[..bytes.len()].copy_from_slice(bytes);
            self.page_len = bytes.len();
        }
        Ok(())
    }

    fn write_zeros(&mut self, mut count: u64) -> io::Result<()> {
        const ZEROS: [u8; CS_PAGE_SIZE] = [0u8; CS_PAGE_SIZE];
        while count > 0 {
            let step = usize::try_from(count.min(ZEROS.len() as u64)).expect("bounded by 4096");
            self.write_bytes(&ZEROS[..step])?;
            count -= step as u64;
        }
        Ok(())
    }

    fn copy_exact_from(&mut self, reader: &mut impl Read, mut count: u64) -> io::Result<()> {
        let mut buffer = vec![0u8; COPY_BUF_LEN];
        while count > 0 {
            let to_read =
                usize::try_from(count.min(buffer.len() as u64)).expect("bounded by 64 KiB");
            reader.read_exact(&mut buffer[..to_read])?;
            self.write_bytes(&buffer[..to_read])?;
            count -= to_read as u64;
        }
        Ok(())
    }

    fn finish(mut self) -> (W, Vec<[u8; CS_HASH_LEN_SHA256]>, u64) {
        if self.page_len > 0 {
            self.hashes
                .push(Sha256::digest(&self.page[..self.page_len]).into());
            self.page_len = 0;
        }
        (self.inner, self.hashes, self.written)
    }
}

#[cfg(feature = "encode")]
fn write_code_signature(
    writer: &mut impl Write,
    parsed: &ParsedTemplate,
    plan: &InjectionPlan,
    hashes: &[[u8; CS_HASH_LEN_SHA256]],
) -> io::Result<()> {
    debug_assert_eq!(hashes.len(), plan.n_code_slots as usize);

    // CS_SuperBlob (12 bytes) + 1 x CS_BlobIndex (8 bytes) = 20 bytes, big-endian.
    let mut superblob = [0u8; CS_SUPERBLOB_HEADER_LEN + CS_BLOB_INDEX_LEN];
    superblob[0..4].copy_from_slice(&CSMAGIC_EMBEDDED_SIGNATURE.to_be_bytes());
    superblob[4..8].copy_from_slice(&plan.sig_len.to_be_bytes());
    superblob[8..12].copy_from_slice(&1u32.to_be_bytes());
    superblob[12..16].copy_from_slice(&CSSLOT_CODEDIRECTORY.to_be_bytes());
    superblob[16..20].copy_from_slice(
        &u32::try_from(CS_SUPERBLOB_HEADER_LEN + CS_BLOB_INDEX_LEN)
            .expect("20 fits u32")
            .to_be_bytes(),
    );
    writer.write_all(&superblob)?;

    // CS_CodeDirectory v0x20400 (88-byte fixed header), big-endian.
    let code_limit = u32::try_from(plan.sig_offset).expect("validated against u32");
    let exec_seg_flags = if parsed.filetype == MH_EXECUTE {
        CS_EXECSEG_MAIN_BINARY
    } else {
        0
    };
    let mut cd = [0u8; CS_CODE_DIRECTORY_HEADER_LEN];
    cd[0..4].copy_from_slice(&CSMAGIC_CODEDIRECTORY.to_be_bytes());
    cd[4..8].copy_from_slice(&plan.code_dir_len.to_be_bytes());
    cd[8..12].copy_from_slice(&CS_SUPPORTSEXECSEG.to_be_bytes());
    cd[12..16].copy_from_slice(&(CS_ADHOC | CS_LINKER_SIGNED).to_be_bytes());
    cd[16..20].copy_from_slice(&plan.hash_offset.to_be_bytes());
    cd[20..24].copy_from_slice(
        &u32::try_from(CS_CODE_DIRECTORY_HEADER_LEN)
            .expect("88 fits u32")
            .to_be_bytes(),
    );
    cd[24..28].copy_from_slice(&0u32.to_be_bytes()); // nSpecialSlots
    cd[28..32].copy_from_slice(&plan.n_code_slots.to_be_bytes());
    cd[32..36].copy_from_slice(&code_limit.to_be_bytes());
    cd[36] = u8::try_from(CS_HASH_LEN_SHA256).expect("32 fits u8");
    cd[37] = CS_HASHTYPE_SHA256;
    cd[38] = 0; // platform
    cd[39] = CS_PAGE_SHIFT;
    // spare2 (40..44), scatterOffset (44..48), teamOffset (48..52), spare3 (52..56),
    // and codeLimit64 (56..64) remain zero.
    cd[64..72].copy_from_slice(&parsed.text.fileoff.to_be_bytes());
    cd[72..80].copy_from_slice(&parsed.text.filesize.to_be_bytes());
    cd[80..88].copy_from_slice(&exec_seg_flags.to_be_bytes());
    writer.write_all(&cd)?;

    writer.write_all(plan.identifier.as_bytes())?;
    writer.write_all(&[0u8])?;
    for hash in hashes {
        writer.write_all(hash)?;
    }
    Ok(())
}

#[cfg(feature = "encode")]
fn inject_with_plan(
    template: &mut (impl Read + Seek),
    parsed: &ParsedTemplate,
    plan: &InjectionPlan,
    payload_slices: &[IoSlice<'_>],
    writer: &mut impl Write,
) -> Result<u64, Error> {
    let (header, commands) = rebuild_header_and_commands(parsed, plan)?;

    let io_error = |error: io::Error| Error::Invalid(format!("Mach-O write failed: {error}"));
    let mut page_writer = HashingWriter::new(writer, plan.n_code_slots as usize);

    // 1-2. Updated Mach-O header and load commands.
    page_writer.write_bytes(&header).map_err(io_error)?;
    page_writer.write_bytes(&commands).map_err(io_error)?;

    // 3. Template content from end of new load commands up to old __LINKEDIT.
    let new_header_end = (MACH_HEADER_64_SIZE as u64) + u64::from(plan.new_sizeofcmds);
    let pre_linkedit_len = parsed.linkedit.fileoff - new_header_end;
    template
        .seek(SeekFrom::Start(new_header_end))
        .map_err(io_error)?;
    page_writer
        .copy_exact_from(template, pre_linkedit_len)
        .map_err(io_error)?;

    // 4-5. Injected __THINPACK payload and trailing page alignment zeros.
    for slice in payload_slices {
        page_writer.write_bytes(slice).map_err(io_error)?;
    }
    let payload_pad = plan.thinpack_seg_size - plan.payload_len;
    page_writer.write_zeros(payload_pad).map_err(io_error)?;

    // 6-7. Shifted __LINKEDIT data (with old signature stripped) and 16-byte sig alignment pad.
    template
        .seek(SeekFrom::Start(parsed.linkedit.fileoff))
        .map_err(io_error)?;
    page_writer
        .copy_exact_from(template, plan.stripped_linkedit_len)
        .map_err(io_error)?;
    page_writer
        .write_zeros(plan.sig_pad as u64)
        .map_err(io_error)?;

    let (writer, hashes, bytes_hashed) = page_writer.finish();
    debug_assert_eq!(bytes_hashed, plan.sig_offset);
    debug_assert_eq!(hashes.len(), plan.n_code_slots as usize);

    // 8. Fresh SHA-256 ad-hoc SuperBlob + CodeDirectory.
    write_code_signature(writer, parsed, plan, &hashes).map_err(io_error)?;
    writer.flush().map_err(io_error)?;

    Ok(plan.total_len)
}

#[cfg(feature = "encode")]
pub(crate) fn inject_bytes(
    template: &[u8],
    payload: &[u8],
    identifier: &str,
) -> Result<Vec<u8>, Error> {
    let payload_len =
        u64::try_from(payload.len()).map_err(|_| Error::Invalid("payload too large".into()))?;
    let mut cursor = io::Cursor::new(template);
    let parsed = parse_template(&mut cursor, template.len() as u64)?;
    let plan = build_plan(&parsed, payload_len, identifier)?;
    let mut output = Vec::with_capacity(
        usize::try_from(plan.total_len)
            .unwrap_or_else(|_| template.len().saturating_add(payload.len())),
    );
    let slices = [IoSlice::new(payload)];
    let total = inject_with_plan(&mut cursor, &parsed, &plan, &slices, &mut output)?;
    debug_assert_eq!(output.len() as u64, total);
    Ok(output)
}

#[cfg(feature = "encode")]
struct TempOutput {
    path: PathBuf,
    armed: bool,
}

#[cfg(feature = "encode")]
impl TempOutput {
    fn create_near(output: &Path) -> Result<(Self, File), Error> {
        let parent = output
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let pid = std::process::id();
        for _ in 0..1024 {
            let serial = NEXT_TEMP_SERIAL.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".thinpack-macho-{pid}-{serial}.tmp"));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => {
                    return Ok((
                        Self {
                            path: candidate,
                            armed: true,
                        },
                        file,
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(Error::Invalid(format!(
                        "cannot create temporary output in {}: {error}",
                        parent.display()
                    )));
                }
            }
        }
        Err(Error::Invalid(format!(
            "cannot allocate unique temporary output in {}",
            parent.display()
        )))
    }

    fn persist(mut self, output: &Path) -> Result<(), Error> {
        #[cfg(windows)]
        if fs::symlink_metadata(output).is_ok() {
            fs::remove_file(output).map_err(|error| {
                Error::Invalid(format!(
                    "cannot replace output {}: {error}",
                    output.display()
                ))
            })?;
        }
        fs::rename(&self.path, output).map_err(|error| {
            Error::Invalid(format!(
                "cannot move Mach-O artifact to {}: {error}",
                output.display()
            ))
        })?;
        self.armed = false;
        Ok(())
    }
}

#[cfg(feature = "encode")]
impl Drop for TempOutput {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(feature = "encode")]
pub(crate) fn write_artifact_atomic(
    template_path: &Path,
    mut template_file: File,
    payload_slices: &[IoSlice<'_>],
    payload_len: u64,
    output_path: &Path,
) -> Result<ArtifactSize, Error> {
    let template_len = template_file
        .metadata()
        .map_err(|error| {
            Error::Invalid(format!(
                "cannot stat template {}: {error}",
                template_path.display()
            ))
        })?
        .len();
    let identifier = identifier_from_path(output_path);
    let parsed = parse_template(&mut template_file, template_len)?;
    let plan = build_plan(&parsed, payload_len, &identifier)?;

    let (temp, temp_file) = TempOutput::create_near(output_path)?;
    let mut writer = BufWriter::with_capacity(COPY_BUF_LEN, temp_file);
    let total = inject_with_plan(
        &mut template_file,
        &parsed,
        &plan,
        payload_slices,
        &mut writer,
    )?;
    drop(writer);
    drop(template_file);
    temp.persist(output_path)?;

    Ok(ArtifactSize {
        payload: payload_len,
        total,
    })
}
