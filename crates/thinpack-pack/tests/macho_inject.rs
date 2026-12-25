#![allow(
    unused_crate_dependencies,
    reason = "integration tests leave library-only deps unused unless `encode` is enabled"
)]
#![cfg(feature = "encode")]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use object::macho as m;
use object::read::macho::MachOFile64;
use object::{
    Architecture, Endianness, LittleEndian, Object as _, ObjectSection as _, ObjectSegment as _,
};
use sha2::{Digest as _, Sha256};
use thinpack_pack::{
    AssetRecord, Backend, Compression, FileRecord, MACHO_INJECTED_SEGMENT, MACHO_PAYLOAD_SECTION,
    MACHO_PAYLOAD_SEGMENT, Manifest, Template, assemble, compress_brotli, compress_chunked,
    inject_macho_payload, read_from_executable, read_manifest_from_executable,
    read_manifest_summary_from_file, write_artifact, write_macho_artifact,
};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);
struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("tp-macho-{}-{id}", std::process::id()));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type Arch = (u32, u32, u64, Architecture); // (cputype, cpusubtype, page_size, expected)
type LeRef = (u32, usize, bool, u64, Vec<u8>); // (cmd, field_pos, is_u64, orig_off, sentinel)

const ARM64: Arch = (0x0100_000c, 0, 0x4000, Architecture::Aarch64);
const X86_64: Arch = (0x0100_0007, 3, 0x1000, Architecture::X86_64);
const TEXT_VM: u64 = 0x1_0000_0000;
const ENTRYOFF: u64 = 0xc00;
const SIG: u8 = 1;
const UNALIGNED: u8 = 2;
const LEGACY: u8 = 4;

fn u32v(v: u64) -> u32 {
    u32::try_from(v).unwrap()
}
fn usz(v: u64) -> usize {
    usize::try_from(v).unwrap()
}
fn u32_le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
fn le32(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}
fn le64(v: &[u64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}
fn name16(s: &str) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..s.len()].copy_from_slice(s.as_bytes());
    b
}
fn lc_u32(cmd: u32, body: &[u32]) -> Vec<u8> {
    let mut out = le32(&[cmd, u32v(((body.len() + 2) * 4) as u64)]);
    out.extend(le32(body));
    out
}
fn sect_cmd(sect: &str, seg: &str, addr: u64, size: u64, off: u32, flags: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(80);
    b.extend(name16(sect));
    b.extend(name16(seg));
    b.extend(le64(&[addr, size]));
    b.extend(le32(&[
        off,
        if sect == "__text" { 4 } else { 3 },
        0,
        0,
        flags,
        0,
        0,
        0,
    ]));
    b
}
fn seg_cmd(name: &str, vm: (u64, u64), file: (u64, u64), prot: u32, sects: &[Vec<u8>]) -> Vec<u8> {
    let mut b = le32(&[m::LC_SEGMENT_64.0, u32v((72 + sects.len() * 80) as u64)]);
    b.extend(name16(name));
    b.extend(le64(&[vm.0, vm.1, file.0, file.1]));
    b.extend(le32(&[prot, prot, u32v(sects.len() as u64), 0]));
    for s in sects {
        b.extend_from_slice(s);
    }
    b
}

