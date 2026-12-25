use std::io::{self, Read, Seek};

#[cfg(feature = "encode")]
pub(crate) use encode::{inject_bytes, write_artifact_atomic};

use crate::{
    Error, MACHO_INJECTED_SEGMENT, MACHO_PAYLOAD_SECTION, MACHO_PAYLOAD_SEGMENT, PayloadLocation,
};

pub(crate) const MH_MAGIC_64: u32 = 0xfeed_facf;

const HEADER_SIZE: usize = 32;
const CMD_HEADER_SIZE: usize = 8;
const SEG_CMD_SIZE: usize = 72;
const SECT_SIZE: usize = 80;
const LC_SEGMENT_64: u32 = 0x19;

type HeaderAndCmds = ([u8; HEADER_SIZE], Vec<u8>);

fn invalid(msg: impl Into<String>) -> Error {
    Error::Invalid(msg.into())
}
fn ensure(cond: bool, msg: &str) -> Result<(), Error> {
    if cond { Ok(()) } else { Err(invalid(msg)) }
}
fn u32_le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().expect("u32"))
}
fn u64_le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().expect("u64"))
}
fn cstr16(raw: &[u8]) -> Option<&str> {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    std::str::from_utf8(&raw[..end]).ok()
}
// S_ZEROFILL (0x1), S_GB_ZEROFILL (0xc), S_THREAD_LOCAL_ZEROFILL (0x12).
const fn is_zerofill(flags: u32) -> bool {
    matches!(flags & 0xff, 0x1 | 0xc | 0x12)
}

fn read_header_and_cmds(
    file: &mut (impl Read + Seek),
    file_len: u64,
    io_err: impl Fn(&io::Error) -> Error,
) -> Result<Option<HeaderAndCmds>, Error> {
    if file_len < HEADER_SIZE as u64 {
        return Ok(None);
    }
    let mut header = [0u8; HEADER_SIZE];
    file.rewind()
        .and_then(|()| file.read_exact(&mut header))
        .map_err(|e| io_err(&e))?;
    if u32_le(&header, 0) != MH_MAGIC_64 {
        return Ok(None);
    }
    let sizeofcmds = u64::from(u32_le(&header, 20));
    ensure(
        HEADER_SIZE as u64 + sizeofcmds <= file_len,
        "Mach-O load commands exceed the executable size",
    )?;
    let mut cmds =
        vec![0u8; usize::try_from(sizeofcmds).map_err(|_| invalid("sizeofcmds overflow"))?];
    file.read_exact(&mut cmds).map_err(|e| io_err(&e))?;
    Ok(Some((header, cmds)))
}

fn next_cmd<'a>(bytes: &'a [u8], pos: &mut usize, strict: bool) -> Result<(u32, &'a [u8]), Error> {
    let Some(head) = pos
        .checked_add(CMD_HEADER_SIZE)
        .and_then(|e| bytes.get(*pos..e))
    else {
        return Err(invalid("truncated Mach-O load command"));
    };
    let (cmd, size) = (u32_le(head, 0), u32_le(head, 4) as usize);
    let ok = size >= CMD_HEADER_SIZE && (!strict || size.is_multiple_of(4));
    let end = pos.checked_add(size).filter(|&e| ok && e <= bytes.len());
    let end = end.ok_or_else(|| invalid("invalid load command size"))?;
    let raw = &bytes[*pos..end];
    *pos = end;
    Ok((cmd, raw))
}

/// Locates an embedded thinpack payload section inside a 64-bit little-endian
/// Mach-O binary (`__THINPACK,__thinpack` or legacy `__DATA_CONST,__thinpack`).
pub(crate) fn payload_location(
    file: &mut (impl Read + Seek),
    file_len: u64,
    io_err: impl Fn(&io::Error) -> Error,
) -> Result<Option<PayloadLocation>, Error> {
    let Some((header, cmds)) = read_header_and_cmds(file, file_len, io_err)? else {
        return Ok(None);
    };
    let (mut pos, mut legacy) = (0, None);
    for _ in 0..u32_le(&header, 16) {
        let (cmd, raw) = next_cmd(&cmds, &mut pos, false)?;
        if cmd == LC_SEGMENT_64
            && let Some((dedicated, loc)) = find_payload_in_segment(raw, file_len)?
        {
            if dedicated {
                return Ok(Some(loc));
            }
            legacy.get_or_insert(loc);
        }
    }
    Ok(legacy)
}