fn build_linkedit(le_off: u64, flags: u8) -> (Vec<u8>, Vec<Vec<u8>>, Vec<LeRef>) {
    let (mut le, mut refs, mut cmds) = (Vec::new(), Vec::new(), Vec::new());
    let mut add = |cmd: u32, pos: usize, is_u64: bool, d: &[u8]| -> [u32; 2] {
        let off = le_off + le.len() as u64;
        le.extend_from_slice(d);
        refs.push((cmd, pos, is_u64, off, d.to_vec()));
        [u32v(off), u32v(d.len() as u64)]
    };

    let mut dyld = Vec::new();
    for (i, d) in ["REBASE-1", "BIND-123", "WEAK-123", "LAZY-123", "EXPORT-1"]
        .iter()
        .enumerate()
    {
        dyld.extend(add(m::LC_DYLD_INFO_ONLY.0, 8 + i * 8, false, d.as_bytes()));
    }
    cmds.push(lc_u32(m::LC_DYLD_INFO_ONLY.0, &dyld));
    for (cmd, d) in [
        (m::LC_DYLD_CHAINED_FIXUPS.0, "CHAINED-FIXUPS-01234567"),
        (m::LC_DYLD_EXPORTS_TRIE.0, "EXPORTS-TRIE-0123456789"),
        (m::LC_FUNCTION_STARTS.0, "FUNC-STARTS-SENT"),
        (m::LC_DATA_IN_CODE.0, "DICE-SENTINEL-12"),
    ] {
        cmds.push(lc_u32(cmd, &add(cmd, 8, false, d.as_bytes())));
    }

    let [sym_o, _] = add(m::LC_SYMTAB.0, 8, false, &[0x55; 32]);
    let [ind_o, _] = add(m::LC_DYSYMTAB.0, 56, false, b"INDIRECT");
    let [note_o, note_s] = add(m::LC_NOTE.0, 24, true, b"NOTE-SENTINEL-64");
    let strtab = if flags & UNALIGNED != 0 {
        "\0_main\0X"
    } else {
        "\0_main\0"
    };
    let [str_o, str_len] = add(m::LC_SYMTAB.0, 16, false, strtab.as_bytes());

    cmds.push(lc_u32(m::LC_SYMTAB.0, &[sym_o, 2, str_o, str_len]));
    let mut dysym = vec![0u8; 80];
    dysym[0..8].copy_from_slice(&le32(&[m::LC_DYSYMTAB.0, 80]));
    dysym[56..64].copy_from_slice(&le32(&[ind_o, 2]));
    cmds.push(dysym);
    let mut note = le32(&[m::LC_NOTE.0, 40]);
    note.extend(name16("thinpack.note"));
    note.extend(le64(&[u64::from(note_o), u64::from(note_s)]));
    cmds.push(note);
    let mut main = le32(&[m::LC_MAIN.0, 24]);
    main.extend(le64(&[ENTRYOFF, 0]));
    cmds.push(main);

    if flags & SIG != 0 {
        le.resize(le.len().next_multiple_of(16), 0);
        let off = u32v(le_off + le.len() as u64);
        let dummy = b"OLD-DUMMY-CODE-SIGNATURE-STRIPPED-0123456789";
        le.extend_from_slice(dummy);
        cmds.push(lc_u32(
            m::LC_CODE_SIGNATURE.0,
            &[off, u32v(dummy.len() as u64)],
        ));
    }
    (le, cmds, refs)
}

fn fixture(arch: Arch, pad: usize, flags: u8) -> (Vec<u8>, Vec<LeRef>) {
    let p = arch.2;
    let (dc_off, data_off, le_off) = (p, 2 * p, 3 * p);
    let (dc_vm, data_vm, le_vm) = (TEXT_VM + p, TEXT_VM + 2 * p, TEXT_VM + 4 * p);
    let (le, meta, refs) = build_linkedit(le_off, flags);
    let (le_sz, le_vmsz) = (le.len() as u64, (le.len() as u64).div_ceil(p).max(1) * p);

    let mut dc_s = vec![sect_cmd(
        "__got",
        "__DATA_CONST",
        dc_vm,
        16,
        u32v(dc_off),
        0,
    )];
    if flags & LEGACY != 0 {
        let (sec, seg) = (MACHO_PAYLOAD_SECTION, MACHO_PAYLOAD_SEGMENT);
        dc_s.push(sect_cmd(sec, seg, dc_vm + 16, 16, u32v(dc_off + 16), 0));
    }
    let data_s = [
        sect_cmd("__data", "__DATA", data_vm, 32, u32v(data_off), 0),
        sect_cmd("__bss", "__DATA", data_vm + p, 0x400, 0, 1), // S_ZEROFILL = 1
    ];
    let text_s = [sect_cmd("__text", "__TEXT", TEXT_VM, 64, 0, 0x8000_0000)];
    let mut cmds = vec![
        seg_cmd("__PAGEZERO", (0, TEXT_VM), (0, 0), 0, &[]),
        seg_cmd("__TEXT", (TEXT_VM, p), (0, p), 5, &text_s),
        seg_cmd("__DATA_CONST", (dc_vm, p), (dc_off, p), 1, &dc_s),
        seg_cmd("__DATA", (data_vm, 2 * p), (data_off, p), 3, &data_s),
        seg_cmd("__LINKEDIT", (le_vm, le_vmsz), (le_off, le_sz), 1, &[]),
    ];
    cmds.extend(meta);

    let sizeofcmds: usize = cmds.iter().map(Vec::len).sum();
    let text_off = (32 + sizeofcmds + pad + 15) & !15;
    assert!((text_off + 64) as u64 <= p);
    cmds[1][104..112].copy_from_slice(&(TEXT_VM + text_off as u64).to_le_bytes());
    cmds[1][120..124].copy_from_slice(&u32v(text_off as u64).to_le_bytes());

    let mut img = vec![0u8; usz(le_off + le_sz)];
    let (nc, sc) = (u32v(cmds.len() as u64), u32v(sizeofcmds as u64));
    let hdr = [m::MH_MAGIC_64, arch.0, arch.1, 2, nc, sc, 0x0020_0085, 0];
    img[..32].copy_from_slice(&le32(&hdr));
    let mut cur = 32;
    for c in &cmds {
        img[cur..cur + c.len()].copy_from_slice(c);
        cur += c.len();
    }
    img[text_off..text_off + 64].fill(0x90);
    img[usz(dc_off)..usz(dc_off) + 16].copy_from_slice(b"DATA-CONST-GOT!!");
    img[usz(data_off)..usz(data_off) + 32].copy_from_slice(b"WRITABLE-DATA-SEGMENT-BYTES-0123");
    img[usz(le_off)..usz(le_off) + le.len()].copy_from_slice(&le);
    (img, refs)
}