fn find_payload_in_segment(
    seg: &[u8],
    file_len: u64,
) -> Result<Option<(bool, PayloadLocation)>, Error> {
    ensure(seg.len() >= SEG_CMD_SIZE, "truncated Mach-O LC_SEGMENT_64")?;
    let (seg_off, seg_size, nsects) = (u64_le(seg, 40), u64_le(seg, 48), u32_le(seg, 64));
    let sects_bytes = SEG_CMD_SIZE as u64 + u64::from(nsects) * SECT_SIZE as u64;
    ensure(
        sects_bytes <= seg.len() as u64,
        "segment section count overflows command",
    )?;
    let seg_end = seg_off
        .checked_add(seg_size)
        .filter(|&e| e <= file_len)
        .ok_or_else(|| invalid("Mach-O segment exceeds the executable size"))?;
    let sects_end = SEG_CMD_SIZE + (nsects as usize) * SECT_SIZE;

    let mut legacy = None;
    for sect in seg[SEG_CMD_SIZE..sects_end].as_chunks::<SECT_SIZE>().0 {
        if cstr16(&sect[..16]) != Some(MACHO_PAYLOAD_SECTION) {
            continue;
        }
        let dedicated = match cstr16(&sect[16..32]) {
            Some(MACHO_INJECTED_SEGMENT) => true,
            Some(MACHO_PAYLOAD_SEGMENT) => false,
            _ => continue,
        };
        let (size, off) = (u64_le(sect, 40), u64::from(u32_le(sect, 48)));
        let (align, flags) = (u32_le(sect, 52), u32_le(sect, 64));
        ensure(!is_zerofill(flags), "payload section must not be zerofill")?;
        let ok = off
            .checked_add(size)
            .is_some_and(|e| off >= seg_off && e <= seg_end && e <= file_len);
        ensure(ok, "Mach-O payload exceeds the executable size")?;
        ensure(align <= 30, "Mach-O payload alignment is invalid")?;
        if size > 0 && align > 0 && !off.is_multiple_of(1u64 << align) {
            return Err(invalid(format!(
                "payload offset {off:#x} not {}-byte aligned",
                1u64 << align
            )));
        }
        let loc = PayloadLocation {
            start: off,
            len: size,
        };
        if dedicated {
            return Ok(Some((true, loc)));
        }
        legacy.get_or_insert((false, loc));
    }
    Ok(legacy)
}