fn verify(out: &[u8], refs: &[LeRef], arch: Arch, payload: &[u8], ident: &str) {
    let (p, le_off, le_vm) = (arch.2, 3 * arch.2, TEXT_VM + 4 * arch.2);
    let delta = (payload.len() as u64).max(1).div_ceil(p) * p;
    let parsed = MachOFile64::<LittleEndian, _>::parse(out).expect("parse injected Mach-O");
    assert_eq!(parsed.architecture(), arch.3);
    assert_eq!(parsed.endianness(), Endianness::Little);

    let segs: Vec<_> = parsed.segments().collect();
    let names: Vec<_> = segs.iter().map(|s| s.name().unwrap().unwrap()).collect();
    let expected_segs = [
        "__PAGEZERO",
        "__TEXT",
        "__DATA_CONST",
        "__DATA",
        MACHO_INJECTED_SEGMENT,
        "__LINKEDIT",
    ];
    assert_eq!(names, expected_segs);

    let (tp, raw_tp) = (&segs[4], segs[4].macho_segment());
    assert_eq!(tp.address(), le_vm);
    assert_eq!(tp.size(), delta);
    assert_eq!(tp.file_range(), (le_off, delta));
    assert_eq!(raw_tp.maxprot.get(LittleEndian), m::VM_PROT_READ);
    assert_eq!(raw_tp.initprot.get(LittleEndian), m::VM_PROT_READ);

    let sect = parsed
        .sections()
        .find(|s| {
            s.name() == Ok(MACHO_PAYLOAD_SECTION)
                && s.segment_name() == Ok(Some(MACHO_INJECTED_SEGMENT))
        })
        .expect("__THINPACK,__thinpack");
    assert_eq!(sect.file_range(), Some((le_off, payload.len() as u64)));
    assert_eq!(sect.align(), 8);
    assert_eq!(sect.data().unwrap(), payload);
    assert!(
        out[usz(le_off) + payload.len()..usz(le_off + delta)]
            .iter()
            .all(|&b| b == 0)
    );
    assert_eq!(&out[usz(p)..usz(p) + 16], b"DATA-CONST-GOT!!");
    assert_eq!(
        &out[usz(2 * p)..usz(2 * p) + 32],
        b"WRITABLE-DATA-SEGMENT-BYTES-0123"
    );

    let (le, (new_off, new_sz)) = (&segs[5], segs[5].file_range());
    assert_eq!((le.address(), new_off), (le_vm + delta, le_off + delta));
    assert_eq!((new_off % p, le.address() % p), (0, 0));
    assert_eq!(new_off + new_sz, out.len() as u64);
    assert_eq!(le.size(), new_sz.div_ceil(p) * p);
    assert!(!out.windows(16).any(|w| w == b"OLD-DUMMY-CODE-S"));

    let (mut cur, mut code_sigs, mut seen_main) = (32usize, Vec::new(), false);
    let mut ok = vec![false; refs.len()];
    for _ in 0..u32_le(out, 16) {
        let (cmd, sz) = (u32_le(out, cur), u32_le(out, cur + 4) as usize);
        let raw = &out[cur..cur + sz];
        cur += sz;
        for ((rc, pos, is_u64, orig, data), hit) in refs.iter().zip(&mut ok) {
            if *rc == cmd {
                let got = if *is_u64 {
                    u64_le(raw, *pos)
                } else {
                    u64::from(u32_le(raw, *pos))
                };
                assert_eq!(got, orig + delta);
                assert_eq!(&out[usz(got)..usz(got) + data.len()], data.as_slice());
                *hit = true;
            }
        }
        if cmd == m::LC_MAIN.0 {
            assert_eq!(u64_le(raw, 8), ENTRYOFF);
            seen_main = true;
        } else if cmd == m::LC_CODE_SIGNATURE.0 {
            code_sigs.push((u32_le(raw, 8), u32_le(raw, 12)));
        }
    }
    assert_eq!(cur, 32 + u32_le(out, 20) as usize);
    assert!(seen_main && ok.into_iter().all(|v| v) && code_sigs.len() == 1);
    verify_sig(out, code_sigs[0].0, code_sigs[0].1, p, ident);
}

fn verify_sig(out: &[u8], sig_off: u32, sig_sz: u32, text_sz: u64, ident: &str) {
    assert_eq!(sig_off % 16, 0);
    assert_eq!(u64::from(sig_off) + u64::from(sig_sz), out.len() as u64);
    let sig = &out[sig_off as usize..];
    let be32 = |s: &[u8]| {
        s.as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_be_bytes(*c))
            .collect::<Vec<_>>()
    };
    let be64 = |s: &[u8]| {
        s.as_chunks::<8>()
            .0
            .iter()
            .map(|c| u64::from_be_bytes(*c))
            .collect::<Vec<_>>()
    };
    assert_eq!(be32(&sig[..20]), [0xfade_0cc0, sig_sz, 1, 0, 20]);

    let cd = &sig[20..];
    let ident_nul = [ident.as_bytes(), &[0]].concat();
    let hash_off = 88 + u32v(ident_nul.len() as u64);
    let (limit, n_slots) = (sig_off as usize, (sig_off as usize).div_ceil(4096));
    let cd_len = u32v(cd.len() as u64);
    assert_eq!(
        be32(&cd[..20]),
        [0xfade_0c02, cd_len, 0x0002_0400, 0x0002_0002, hash_off]
    );
    assert_eq!(be32(&cd[20..36]), [88, 0, u32v(n_slots as u64), sig_off]);
    assert_eq!(&cd[36..40], &[32, 2, 0, 12]);
    assert!(cd[40..64].iter().all(|&b| b == 0));
    assert_eq!(be64(&cd[64..88]), [0, text_sz, 1]);
    assert_eq!(&cd[88..hash_off as usize], ident_nul.as_slice());
    assert_eq!(hash_off as usize + n_slots * 32, cd.len());

    for slot in 0..n_slots {
        let (s, e) = (slot * 4096, ((slot + 1) * 4096).min(limit));
        let expected: [u8; 32] = Sha256::digest(&out[s..e]).into();
        let h = hash_off as usize + slot * 32;
        assert_eq!(&cd[h..h + 32], expected.as_slice(), "page {slot}");
    }
}

fn manifest_for(len: usize) -> Manifest {
    let (half, entry) = (len / 2, "/__thinpack__/main.js".to_owned());
    let ver = env!("CARGO_PKG_VERSION").to_owned();
    let template = Template {
        version: ver,
        backend: Backend::QuickJs,
        capabilities_hash: 0xdead_beef,
    };
    let files = vec![FileRecord {
        path: entry.clone(),
        offset: 0,
        length: u32v(half as u64),
    }];
    let assets = vec![AssetRecord {
        key: "data".into(),
        offset: half as u64,
        length: u32v((len - half) as u64),
    }];
    Manifest {
        entry,
        capabilities: vec!["console".into(), "process".into()],
        conditions: Vec::new(),
        template,
        files,
        formats: Vec::new(),
        assets,
        symlinks: Vec::new(),
        bytecode: Vec::new(),
        bytecode_cache: true,
    }
}

#[test]
fn injects_and_signs_arm64_and_x86_64_macho_binaries_with_all_linkedit_commands() {
    for (arch, name) in [(ARM64, "arm64-app"), (X86_64, "x86_64-app")] {
        for flags in [0, SIG, UNALIGNED, SIG | UNALIGNED] {
            let (tpl, refs) = fixture(arch, 0x400, flags);
            let payload = vec![0x42u8; usz(arch.2) + 137];
            let out = inject_macho_payload(&tpl, &payload, name).unwrap();
            verify(&out, &refs, arch, &payload, name);
        }
        let (tpl, refs) = fixture(arch, 0x400, SIG);
        let exact = vec![0x7fu8; usz(arch.2)];
        let out = inject_macho_payload(&tpl, &exact, "exact").unwrap();
        verify(&out, &refs, arch, &exact, "exact");
    }
}