#[cfg(feature = "encode")]
mod encode {
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, BufWriter, IoSlice, Read, Seek, SeekFrom, Write};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use sha2::{Digest as _, Sha256};

    use super::{
        HEADER_SIZE, LC_SEGMENT_64, SECT_SIZE, SEG_CMD_SIZE, cstr16, ensure, invalid, is_zerofill,
        next_cmd, read_header_and_cmds, u32_le, u64_le,
    };
    use crate::{
        ArtifactSize, Error, MACHO_INJECTED_SEGMENT, MACHO_PAYLOAD_SECTION, MACHO_PAYLOAD_SEGMENT,
    };

    const MH_EXECUTE: u32 = 0x2;
    const CPU_TYPE_X86_64: u32 = 0x0100_0007;
    const CPU_TYPE_ARM64: u32 = 0x0100_000c;
    const LC_CODE_SIGNATURE: u32 = 0x1d;
    const LC_NOTE: u32 = 0x31;
    const THINPACK_CMD_SIZE: u32 = 152; // SEG_CMD_SIZE (72) + SECT_SIZE (80)
    const CS_PAGE_SIZE: usize = 4096; // 2^12
    const COPY_BUF_LEN: usize = 64 * 1024;
    static NEXT_TEMP_SERIAL: AtomicU64 = AtomicU64::new(0);

    fn put32(b: &mut [u8], o: usize, v: u32) {
        b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put64(b: &mut [u8], o: usize, v: u64) {
        b[o..o + 8].copy_from_slice(&v.to_le_bytes());
    }
    fn push_le32(out: &mut Vec<u8>, vals: &[u32]) {
        out.extend(vals.iter().flat_map(|v| v.to_le_bytes()));
    }
    fn push_le64(out: &mut Vec<u8>, vals: &[u64]) {
        out.extend(vals.iter().flat_map(|v| v.to_le_bytes()));
    }
    fn push_be32(out: &mut Vec<u8>, vals: &[u32]) {
        out.extend(vals.iter().flat_map(|v| v.to_be_bytes()));
    }
    fn push_name(out: &mut Vec<u8>, name: &str) {
        let mut raw = [0u8; 16];
        raw[..name.len()].copy_from_slice(name.as_bytes());
        out.extend_from_slice(&raw);
    }
    fn add(a: u64, b: u64, what: &str) -> Result<u64, Error> {
        a.checked_add(b)
            .ok_or_else(|| invalid(format!("Mach-O {what} overflow")))
    }
    fn align_up(v: u64, a: u64) -> Result<u64, Error> {
        Ok(add(v, a - 1, "alignment")? & !(a - 1))
    }
    fn u32_checked(v: u64, what: &str) -> Result<u32, Error> {
        u32::try_from(v).map_err(|_| invalid(format!("Mach-O {what} exceeds 4 GiB")))
    }
    fn normalize_ident(ident: &str) -> String {
        let s: String = ident.chars().filter(|&c| c != '\0').collect();
        if s.is_empty() { "a.out".to_owned() } else { s }
    }

    /// `(cmd_size, &[(offset_pos, entry_size)])` for all 11 u32-table `__LINKEDIT` commands.
    const fn linkedit_u32_tables(cmd: u32) -> Option<(usize, &'static [(usize, u64)])> {
        const SYMTAB: &[(usize, u64)] = &[(8, 16), (16, 1)];
        const DYSYMTAB: &[(usize, u64)] = &[(32, 8), (40, 56), (48, 4), (56, 4), (64, 8), (72, 8)];
        const DYLD_INFO: &[(usize, u64)] = &[(8, 1), (16, 1), (24, 1), (32, 1), (40, 1)];
        const DATA: &[(usize, u64)] = &[(8, 1)];
        match cmd {
            0x02 => Some((24, SYMTAB)),                  // LC_SYMTAB
            0x0b => Some((80, DYSYMTAB)),                // LC_DYSYMTAB
            0x22 | 0x8000_0022 => Some((48, DYLD_INFO)), // LC_DYLD_INFO[_ONLY]
            // LC_SEGMENT_SPLIT_INFO, LC_FUNCTION_STARTS, LC_DATA_IN_CODE, LC_DYLIB_CODE_SIGN_DRS,
            // LC_LINKER_OPTIMIZATION_HINT, LC_DYLD_EXPORTS_TRIE, LC_DYLD_CHAINED_FIXUPS, LC_ATOM_INFO
            0x1e | 0x26 | 0x29 | 0x2b | 0x2e | 0x8000_0033 | 0x8000_0034 | 0x36 => Some((16, DATA)),
            _ => None,
        }
    }

    fn check_le_range(off: u64, len: u64, start: u64, end: u64, cmd: u32) -> Result<(), Error> {
        let ok = if len == 0 {
            off == 0 || (start..=end).contains(&off)
        } else {
            off.checked_add(len)
                .is_some_and(|hi| off >= start && hi <= end)
        };
        if ok {
            return Ok(());
        }
        Err(invalid(format!(
            "Mach-O cmd {cmd:#x} ({off:#x}..+{len:#x}) extends past stripped __LINKEDIT"
        )))
    }

    fn validate_linkedit_cmd(cmd: u32, raw: &[u8], start: u64, end: u64) -> Result<(), Error> {
        if let Some((size, tables)) = linkedit_u32_tables(cmd) {
            ensure(raw.len() == size, "invalid __LINKEDIT load command size")?;
            for &(pos, entry_sz) in tables {
                let (off, cnt) = (u64::from(u32_le(raw, pos)), u64::from(u32_le(raw, pos + 4)));
                check_le_range(off, cnt * entry_sz, start, end, cmd)?;
            }
        } else if cmd == LC_NOTE {
            ensure(raw.len() == 40, "invalid LC_NOTE size")?;
            let off = u64_le(raw, 24);
            if off >= start {
                check_le_range(off, u64_le(raw, 32), start, end, cmd)?;
            }
        }
        Ok(())
    }

    fn shift_linkedit_cmd(cmd: u32, raw: &mut [u8], start: u64, delta: u64) -> Result<(), Error> {
        if let Some((_, tables)) = linkedit_u32_tables(cmd) {
            for &(pos, _) in tables {
                let old = u64::from(u32_le(raw, pos));
                if old != 0 && old >= start {
                    put32(
                        raw,
                        pos,
                        u32_checked(add(old, delta, "linkedit")?, "linkedit")?,
                    );
                }
            }
        } else if cmd == LC_NOTE {
            let old = u64_le(raw, 24);
            if old != 0 && old >= start {
                put64(raw, 24, add(old, delta, "LC_NOTE")?);
            }
        }
        Ok(())
    }

    #[derive(Clone, Copy)]
    struct Segment {
        vmaddr: u64,
        vmsize: u64,
        fileoff: u64,
        filesize: u64,
    }

    struct Parsed<'a> {
        cmds: Vec<(u32, &'a [u8])>,
        text_size: u64,
        le_idx: usize,
        le: Segment,
        le_data_end: u64,
        header_space: u64,
    }

    struct Prepared {
        header: [u8; HEADER_SIZE],
        commands: Vec<u8>,
        sig_header: Vec<u8>,
        old_le_off: u64,
        stripped_le: u64,
        payload_pad: u64,
        sig_offset: u64,
        sig_pad: u64,
        n_slots: usize,
        total_len: u64,
    }

    fn inspect_segment(raw: &[u8], file_len: u64) -> Result<(&str, Segment, u64), Error> {
        ensure(raw.len() >= SEG_CMD_SIZE, "truncated LC_SEGMENT_64")?;
        let name = cstr16(&raw[8..24]).ok_or_else(|| invalid("segment name is not UTF-8"))?;
        ensure(name != MACHO_INJECTED_SEGMENT, "template has __THINPACK")?;
        let seg = Segment {
            vmaddr: u64_le(raw, 24),
            vmsize: u64_le(raw, 32),
            fileoff: u64_le(raw, 40),
            filesize: u64_le(raw, 48),
        };
        let expected = SEG_CMD_SIZE as u64 + u64::from(u32_le(raw, 64)) * SECT_SIZE as u64;
        ensure(
            expected == raw.len() as u64,
            "LC_SEGMENT_64 cmdsize != nsects",
        )?;
        let file_end = add(seg.fileoff, seg.filesize, "segment")?;
        ensure(file_end <= file_len, "segment exceeds file")?;
        add(seg.vmaddr, seg.vmsize, "segment vmaddr")?;

        let mut min_sect = u64::MAX;
        for sect in raw[SEG_CMD_SIZE..].as_chunks::<SECT_SIZE>().0 {
            let seg_n = cstr16(&sect[16..32]);
            let clash = cstr16(&sect[..16]) == Some(MACHO_PAYLOAD_SECTION)
                && matches!(seg_n, Some(MACHO_INJECTED_SEGMENT | MACHO_PAYLOAD_SEGMENT));
            ensure(!clash, "template already contains __thinpack")?;
            let (sz, off) = (u64_le(sect, 40), u64::from(u32_le(sect, 48)));
            if sz > 0 && !is_zerofill(u32_le(sect, 64)) {
                min_sect = min_sect.min(off);
            }
        }
        Ok((name, seg, min_sect))
    }

    fn validate_layout(
        le: Segment,
        prior: &[Segment],
        sig: Option<(u32, u32)>,
        page: u64,
    ) -> Result<u64, Error> {
        let aligned = le.fileoff.is_multiple_of(page) && le.vmaddr.is_multiple_of(page);
        ensure(aligned, "__LINKEDIT is not page aligned")?;
        let overlap = prior.iter().any(|s| {
            (s.filesize > 0 && s.fileoff + s.filesize > le.fileoff)
                || (s.vmsize > 0 && s.vmaddr + s.vmsize > le.vmaddr)
        });
        ensure(!overlap, "segment overlaps __LINKEDIT")?;
        let le_end = le.fileoff + le.filesize;
        let Some((o, sz)) = sig.filter(|&(o, s)| o != 0 || s != 0) else {
            return Ok(le_end);
        };
        let (o, sz) = (u64::from(o), u64::from(sz));
        let end = add(o, sz, "LC_CODE_SIGNATURE")?;
        ensure(o >= le.fileoff && end <= le_end, "sig outside __LINKEDIT")?;
        Ok(o)
    }

    fn parse_commands(
        bytes: &[u8],
        ncmds: usize,
        file_len: u64,
        page: u64,
    ) -> Result<Parsed<'_>, Error> {
        let (mut pos, mut cmds, mut prior) = (0, Vec::with_capacity(ncmds), Vec::new());
        let (mut text_size, mut linkedit, mut old_sig) = (None, None, None);
        let mut header_space = file_len;

        for _ in 0..ncmds {
            let (cmd, raw) = next_cmd(bytes, &mut pos, true)?;
            if cmd == LC_CODE_SIGNATURE {
                ensure(raw.len() == 16, "invalid LC_CODE_SIGNATURE size")?;
                ensure(old_sig.is_none(), "duplicate LC_CODE_SIGNATURE")?;
                old_sig = Some((u32_le(raw, 8), u32_le(raw, 12)));
                continue;
            }
            if cmd == LC_SEGMENT_64 {
                let (name, seg, min_sect) = inspect_segment(raw, file_len)?;
                header_space = header_space.min(min_sect);
                if seg.fileoff > 0 && seg.filesize > 0 {
                    header_space = header_space.min(seg.fileoff);
                }
                if name == "__LINKEDIT" {
                    ensure(linkedit.is_none(), "duplicate __LINKEDIT")?;
                    ensure(u32_le(raw, 64) == 0, "__LINKEDIT must have no sections")?;
                    linkedit = Some((cmds.len(), seg));
                } else {
                    ensure(linkedit.is_none(), "__LINKEDIT must be last")?;
                    if name == "__TEXT" {
                        ensure(text_size.is_none(), "duplicate __TEXT")?;
                        ensure(
                            seg.fileoff == 0 && seg.filesize > 0,
                            "__TEXT must start at 0",
                        )?;
                        header_space = header_space.min(seg.filesize);
                        text_size = Some(seg.filesize);
                    }
                    prior.push(seg);
                }
            }
            cmds.push((cmd, raw));
        }
        ensure(pos == bytes.len(), "sizeofcmds mismatch")?;

        let text_size = text_size.ok_or_else(|| invalid("template has no __TEXT"))?;
        let (le_idx, le) = linkedit.ok_or_else(|| invalid("template has no __LINKEDIT"))?;
        let le_data_end = validate_layout(le, &prior, old_sig, page)?;
        for &(cmd, raw) in &cmds {
            validate_linkedit_cmd(cmd, raw, le.fileoff, le_data_end)?;
        }
        Ok(Parsed {
            cmds,
            text_size,
            le_idx,
            le,
            le_data_end,
            header_space,
        })
    }

    fn build_commands(
        p: &Parsed<'_>,
        payload_len: u64,
        seg_size: u64,
        le_new: [u64; 4],
        sig_cmd: (u32, u32),
    ) -> Result<Vec<u8>, Error> {
        let sect_off = u32_checked(p.le.fileoff, "__THINPACK section offset")?;
        let mut out = Vec::new();
        for (idx, &(cmd, raw)) in p.cmds.iter().enumerate() {
            if idx == p.le_idx {
                push_le32(&mut out, &[LC_SEGMENT_64, THINPACK_CMD_SIZE]);
                push_name(&mut out, MACHO_INJECTED_SEGMENT);
                push_le64(&mut out, &[p.le.vmaddr, seg_size, p.le.fileoff, seg_size]);
                push_le32(&mut out, &[1, 1, 1, 0]); // maxprot=R, initprot=R, nsects=1, flags=0
                push_name(&mut out, MACHO_PAYLOAD_SECTION);
                push_name(&mut out, MACHO_INJECTED_SEGMENT);
                push_le64(&mut out, &[p.le.vmaddr, payload_len]);
                push_le32(&mut out, &[sect_off, 3]); // align = 2^3 = 8 bytes
                out.resize(out.len() + 24, 0);
            }
            let start = out.len();
            out.extend_from_slice(raw);
            let slot = &mut out[start..];
            if idx == p.le_idx {
                for (i, v) in le_new.into_iter().enumerate() {
                    put64(slot, 24 + i * 8, v);
                }
            } else {
                shift_linkedit_cmd(cmd, slot, p.le.fileoff, seg_size)?;
            }
        }
        push_le32(&mut out, &[LC_CODE_SIGNATURE, 16, sig_cmd.0, sig_cmd.1]);
        Ok(out)
    }

    fn build_sig_header(
        sig_off: u32,
        n_slots: u32,
        text_size: u64,
        is_exec: bool,
        ident: &str,
    ) -> Result<(Vec<u8>, u32), Error> {
        let hash_off = u32_checked(88 + ident.len() as u64 + 1, "hashOffset")?;
        let cd_len = u32_checked(u64::from(hash_off) + u64::from(n_slots) * 32, "code dir")?;
        let sig_len = u32_checked(20 + u64::from(cd_len), "code signature")?;
        let mut hdr = Vec::with_capacity((20 + hash_off) as usize);
        // Big-endian CS_SuperBlob (20 B) + CS_CodeDirectory v0x20400 (88 B, CS_ADHOC|CS_LINKER_SIGNED).
        push_be32(&mut hdr, &[0xfade_0cc0, sig_len, 1, 0, 20]);
        push_be32(&mut hdr, &[0xfade_0c02, cd_len, 0x0002_0400, 0x0002_0002]);
        push_be32(&mut hdr, &[hash_off, 88, 0, n_slots, sig_off]);
        hdr.extend_from_slice(&[32, 2, 0, 12]); // SHA-256 (32 B, type 2), platform 0, 4 KiB pages
        hdr.resize(hdr.len() + 24, 0); // spare2, scatterOffset, teamOffset, spare3, codeLimit64
        hdr.extend(
            [0u64, text_size, u64::from(is_exec)]
                .iter()
                .flat_map(|v| v.to_be_bytes()),
        );
        hdr.extend_from_slice(ident.as_bytes());
        hdr.push(0);
        debug_assert_eq!(hdr.len(), (20 + hash_off) as usize);
        Ok((hdr, sig_len))
    }

    fn prepare(
        file: &mut (impl Read + Seek),
        file_len: u64,
        payload_len: u64,
        identifier: &str,
    ) -> Result<Prepared, Error> {
        ensure(
            file_len >= HEADER_SIZE as u64,
            "Mach-O template is truncated",
        )?;
        let (mut header, cmd_bytes) =
            read_header_and_cmds(file, file_len, |e| invalid(format!("read template: {e}")))?
                .ok_or_else(|| invalid("template is not a 64-bit little-endian Mach-O binary"))?;

        let page = match u32_le(&header, 4) {
            CPU_TYPE_ARM64 => 0x4000,
            CPU_TYPE_X86_64 => 0x1000,
            c => return Err(invalid(format!("unsupported Mach-O CPU {c:#x}"))),
        };
        let p = parse_commands(&cmd_bytes, u32_le(&header, 16) as usize, file_len, page)?;
        let ident = normalize_ident(identifier);
        let seg_size = align_up(payload_len.max(1), page)?;
        let le_off = add(p.le.fileoff, seg_size, "__LINKEDIT fileoff")?;
        let le_vm = add(p.le.vmaddr, seg_size, "__LINKEDIT vmaddr")?;
        let stripped_le = p.le_data_end - p.le.fileoff;
        let unaligned_sig = add(le_off, stripped_le, "signature offset")?;
        let sig_offset = align_up(unaligned_sig, 16)?;
        let sig_pad = sig_offset - unaligned_sig;

        let sig_u32 = u32_checked(sig_offset, "code signature offset")?;
        let n_slots = u32_checked(sig_offset.div_ceil(CS_PAGE_SIZE as u64), "slot count")?;
        let is_exec = u32_le(&header, 12) == MH_EXECUTE;
        let (sig_header, sig_len) =
            build_sig_header(sig_u32, n_slots, p.text_size, is_exec, &ident)?;

        let le_sz = stripped_le + sig_pad + u64::from(sig_len);
        let le_new = [le_vm, align_up(le_sz.max(1), page)?, le_off, le_sz];
        let existing: u64 = p.cmds.iter().map(|(_, b)| b.len() as u64).sum();
        let sizeofcmds = u32_checked(existing + u64::from(THINPACK_CMD_SIZE + 16), "sizeofcmds")?;
        let new_ncmds = u32_checked(p.cmds.len() as u64 + 2, "ncmds")?;
        let hdr_end = HEADER_SIZE as u64 + u64::from(sizeofcmds);
        if hdr_end > p.header_space {
            return Err(invalid(format!(
                "Mach-O header has insufficient padding for __THINPACK \
                 (need {hdr_end} B, content at {}; relink with -headerpad)",
                p.header_space
            )));
        }

        put32(&mut header, 16, new_ncmds);
        put32(&mut header, 20, sizeofcmds);
        let commands = build_commands(&p, payload_len, seg_size, le_new, (sig_u32, sig_len))?;
        debug_assert_eq!(commands.len(), sizeofcmds as usize);
        Ok(Prepared {
            header,
            commands,
            sig_header,
            old_le_off: p.le.fileoff,
            stripped_le,
            payload_pad: seg_size - payload_len,
            sig_offset,
            sig_pad,
            n_slots: n_slots as usize,
            total_len: sig_offset + u64::from(sig_len),
        })
    }

    struct HashingWriter<W> {
        inner: W,
        page: [u8; CS_PAGE_SIZE],
        page_len: usize,
        hashes: Vec<[u8; 32]>,
        written: u64,
    }

    impl<W: Write> HashingWriter<W> {
        fn copy_exact(&mut self, r: &mut impl Read, n: u64) -> io::Result<()> {
            if io::copy(&mut r.by_ref().take(n), self)? != n {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            Ok(())
        }
        fn finish(mut self, expected: u64) -> (W, Vec<[u8; 32]>) {
            if self.page_len > 0 {
                self.hashes
                    .push(Sha256::digest(&self.page[..self.page_len]).into());
            }
            debug_assert_eq!(self.written, expected);
            (self.inner, self.hashes)
        }
    }

    impl<W: Write> Write for HashingWriter<W> {
        fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
            let total = bytes.len();
            self.inner.write_all(bytes)?;
            self.written += total as u64;
            if self.page_len > 0 {
                let n = (CS_PAGE_SIZE - self.page_len).min(bytes.len());
                self.page[self.page_len..self.page_len + n].copy_from_slice(&bytes[..n]);
                self.page_len += n;
                bytes = &bytes[n..];
                if self.page_len == CS_PAGE_SIZE {
                    self.hashes.push(Sha256::digest(self.page).into());
                    self.page_len = 0;
                }
            }
            let (chunks, rem) = bytes.as_chunks::<CS_PAGE_SIZE>();
            for c in chunks {
                self.hashes.push(Sha256::digest(c).into());
            }
            if !rem.is_empty() {
                self.page[..rem.len()].copy_from_slice(rem);
                self.page_len = rem.len();
            }
            Ok(total)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()
        }
    }

    fn stream_io(
        template: &mut (impl Read + Seek),
        prep: &Prepared,
        payload_slices: &[IoSlice<'_>],
        writer: impl Write,
    ) -> io::Result<()> {
        let mut hw = HashingWriter {
            inner: writer,
            page: [0u8; CS_PAGE_SIZE],
            page_len: 0,
            hashes: Vec::with_capacity(prep.n_slots),
            written: 0,
        };
        let mut zeros = io::repeat(0);
        hw.write_all(&prep.header)?;
        hw.write_all(&prep.commands)?;
        let header_end = (HEADER_SIZE + prep.commands.len()) as u64;
        template.seek(SeekFrom::Start(header_end))?;
        hw.copy_exact(template, prep.old_le_off - header_end)?;
        for slice in payload_slices {
            hw.write_all(slice)?;
        }
        hw.copy_exact(&mut zeros, prep.payload_pad)?;
        template.seek(SeekFrom::Start(prep.old_le_off))?;
        hw.copy_exact(template, prep.stripped_le)?;
        hw.copy_exact(&mut zeros, prep.sig_pad)?;

        let (mut writer, hashes) = hw.finish(prep.sig_offset);
        debug_assert_eq!(hashes.len(), prep.n_slots);
        writer.write_all(&prep.sig_header)?;
        for hash in &hashes {
            writer.write_all(hash)?;
        }
        writer.flush()
    }

    pub(crate) fn inject_bytes(
        template: &[u8],
        payload: &[u8],
        identifier: &str,
    ) -> Result<Vec<u8>, Error> {
        let payload_len = u64::try_from(payload.len()).map_err(|_| invalid("payload too large"))?;
        let mut cursor = io::Cursor::new(template);
        let prep = prepare(&mut cursor, template.len() as u64, payload_len, identifier)?;
        let cap = usize::try_from(prep.total_len)
            .unwrap_or_else(|_| template.len().saturating_add(payload.len()));
        let mut output = Vec::with_capacity(cap);
        stream_io(&mut cursor, &prep, &[IoSlice::new(payload)], &mut output)
            .map_err(|e| invalid(format!("Mach-O write failed: {e}")))?;
        debug_assert_eq!(output.len() as u64, prep.total_len);
        Ok(output)
    }

    struct TempOutput(Option<PathBuf>);

    impl TempOutput {
        fn create_near(output: &Path) -> Result<(Self, File), Error> {
            let dir = output
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let pid = std::process::id();
            for _ in 0..1024 {
                let n = NEXT_TEMP_SERIAL.fetch_add(1, Ordering::Relaxed);
                let path = dir.join(format!(".thinpack-macho-{pid}-{n}.tmp"));
                match OpenOptions::new().write(true).create_new(true).open(&path) {
                    Ok(file) => return Ok((Self(Some(path)), file)),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(invalid(format!("temp create {}: {e}", dir.display()))),
                }
            }
            Err(invalid(format!("temp alloc failed in {}", dir.display())))
        }

        fn persist(mut self, output: &Path) -> Result<(), Error> {
            #[cfg(windows)]
            if fs::symlink_metadata(output).is_ok() {
                fs::remove_file(output).map_err(|e| invalid(format!("remove: {e}")))?;
            }
            if let Some(path) = &self.0 {
                fs::rename(path, output).map_err(|e| invalid(format!("rename: {e}")))?;
                self.0 = None;
            }
            Ok(())
        }
    }

    impl Drop for TempOutput {
        fn drop(&mut self) {
            if let Some(path) = &self.0 {
                let _ = fs::remove_file(path);
            }
        }
    }

    pub(crate) fn write_artifact_atomic(
        template_path: &Path,
        mut template_file: File,
        payload_slices: &[IoSlice<'_>],
        payload_len: u64,
        output_path: &Path,
    ) -> Result<ArtifactSize, Error> {
        let len = template_file
            .metadata()
            .map_err(|e| invalid(format!("stat {}: {e}", template_path.display())))?
            .len();
        let ident = output_path.file_name().map_or_else(
            || "a.out".to_owned(),
            |n| normalize_ident(&n.to_string_lossy()),
        );
        let prep = prepare(&mut template_file, len, payload_len, &ident)?;
        let (temp, temp_file) = TempOutput::create_near(output_path)?;
        let mut writer = BufWriter::with_capacity(COPY_BUF_LEN, temp_file);
        stream_io(&mut template_file, &prep, payload_slices, &mut writer)
            .map_err(|e| invalid(format!("Mach-O write failed: {e}")))?;
        drop(writer);
        drop(template_file);
        temp.persist(output_path)?;
        Ok(ArtifactSize {
            payload: payload_len,
            total: prep.total_len,
        })
    }
}