#[test]
fn write_artifact_and_write_macho_artifact_roundtrip_and_atomic_overwrite() {
    let dir = TempDir::new();
    let blob: Vec<u8> = (0..48 * 1024)
        .map(|i| u8::try_from((i * 31 + 7) & 0xff).unwrap())
        .collect();
    let (manifest, half) = (manifest_for(blob.len()), blob.len() / 2);
    let (brotli, chunked) = (compress_brotli(&blob, 4), compress_chunked(&blob, 2));

    for (arch, name) in [(ARM64, "arm64"), (X86_64, "x86_64")] {
        let (tpl_bytes, refs) = fixture(arch, 0x400, SIG | UNALIGNED);
        let tpl = dir.0.join(format!("rt-{name}"));
        fs::write(&tpl, &tpl_bytes).unwrap();

        for (lbl, comp, enc) in [
            ("none", Compression::None, blob.as_slice()),
            ("brotli", Compression::Brotli, brotli.as_slice()),
            ("chunked", Compression::ChunkedBrotli, chunked.as_slice()),
        ] {
            let out_name = format!("packed-{name}-{lbl}");
            let out = dir.0.join(&out_name);
            let sz = write_artifact(&tpl, &manifest, enc, comp, &out).unwrap();
            let bytes = fs::read(&out).unwrap();
            let expected = assemble(&manifest, enc, comp).unwrap();
            assert_eq!(
                (sz.total, sz.payload),
                (bytes.len() as u64, expected.len() as u64)
            );
            verify(&bytes, &refs, arch, &expected, &out_name);

            let rm = read_manifest_from_executable(&out).unwrap().unwrap();
            assert_eq!(rm.encode().unwrap(), manifest.encode().unwrap());
            let mut file = fs::File::open(&out).unwrap();
            let (sum, len) =
                read_manifest_summary_from_file(&mut file, bytes.len() as u64).unwrap();
            assert_eq!(
                (len, sum.entry.as_str()),
                (expected.len() as u64, manifest.entry.as_str())
            );

            let pack = read_from_executable(&out).unwrap().unwrap();
            assert_eq!(pack.blob_len(), blob.len());
            assert_eq!(
                pack.slice_of(&pack.manifest.files[0]).as_deref(),
                Some(&blob[..half])
            );
            assert_eq!(pack.asset("data").as_deref(), Some(&blob[half..]));
        }

        // Direct atomic overwrite must create a fresh inode (avoids stale macOS vnode CS cache).
        let direct_name = format!("direct-{name}");
        let direct = dir.0.join(&direct_name);
        let assembled = assemble(&manifest, &blob, Compression::None).unwrap();
        fs::write(&direct, b"stale output bytes").unwrap();
        #[cfg(unix)]
        let old_ino = std::os::unix::fs::MetadataExt::ino(&fs::metadata(&direct).unwrap());
        let sz = write_macho_artifact(&tpl, &assembled, &direct).unwrap();
        #[cfg(unix)]
        assert_ne!(
            old_ino,
            std::os::unix::fs::MetadataExt::ino(&fs::metadata(&direct).unwrap())
        );
        let bytes = fs::read(&direct).unwrap();
        assert_eq!(
            (sz.payload, sz.total),
            (assembled.len() as u64, bytes.len() as u64)
        );
        verify(&bytes, &refs, arch, &assembled, &direct_name);
        let pack = read_from_executable(&direct).unwrap().unwrap();
        assert_eq!(
            pack.read_range(0..blob.len()).as_deref(),
            Some(blob.as_slice())
        );
    }
    let stray = fs::read_dir(&dir.0)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains(".thinpack-macho-"));
    assert!(!stray);
}

#[test]
fn rejects_insufficient_header_padding_and_malformed_templates_cleanly() {
    let dir = TempDir::new();
    let reject = |b: &[u8], needle: &str| {
        let err = inject_macho_payload(b, b"payload", "app")
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "expected `{needle}` in `{err}`");
    };

    let (tp, op) = (dir.0.join("tight"), dir.0.join("should-not-exist"));
    fs::write(&tp, fixture(ARM64, 0x20, SIG).0).unwrap();
    let err = write_macho_artifact(&tp, b"payload", &op)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("insufficient padding") && err.contains("-headerpad"),
        "{err}"
    );
    assert!(!op.exists());

    let valid = fixture(ARM64, 0x400, SIG).0;
    let once = inject_macho_payload(&valid, b"first", "app").unwrap();
    reject(&once, "__THINPACK");
    reject(&fixture(X86_64, 0x400, SIG | LEGACY).0, "__thinpack");

    let mut bad_cpu = valid.clone();
    bad_cpu[4..8].copy_from_slice(&0x0100_0012u32.to_le_bytes());
    reject(&bad_cpu, "unsupported Mach-O CPU");

    let mut bad_sig = valid;
    let mut cur = 32;
    for _ in 0..u32_le(&bad_sig, 16) {
        let (cmd, sz) = (u32_le(&bad_sig, cur), u32_le(&bad_sig, cur + 4) as usize);
        if cmd == m::LC_CODE_SIGNATURE.0 {
            bad_sig[cur + 8..cur + 12].copy_from_slice(&u32v(3 * ARM64.2).to_le_bytes());
        }
        cur += sz;
    }
    reject(&bad_sig, "extends past stripped __LINKEDIT");

    let mut unaligned = fixture(ARM64, 0x400, 0).0;
    let seg = unaligned
        .windows(10)
        .position(|w| w == b"__LINKEDIT")
        .unwrap()
        - 8;
    unaligned[seg + 40..seg + 48].copy_from_slice(&(3 * ARM64.2 - 0x100).to_le_bytes());
    reject(&unaligned, "aligned");
}
