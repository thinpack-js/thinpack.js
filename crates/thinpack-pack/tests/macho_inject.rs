#![allow(
    unused_crate_dependencies,
    reason = "integration tests leave library-only deps unused unless `encode` is enabled"
)]
#![cfg(feature = "encode")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use object::macho;
use object::read::macho::{MachHeader as _, MachOFile64};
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

static NEXT_TEMP_DIRECTORY: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let serial = NEXT_TEMP_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "thinpack-pack-macho-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create temporary directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy)]
struct ArchSpec {
    cputype: u32,
    cpusubtype: u32,
    page_size: u64,
    expected_arch: Architecture,
}

const ARM64: ArchSpec = ArchSpec {
    cputype: macho::CPU_TYPE_ARM64.0,
    cpusubtype: macho::CPU_SUBTYPE_ARM64_ALL.0,
    page_size: 0x4000,
    expected_arch: Architecture::Aarch64,
};

const X86_64: ArchSpec = ArchSpec {
    cputype: macho::CPU_TYPE_X86_64.0,
    cpusubtype: macho::CPU_SUBTYPE_X86_64_ALL.0,
    page_size: 0x1000,
    expected_arch: Architecture::X86_64,
};

#[derive(Clone, Copy)]
struct SyntheticOptions {
    arch: ArchSpec,
    header_pad: usize,
    with_existing_signature: bool,
    unaligned_linkedit_end: bool,
    with_legacy_thinpack_section: bool,
}

struct SyntheticTemplate {
    bytes: Vec<u8>,
    text_filesize: u64,
    data_const_fileoff: u64,
    data_fileoff: u64,
    old_linkedit_fileoff: u64,
    old_linkedit_vmaddr: u64,
    chained_fixups: (u32, Vec<u8>),
    exports_trie: (u32, Vec<u8>),
    function_starts: (u32, Vec<u8>),
    data_in_code: (u32, Vec<u8>),
    dyld_info: [(u32, Vec<u8>); 5],
    symtab_syms: (u32, Vec<u8>),
    symtab_strs: (u32, Vec<u8>),
    dysymtab_indirect: (u32, Vec<u8>),
    entryoff: u64,
}

fn push_name(out: &mut Vec<u8>, name: &str) {
    let mut buf = [0u8; 16];
    buf[..name.len()].copy_from_slice(name.as_bytes());
    out.extend_from_slice(&buf);
}

#[expect(
    clippy::too_many_arguments,
    reason = "Mach-O segment command fields are clearer explicit in test builder"
)]
fn build_segment_cmd(
    segname: &str,
    vmaddr: u64,
    vmsize: u64,
    fileoff: u64,
    filesize: u64,
    maxprot: u32,
    initprot: u32,
    sections: &[Vec<u8>],
) -> Vec<u8> {
    let cmdsize = 72 + sections.len() * 80;
    let mut cmd = Vec::with_capacity(cmdsize);
    cmd.extend_from_slice(&macho::LC_SEGMENT_64.0.to_le_bytes());
    cmd.extend_from_slice(&u32::try_from(cmdsize).unwrap().to_le_bytes());
    push_name(&mut cmd, segname);
    cmd.extend_from_slice(&vmaddr.to_le_bytes());
    cmd.extend_from_slice(&vmsize.to_le_bytes());
    cmd.extend_from_slice(&fileoff.to_le_bytes());
    cmd.extend_from_slice(&filesize.to_le_bytes());
    cmd.extend_from_slice(&maxprot.to_le_bytes());
    cmd.extend_from_slice(&initprot.to_le_bytes());
    cmd.extend_from_slice(&u32::try_from(sections.len()).unwrap().to_le_bytes());
    cmd.extend_from_slice(&0u32.to_le_bytes()); // flags
    for sect in sections {
        assert_eq!(sect.len(), 80);
        cmd.extend_from_slice(sect);
    }
    cmd
}

fn build_section(
    sectname: &str,
    segname: &str,
    addr: u64,
    size: u64,
    offset: u32,
    align: u32,
    flags: u32,
) -> Vec<u8> {
    let mut sect = Vec::with_capacity(80);
    push_name(&mut sect, sectname);
    push_name(&mut sect, segname);
    sect.extend_from_slice(&addr.to_le_bytes());
    sect.extend_from_slice(&size.to_le_bytes());
    sect.extend_from_slice(&offset.to_le_bytes());
    sect.extend_from_slice(&align.to_le_bytes());
    sect.extend_from_slice(&0u32.to_le_bytes()); // reloff
    sect.extend_from_slice(&0u32.to_le_bytes()); // nreloc
    sect.extend_from_slice(&flags.to_le_bytes());
    sect.extend_from_slice(&0u32.to_le_bytes()); // reserved1
    sect.extend_from_slice(&0u32.to_le_bytes()); // reserved2
    sect.extend_from_slice(&0u32.to_le_bytes()); // reserved3
    sect
}

fn build_linkedit_data_cmd(cmd_id: u32, dataoff: u32, datasize: u32) -> Vec<u8> {
    let mut cmd = Vec::with_capacity(16);
    cmd.extend_from_slice(&cmd_id.to_le_bytes());
    cmd.extend_from_slice(&16u32.to_le_bytes());
    cmd.extend_from_slice(&dataoff.to_le_bytes());
    cmd.extend_from_slice(&datasize.to_le_bytes());
    cmd
}

struct LinkeditFixture {
    bytes: Vec<u8>,
    chained_fixups: (u32, Vec<u8>),
    exports_trie: (u32, Vec<u8>),
    function_starts: (u32, Vec<u8>),
    data_in_code: (u32, Vec<u8>),
    dyld_info: [(u32, Vec<u8>); 5],
    symtab_syms: (u32, Vec<u8>),
    symtab_strs: (u32, Vec<u8>),
    dysymtab_indirect: (u32, Vec<u8>),
    old_sig: Option<(u32, u32)>,
}

fn build_linkedit_fixture(linkedit_fileoff: u64, opts: SyntheticOptions) -> LinkeditFixture {
    let mut linkedit = Vec::new();
    let mut append_le = |data: &[u8]| -> (u32, Vec<u8>) {
        let off = u32::try_from(linkedit_fileoff + linkedit.len() as u64).unwrap();
        linkedit.extend_from_slice(data);
        (off, data.to_vec())
    };
    let chained_fixups = append_le(b"CHAINED-FIXUPS-SENTINEL-DATA-0123456789ABCDEF!!");
    let exports_trie = append_le(b"EXPORTS-TRIE-SENTINEL-01234567");
    let function_starts = append_le(b"FUNC-STARTS-SENT");
    let data_in_code = append_le(b"DICE-SENTINEL-12");
    let dyld_rebase = append_le(b"REBASE-1");
    let dyld_bind = append_le(b"BIND-123");
    let dyld_weak = append_le(b"WEAK-123");
    let dyld_lazy = append_le(b"LAZY-123");
    let dyld_export = append_le(b"EXPORT-1");
    let symtab_syms = append_le(&[0x55u8; 32]); // 2 x 16-byte nlist_64
    let dysymtab_indirect = append_le(&[0xaa, 0xbb, 0xcc, 0xdd, 0x11, 0x22, 0x33, 0x44]); // 2 x u32
    let symtab_strs = append_le(if opts.unaligned_linkedit_end {
        b"\0_main\0_thinpack_entry\0X".as_slice()
    } else {
        b"\0_main\0_thinpack_entry\0".as_slice()
    });

    let old_sig = if opts.with_existing_signature {
        while !(linkedit_fileoff + linkedit.len() as u64).is_multiple_of(16) {
            linkedit.push(0);
        }
        let sig_off = u32::try_from(linkedit_fileoff + linkedit.len() as u64).unwrap();
        let dummy = b"OLD-DUMMY-CODE-SIGNATURE-BYTES-MUST-BE-STRIPPED-0123456789";
        linkedit.extend_from_slice(dummy);
        Some((sig_off, u32::try_from(dummy.len()).unwrap()))
    } else {
        None
    };

    LinkeditFixture {
        bytes: linkedit,
        chained_fixups,
        exports_trie,
        function_starts,
        data_in_code,
        dyld_info: [dyld_rebase, dyld_bind, dyld_weak, dyld_lazy, dyld_export],
        symtab_syms,
        symtab_strs,
        dysymtab_indirect,
        old_sig,
    }
}

fn push_metadata_commands(commands: &mut Vec<Vec<u8>>, le: &LinkeditFixture, entryoff: u64) {
    let mut dyld_info_cmd = Vec::with_capacity(48);
    dyld_info_cmd.extend_from_slice(&macho::LC_DYLD_INFO_ONLY.0.to_le_bytes());
    dyld_info_cmd.extend_from_slice(&48u32.to_le_bytes());
    for (off, data) in &le.dyld_info {
        dyld_info_cmd.extend_from_slice(&off.to_le_bytes());
        dyld_info_cmd.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    }
    commands.push(dyld_info_cmd);

    commands.push(build_linkedit_data_cmd(
        macho::LC_DYLD_CHAINED_FIXUPS.0,
        le.chained_fixups.0,
        u32::try_from(le.chained_fixups.1.len()).unwrap(),
    ));
    commands.push(build_linkedit_data_cmd(
        macho::LC_DYLD_EXPORTS_TRIE.0,
        le.exports_trie.0,
        u32::try_from(le.exports_trie.1.len()).unwrap(),
    ));
    commands.push(build_linkedit_data_cmd(
        macho::LC_FUNCTION_STARTS.0,
        le.function_starts.0,
        u32::try_from(le.function_starts.1.len()).unwrap(),
    ));
    commands.push(build_linkedit_data_cmd(
        macho::LC_DATA_IN_CODE.0,
        le.data_in_code.0,
        u32::try_from(le.data_in_code.1.len()).unwrap(),
    ));

    let mut symtab_cmd = Vec::with_capacity(24);
    symtab_cmd.extend_from_slice(&macho::LC_SYMTAB.0.to_le_bytes());
    symtab_cmd.extend_from_slice(&24u32.to_le_bytes());
    symtab_cmd.extend_from_slice(&le.symtab_syms.0.to_le_bytes());
    symtab_cmd.extend_from_slice(&2u32.to_le_bytes());
    symtab_cmd.extend_from_slice(&le.symtab_strs.0.to_le_bytes());
    symtab_cmd.extend_from_slice(&u32::try_from(le.symtab_strs.1.len()).unwrap().to_le_bytes());
    commands.push(symtab_cmd);

    let mut dysymtab_cmd = vec![0u8; 80];
    dysymtab_cmd[0..4].copy_from_slice(&macho::LC_DYSYMTAB.0.to_le_bytes());
    dysymtab_cmd[4..8].copy_from_slice(&80u32.to_le_bytes());
    dysymtab_cmd[56..60].copy_from_slice(&le.dysymtab_indirect.0.to_le_bytes());
    dysymtab_cmd[60..64].copy_from_slice(&2u32.to_le_bytes());
    commands.push(dysymtab_cmd);

    let mut main_cmd = Vec::with_capacity(24);
    main_cmd.extend_from_slice(&macho::LC_MAIN.0.to_le_bytes());
    main_cmd.extend_from_slice(&24u32.to_le_bytes());
    main_cmd.extend_from_slice(&entryoff.to_le_bytes());
    main_cmd.extend_from_slice(&0u64.to_le_bytes());
    commands.push(main_cmd);

    if let Some((sig_off, sig_size)) = le.old_sig {
        commands.push(build_linkedit_data_cmd(
            macho::LC_CODE_SIGNATURE.0,
            sig_off,
            sig_size,
        ));
    }
}

fn build_segment_commands(opts: SyntheticOptions, linkedit_filesize: u64) -> (Vec<Vec<u8>>, usize) {
    let page = opts.arch.page_size;
    let text_vmaddr = 0x1_0000_0000u64;
    let data_const_fileoff = page;
    let data_const_vmaddr = text_vmaddr + page;
    let data_fileoff = 2 * page;
    let data_vmaddr = text_vmaddr + 2 * page;
    let linkedit_fileoff = 3 * page;
    let linkedit_vmaddr = text_vmaddr + 4 * page;
    let linkedit_vmsize = linkedit_filesize.div_ceil(page).max(1) * page;

    let mut data_const_sects = vec![build_section(
        "__got",
        "__DATA_CONST",
        data_const_vmaddr,
        16,
        u32::try_from(data_const_fileoff).unwrap(),
        3,
        u32::from(macho::S_REGULAR.0),
    )];
    if opts.with_legacy_thinpack_section {
        data_const_sects.push(build_section(
            MACHO_PAYLOAD_SECTION,
            MACHO_PAYLOAD_SEGMENT,
            data_const_vmaddr + 16,
            16,
            u32::try_from(data_const_fileoff + 16).unwrap(),
            3,
            u32::from(macho::S_REGULAR.0),
        ));
    }
    let data_sects = vec![
        build_section(
            "__data",
            "__DATA",
            data_vmaddr,
            32,
            u32::try_from(data_fileoff).unwrap(),
            3,
            u32::from(macho::S_REGULAR.0),
        ),
        build_section(
            "__bss",
            "__DATA",
            data_vmaddr + page,
            0x400,
            0,
            3,
            u32::from(macho::S_ZEROFILL.0),
        ),
    ];

    let rx = (macho::VM_PROT_READ | macho::VM_PROT_EXECUTE).0;
    let rw = (macho::VM_PROT_READ | macho::VM_PROT_WRITE).0;
    let ro = macho::VM_PROT_READ.0;
    let text_flags = (macho::S_REGULAR | macho::S_ATTR_PURE_INSTRUCTIONS).0;
    let text_sect = build_section("__text", "__TEXT", text_vmaddr, 64, 0, 4, text_flags);

    let commands = vec![
        build_segment_cmd("__PAGEZERO", 0, text_vmaddr, 0, 0, 0, 0, &[]),
        build_segment_cmd("__TEXT", text_vmaddr, page, 0, page, rx, rx, &[text_sect]),
        build_segment_cmd(
            "__DATA_CONST",
            data_const_vmaddr,
            page,
            data_const_fileoff,
            page,
            ro,
            ro,
            &data_const_sects,
        ),
        build_segment_cmd(
            "__DATA",
            data_vmaddr,
            2 * page,
            data_fileoff,
            page,
            rw,
            rw,
            &data_sects,
        ),
        build_segment_cmd(
            "__LINKEDIT",
            linkedit_vmaddr,
            linkedit_vmsize,
            linkedit_fileoff,
            linkedit_filesize,
            ro,
            ro,
            &[],
        ),
    ];
    (commands, 1)
}

fn build_synthetic_macho(opts: SyntheticOptions) -> SyntheticTemplate {
    let page = opts.arch.page_size;
    let text_vmaddr = 0x1_0000_0000u64;
    let data_const_fileoff = page;
    let data_fileoff = 2 * page;
    let linkedit_fileoff = 3 * page;
    let linkedit_vmaddr = text_vmaddr + 4 * page;
    let entryoff = 0xc00u64;

    let le = build_linkedit_fixture(linkedit_fileoff, opts);
    let linkedit_filesize = le.bytes.len() as u64;
    let (mut commands, text_cmd_index) = build_segment_commands(opts, linkedit_filesize);
    push_metadata_commands(&mut commands, &le, entryoff);

    let sizeofcmds: usize = commands.iter().map(Vec::len).sum();
    let text_sec_offset = (32 + sizeofcmds + opts.header_pad + 15) & !15;
    assert!((text_sec_offset + 64) as u64 <= page);
    commands[text_cmd_index][72 + 32..72 + 40]
        .copy_from_slice(&(text_vmaddr + text_sec_offset as u64).to_le_bytes());
    commands[text_cmd_index][72 + 48..72 + 52]
        .copy_from_slice(&u32::try_from(text_sec_offset).unwrap().to_le_bytes());

    let mut image = vec![0u8; usize::try_from(linkedit_fileoff + linkedit_filesize).unwrap()];
    image[0..4].copy_from_slice(&macho::MH_MAGIC_64.to_le_bytes());
    image[4..8].copy_from_slice(&opts.arch.cputype.to_le_bytes());
    image[8..12].copy_from_slice(&opts.arch.cpusubtype.to_le_bytes());
    image[12..16].copy_from_slice(&macho::MH_EXECUTE.0.to_le_bytes());
    image[16..20].copy_from_slice(&u32::try_from(commands.len()).unwrap().to_le_bytes());
    image[20..24].copy_from_slice(&u32::try_from(sizeofcmds).unwrap().to_le_bytes());
    image[24..28].copy_from_slice(
        &(macho::MH_NOUNDEFS | macho::MH_DYLDLINK | macho::MH_PIE)
            .0
            .to_le_bytes(),
    );

    let mut cursor = 32;
    for cmd in &commands {
        image[cursor..cursor + cmd.len()].copy_from_slice(cmd);
        cursor += cmd.len();
    }
    image[text_sec_offset..text_sec_offset + 64].fill(0x90);
    let const_off = usize::try_from(data_const_fileoff).unwrap();
    image[const_off..const_off + 16].copy_from_slice(b"DATA-CONST-GOT!!");
    let writable_off = usize::try_from(data_fileoff).unwrap();
    image[writable_off..writable_off + 32].copy_from_slice(b"WRITABLE-DATA-SEGMENT-BYTES-0123");
    let le_start = usize::try_from(linkedit_fileoff).unwrap();
    image[le_start..le_start + le.bytes.len()].copy_from_slice(&le.bytes);

    SyntheticTemplate {
        bytes: image,
        text_filesize: page,
        data_const_fileoff,
        data_fileoff,
        old_linkedit_fileoff: linkedit_fileoff,
        old_linkedit_vmaddr: linkedit_vmaddr,
        chained_fixups: le.chained_fixups,
        exports_trie: le.exports_trie,
        function_starts: le.function_starts,
        data_in_code: le.data_in_code,
        dyld_info: le.dyld_info,
        symtab_syms: le.symtab_syms,
        symtab_strs: le.symtab_strs,
        dysymtab_indirect: le.dysymtab_indirect,
        entryoff,
    }
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn read_u64_le(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn read_u32_be(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn read_u64_be(bytes: &[u8], offset: usize) -> u64 {
    u64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn verify_injected_macho(
    output: &[u8],
    template: &SyntheticTemplate,
    arch: ArchSpec,
    payload: &[u8],
    expected_ident: &str,
) {
    let expected_delta = (payload.len() as u64).max(1).div_ceil(arch.page_size) * arch.page_size;
    let parsed = verify_segments_and_sections(output, template, arch, payload, expected_delta);
    let (sig_off, sig_size) = verify_load_commands(output, &parsed, template, expected_delta);
    verify_code_signature(
        output,
        sig_off,
        sig_size,
        template.text_filesize,
        expected_ident,
    );
}

fn verify_segments_and_sections<'a>(
    output: &'a [u8],
    template: &SyntheticTemplate,
    arch: ArchSpec,
    payload: &[u8],
    expected_delta: u64,
) -> MachOFile64<'a, LittleEndian, &'a [u8]> {
    let parsed =
        MachOFile64::<LittleEndian, _>::parse(output).expect("object parses injected Mach-O");
    assert_eq!(parsed.architecture(), arch.expected_arch);
    assert_eq!(parsed.endianness(), Endianness::Little);

    let segments: Vec<_> = parsed.segments().collect();
    let seg_names: Vec<_> = segments
        .iter()
        .map(|seg| seg.name().unwrap().unwrap())
        .collect();
    assert_eq!(
        seg_names,
        [
            "__PAGEZERO",
            "__TEXT",
            "__DATA_CONST",
            "__DATA",
            MACHO_INJECTED_SEGMENT,
            "__LINKEDIT",
        ]
    );

    let thinpack_seg = &segments[4];
    assert_eq!(thinpack_seg.address(), template.old_linkedit_vmaddr);
    assert_eq!(thinpack_seg.size(), expected_delta);
    assert_eq!(
        thinpack_seg.file_range(),
        (template.old_linkedit_fileoff, expected_delta)
    );
    assert_eq!(
        thinpack_seg.macho_segment().maxprot.get(LittleEndian),
        macho::VM_PROT_READ
    );
    assert_eq!(
        thinpack_seg.macho_segment().initprot.get(LittleEndian),
        macho::VM_PROT_READ
    );

    let thinpack_section = parsed
        .sections()
        .find(|sec| {
            sec.name() == Ok(MACHO_PAYLOAD_SECTION)
                && sec.segment_name() == Ok(Some(MACHO_INJECTED_SEGMENT))
        })
        .expect("injected __THINPACK,__thinpack section");
    assert_eq!(
        thinpack_section.file_range(),
        Some((template.old_linkedit_fileoff, payload.len() as u64))
    );
    assert_eq!(thinpack_section.align(), 8);
    assert_eq!(thinpack_section.data().unwrap(), payload);

    let pad_start = usize::try_from(template.old_linkedit_fileoff).unwrap() + payload.len();
    let pad_end = usize::try_from(template.old_linkedit_fileoff + expected_delta).unwrap();
    assert!(output[pad_start..pad_end].iter().all(|&byte| byte == 0));

    let const_off = usize::try_from(template.data_const_fileoff).unwrap();
    assert_eq!(&output[const_off..const_off + 16], b"DATA-CONST-GOT!!");
    let writable_off = usize::try_from(template.data_fileoff).unwrap();
    assert_eq!(
        &output[writable_off..writable_off + 32],
        b"WRITABLE-DATA-SEGMENT-BYTES-0123"
    );

    let linkedit_seg = &segments[5];
    let expected_le_fileoff = template.old_linkedit_fileoff + expected_delta;
    let expected_le_vmaddr = template.old_linkedit_vmaddr + expected_delta;
    assert_eq!(linkedit_seg.address(), expected_le_vmaddr);
    assert_eq!(expected_le_fileoff % arch.page_size, 0);
    assert_eq!(expected_le_vmaddr % arch.page_size, 0);
    let (le_fileoff, le_filesize) = linkedit_seg.file_range();
    assert_eq!(le_fileoff, expected_le_fileoff);
    assert_eq!(le_fileoff + le_filesize, output.len() as u64);
    assert_eq!(
        linkedit_seg.size(),
        le_filesize.div_ceil(arch.page_size) * arch.page_size
    );
    assert!(
        !output
            .windows(16)
            .any(|window| window == b"OLD-DUMMY-CODE-S"),
        "existing signature bytes must be stripped"
    );
    parsed
}

fn verify_load_commands<'a>(
    output: &[u8],
    parsed: &MachOFile64<'a, LittleEndian, &'a [u8]>,
    template: &SyntheticTemplate,
    expected_delta: u64,
) -> (u32, u32) {
    let header = parsed.macho_header();
    let ncmds = header.ncmds(LittleEndian) as usize;
    let sizeofcmds = header.sizeofcmds(LittleEndian) as usize;
    let delta_u32 = u32::try_from(expected_delta).unwrap();

    let mut cursor = 32usize;
    let mut code_sigs = Vec::new();
    let mut seen = [false; 8];

    for _ in 0..ncmds {
        let cmd = read_u32_le(output, cursor);
        let cmdsize = read_u32_le(output, cursor + 4) as usize;
        let raw = &output[cursor..cursor + cmdsize];
        cursor += cmdsize;

        let check_slice = |off: u32, expected: &(u32, Vec<u8>)| {
            assert_eq!(off, expected.0 + delta_u32);
            let start = off as usize;
            assert_eq!(
                &output[start..start + expected.1.len()],
                expected.1.as_slice()
            );
        };

        match macho::LoadCommandType(cmd) {
            macho::LC_DYLD_CHAINED_FIXUPS => {
                check_slice(read_u32_le(raw, 8), &template.chained_fixups);
                seen[0] = true;
            }
            macho::LC_DYLD_EXPORTS_TRIE => {
                check_slice(read_u32_le(raw, 8), &template.exports_trie);
                seen[1] = true;
            }
            macho::LC_FUNCTION_STARTS => {
                check_slice(read_u32_le(raw, 8), &template.function_starts);
                seen[2] = true;
            }
            macho::LC_DATA_IN_CODE => {
                check_slice(read_u32_le(raw, 8), &template.data_in_code);
                seen[3] = true;
            }
            macho::LC_SYMTAB => {
                check_slice(read_u32_le(raw, 8), &template.symtab_syms);
                check_slice(read_u32_le(raw, 16), &template.symtab_strs);
                seen[4] = true;
            }
            macho::LC_DYSYMTAB => {
                check_slice(read_u32_le(raw, 56), &template.dysymtab_indirect);
                seen[5] = true;
            }
            macho::LC_DYLD_INFO_ONLY => {
                for (index, expected) in template.dyld_info.iter().enumerate() {
                    check_slice(read_u32_le(raw, 8 + index * 8), expected);
                }
                seen[6] = true;
            }
            macho::LC_MAIN => {
                assert_eq!(read_u64_le(raw, 8), template.entryoff);
                seen[7] = true;
            }
            macho::LC_CODE_SIGNATURE => {
                code_sigs.push((read_u32_le(raw, 8), read_u32_le(raw, 12)));
            }
            _ => {}
        }
    }
    assert_eq!(cursor, 32 + sizeofcmds);
    assert!(
        seen.into_iter().all(|flag| flag),
        "all expected load commands present"
    );
    assert_eq!(code_sigs.len(), 1, "exactly one LC_CODE_SIGNATURE");
    code_sigs[0]
}

fn verify_code_signature(
    output: &[u8],
    sig_off: u32,
    sig_size: u32,
    text_filesize: u64,
    expected_ident: &str,
) {
    assert_eq!(
        sig_off % 16,
        0,
        "LC_CODE_SIGNATURE dataoff must be 16-byte aligned"
    );
    assert_eq!(
        u64::from(sig_off) + u64::from(sig_size),
        output.len() as u64
    );

    let sig = &output[sig_off as usize..];
    assert_eq!(sig.len(), sig_size as usize);

    assert_eq!(read_u32_be(sig, 0), 0xfade_0cc0); // CSMAGIC_EMBEDDED_SIGNATURE
    assert_eq!(read_u32_be(sig, 4), sig_size);
    assert_eq!(read_u32_be(sig, 8), 1); // count = 1
    assert_eq!(read_u32_be(sig, 12), 0); // CSSLOT_CODEDIRECTORY
    let cd_offset = read_u32_be(sig, 16) as usize;
    assert_eq!(cd_offset, 20);

    let cd = &sig[cd_offset..];
    assert_eq!(read_u32_be(cd, 0), 0xfade_0c02); // CSMAGIC_CODEDIRECTORY
    let cd_len = read_u32_be(cd, 4) as usize;
    assert_eq!(cd_len, cd.len());
    assert_eq!(read_u32_be(cd, 8), 0x0002_0400); // CS_SUPPORTSEXECSEG
    assert_eq!(read_u32_be(cd, 12), 0x0002_0002); // CS_ADHOC | CS_LINKER_SIGNED
    let hash_offset = read_u32_be(cd, 16) as usize;
    let ident_offset = read_u32_be(cd, 20) as usize;
    assert_eq!(ident_offset, 88);
    assert_eq!(read_u32_be(cd, 24), 0); // nSpecialSlots
    let n_code_slots = read_u32_be(cd, 28) as usize;
    let code_limit = read_u32_be(cd, 32) as usize;
    assert_eq!(code_limit, sig_off as usize);
    assert_eq!(cd[36], 32); // SHA-256 hashSize
    assert_eq!(cd[37], 2); // CS_HASHTYPE_SHA256
    assert_eq!(cd[38], 0); // platform
    assert_eq!(cd[39], 12); // log2(4096) = 12
    assert_eq!(read_u32_be(cd, 40), 0); // spare2
    assert_eq!(read_u32_be(cd, 44), 0); // scatterOffset
    assert_eq!(read_u32_be(cd, 48), 0); // teamOffset
    assert_eq!(read_u32_be(cd, 52), 0); // spare3
    assert_eq!(read_u64_be(cd, 56), 0); // codeLimit64
    assert_eq!(read_u64_be(cd, 64), 0); // execSegBase
    assert_eq!(read_u64_be(cd, 72), text_filesize); // execSegLimit
    assert_eq!(read_u64_be(cd, 80), 1); // CS_EXECSEG_MAIN_BINARY

    let expected_ident_bytes = [expected_ident.as_bytes(), &[0u8]].concat();
    assert_eq!(
        &cd[ident_offset..ident_offset + expected_ident_bytes.len()],
        expected_ident_bytes.as_slice()
    );
    assert_eq!(hash_offset, ident_offset + expected_ident_bytes.len());

    let page_size = 1usize << cd[39];
    assert_eq!(n_code_slots, code_limit.div_ceil(page_size));
    assert_eq!(hash_offset + n_code_slots * 32, cd_len);

    for slot in 0..n_code_slots {
        let start = slot * page_size;
        let end = (start + page_size).min(code_limit);
        let expected_hash: [u8; 32] = Sha256::digest(&output[start..end]).into();
        let stored_hash = &cd[hash_offset + slot * 32..hash_offset + (slot + 1) * 32];
        assert_eq!(
            stored_hash,
            expected_hash.as_slice(),
            "SHA-256 page hash mismatch at slot {slot} ({start:#x}..{end:#x})"
        );
    }
}

fn fixture_manifest(blob_len: usize) -> Manifest {
    let half = blob_len / 2;
    Manifest {
        entry: "/__thinpack__/main.js".to_owned(),
        capabilities: vec!["console".to_owned(), "process".to_owned()],
        conditions: Vec::new(),
        template: Template {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            backend: Backend::QuickJs,
            capabilities_hash: 0xdead_beef,
        },
        files: vec![FileRecord {
            path: "/__thinpack__/main.js".to_owned(),
            offset: 0,
            length: u32::try_from(half).unwrap(),
        }],
        formats: Vec::new(),
        assets: vec![AssetRecord {
            key: "data".to_owned(),
            offset: u64::try_from(half).unwrap(),
            length: u32::try_from(blob_len - half).unwrap(),
        }],
        bytecode_cache: true,
    }
}

#[test]
fn injects_and_signs_arm64_and_x86_64_macho_binaries_with_all_linkedit_commands() {
    for (arch, name) in [(ARM64, "arm64-app"), (X86_64, "x86_64-app")] {
        for with_existing_signature in [true, false] {
            for unaligned_linkedit_end in [false, true] {
                let template = build_synthetic_macho(SyntheticOptions {
                    arch,
                    header_pad: 0x400,
                    with_existing_signature,
                    unaligned_linkedit_end,
                    with_legacy_thinpack_section: false,
                });
                let payload = vec![0x42u8; usize::try_from(arch.page_size).unwrap() + 137];
                let injected = inject_macho_payload(&template.bytes, &payload, name)
                    .expect("inject payload into synthetic Mach-O");
                verify_injected_macho(&injected, &template, arch, &payload, name);
            }
        }
    }
}

#[test]
fn handles_exact_page_multiple_payload_without_extra_padding_page() {
    for arch in [ARM64, X86_64] {
        let template = build_synthetic_macho(SyntheticOptions {
            arch,
            header_pad: 0x400,
            with_existing_signature: true,
            unaligned_linkedit_end: false,
            with_legacy_thinpack_section: false,
        });
        let exact_page_payload = vec![0x7fu8; usize::try_from(arch.page_size).unwrap()];
        let injected = inject_macho_payload(&template.bytes, &exact_page_payload, "exact")
            .expect("inject page-sized payload");
        verify_injected_macho(&injected, &template, arch, &exact_page_payload, "exact");
    }
}

#[test]
fn write_artifact_and_write_macho_artifact_roundtrip_across_compression_modes() {
    let dir = TempDir::new();
    let blob: Vec<u8> = (0..48 * 1024)
        .map(|i| u8::try_from((i * 31 + 7) & 0xff).unwrap())
        .collect();
    let manifest = fixture_manifest(blob.len());

    for (arch, arch_name) in [(ARM64, "arm64"), (X86_64, "x86_64")] {
        let template = build_synthetic_macho(SyntheticOptions {
            arch,
            header_pad: 0x400,
            with_existing_signature: true,
            unaligned_linkedit_end: true,
            with_legacy_thinpack_section: false,
        });
        let template_path = dir.path().join(format!("thinpack-rt-{arch_name}"));
        fs::write(&template_path, &template.bytes).expect("write template");

        for (label, compression, encoded_blob) in [
            ("none", Compression::None, blob.clone()),
            ("brotli", Compression::Brotli, compress_brotli(&blob, 4)),
            (
                "chunked",
                Compression::ChunkedBrotli,
                compress_chunked(&blob, 2),
            ),
        ] {
            let output_name = format!("packed-{arch_name}-{label}");
            let output_path = dir.path().join(&output_name);
            let size = write_artifact(
                &template_path,
                &manifest,
                &encoded_blob,
                compression,
                &output_path,
            )
            .expect("write_artifact auto-dispatches Mach-O");

            let output_bytes = fs::read(&output_path).expect("read packed Mach-O");
            assert_eq!(size.total, output_bytes.len() as u64);

            let expected_payload =
                assemble(&manifest, &encoded_blob, compression).expect("assemble expected payload");
            assert_eq!(size.payload, expected_payload.len() as u64);
            verify_injected_macho(
                &output_bytes,
                &template,
                arch,
                &expected_payload,
                &output_name,
            );

            // Round-trip through every thinpack-pack reader API.
            let read_manifest = read_manifest_from_executable(&output_path)
                .expect("read Mach-O manifest")
                .expect("Mach-O has manifest");
            assert_eq!(read_manifest.encode().unwrap(), manifest.encode().unwrap());

            let mut file = fs::File::open(&output_path).unwrap();
            let (summary_manifest, summary_len) =
                read_manifest_summary_from_file(&mut file, output_bytes.len() as u64)
                    .expect("read Mach-O summary");
            assert_eq!(summary_len, expected_payload.len() as u64);
            assert_eq!(summary_manifest.entry, manifest.entry);

            let pack = read_from_executable(&output_path)
                .expect("read Mach-O pack")
                .expect("Mach-O has pack");
            assert_eq!(pack.blob_len(), blob.len());
            assert_eq!(
                pack.slice_of(&pack.manifest.files[0]).as_deref(),
                Some(&blob[..blob.len() / 2])
            );
            assert_eq!(pack.asset("data").as_deref(), Some(&blob[blob.len() / 2..]));
        }
    }
}

#[test]
fn write_macho_artifact_overwrites_atomically_with_fresh_inode() {
    let dir = TempDir::new();
    let blob: Vec<u8> = (0..16 * 1024)
        .map(|i| u8::try_from((i * 17 + 3) & 0xff).unwrap())
        .collect();
    let manifest = fixture_manifest(blob.len());
    let assembled = assemble(&manifest, &blob, Compression::None).unwrap();

    for (arch, arch_name) in [(ARM64, "arm64"), (X86_64, "x86_64")] {
        let template = build_synthetic_macho(SyntheticOptions {
            arch,
            header_pad: 0x400,
            with_existing_signature: true,
            unaligned_linkedit_end: true,
            with_legacy_thinpack_section: false,
        });
        let template_path = dir.path().join(format!("thinpack-rt-{arch_name}"));
        fs::write(&template_path, &template.bytes).expect("write template");

        let direct_name = format!("direct-{arch_name}");
        let direct_path = dir.path().join(&direct_name);
        fs::write(&direct_path, b"stale output bytes").expect("seed existing output");
        #[cfg(unix)]
        let old_inode = std::os::unix::fs::MetadataExt::ino(&fs::metadata(&direct_path).unwrap());

        let direct_size = write_macho_artifact(&template_path, &assembled, &direct_path)
            .expect("write_macho_artifact overwrites atomically");
        #[cfg(unix)]
        {
            let new_inode =
                std::os::unix::fs::MetadataExt::ino(&fs::metadata(&direct_path).unwrap());
            assert_ne!(
                old_inode, new_inode,
                "atomic Mach-O write must create a fresh inode to avoid stale macOS vnode cs cache"
            );
        }
        let direct_bytes = fs::read(&direct_path).unwrap();
        assert_eq!(direct_size.payload, assembled.len() as u64);
        assert_eq!(direct_size.total, direct_bytes.len() as u64);
        verify_injected_macho(&direct_bytes, &template, arch, &assembled, &direct_name);
        let pack = read_from_executable(&direct_path).unwrap().unwrap();
        assert_eq!(
            pack.read_range(0..blob.len()).as_deref(),
            Some(blob.as_slice())
        );
    }

    let leftovers: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .contains(".thinpack-macho-")
        })
        .collect();
    assert!(leftovers.is_empty(), "stray temp files: {leftovers:?}");
}

#[test]
fn rejects_insufficient_header_padding_and_malformed_templates_cleanly() {
    let dir = TempDir::new();

    // 1. Default lld 0x20 headerpad is too small for the 152-byte __THINPACK segment command.
    let tight = build_synthetic_macho(SyntheticOptions {
        arch: ARM64,
        header_pad: 0x20,
        with_existing_signature: true,
        unaligned_linkedit_end: false,
        with_legacy_thinpack_section: false,
    });
    let tight_path = dir.path().join("tight-template");
    let output_path = dir.path().join("should-not-exist");
    fs::write(&tight_path, &tight.bytes).unwrap();
    let error = write_macho_artifact(&tight_path, b"payload", &output_path)
        .expect_err("insufficient header pad must fail")
        .to_string();
    assert!(error.contains("insufficient padding"), "{error}");
    assert!(error.contains("-headerpad"), "{error}");
    assert!(
        !output_path.exists(),
        "failed Mach-O write must not create output"
    );

    // 2. Reject injecting into a Mach-O that already has __THINPACK.
    let valid = build_synthetic_macho(SyntheticOptions {
        arch: ARM64,
        header_pad: 0x400,
        with_existing_signature: true,
        unaligned_linkedit_end: false,
        with_legacy_thinpack_section: false,
    });
    let once = inject_macho_payload(&valid.bytes, b"first", "app").unwrap();
    let double_err = inject_macho_payload(&once, b"second", "app")
        .expect_err("double injection must fail")
        .to_string();
    assert!(double_err.contains("__THINPACK"), "{double_err}");

    // 3. Reject injecting into a template that already has legacy __DATA_CONST,__thinpack.
    let legacy = build_synthetic_macho(SyntheticOptions {
        arch: X86_64,
        header_pad: 0x400,
        with_existing_signature: true,
        unaligned_linkedit_end: false,
        with_legacy_thinpack_section: true,
    });
    let legacy_err = inject_macho_payload(&legacy.bytes, b"payload", "app")
        .expect_err("template with legacy __thinpack section must fail")
        .to_string();
    assert!(legacy_err.contains("__thinpack"), "{legacy_err}");

    // 4. Reject unsupported CPU architecture.
    let mut bad_cpu = valid.bytes.clone();
    bad_cpu[4..8].copy_from_slice(&0x0100_0012u32.to_le_bytes()); // CPU_TYPE_POWERPC64
    let cpu_err = inject_macho_payload(&bad_cpu, b"payload", "app")
        .expect_err("unsupported CPU must fail")
        .to_string();
    assert!(cpu_err.contains("unsupported Mach-O CPU"), "{cpu_err}");

    // 5. Reject template where existing LC_CODE_SIGNATURE precedes other __LINKEDIT data.
    let mut bad_sig = valid.bytes;
    let ncmds = read_u32_le(&bad_sig, 16) as usize;
    let mut cursor = 32;
    for _ in 0..ncmds {
        let cmd = read_u32_le(&bad_sig, cursor);
        let cmdsize = read_u32_le(&bad_sig, cursor + 4) as usize;
        if cmd == macho::LC_CODE_SIGNATURE.0 {
            // Point existing code signature at the very start of __LINKEDIT so LC_SYMTAB lies past it.
            let start = u32::try_from(valid.old_linkedit_fileoff).unwrap();
            bad_sig[cursor + 8..cursor + 12].copy_from_slice(&start.to_le_bytes());
        }
        cursor += cmdsize;
    }
    let sig_err = inject_macho_payload(&bad_sig, b"payload", "app")
        .expect_err("non-trailing LC_CODE_SIGNATURE must fail")
        .to_string();
    assert!(
        sig_err.contains("extends past stripped __LINKEDIT"),
        "{sig_err}"
    );

    // 6. Reject template with unaligned __LINKEDIT fileoff.
    let valid2 = build_synthetic_macho(SyntheticOptions {
        arch: ARM64,
        header_pad: 0x400,
        with_existing_signature: false,
        unaligned_linkedit_end: false,
        with_legacy_thinpack_section: false,
    });
    let mut unaligned = valid2.bytes;
    let le_pos = unaligned
        .windows(10)
        .position(|window| window == b"__LINKEDIT")
        .expect("__LINKEDIT command");
    let seg_start = le_pos - 8;
    let bad_fileoff = valid2.old_linkedit_fileoff - 0x100;
    unaligned[seg_start + 40..seg_start + 48].copy_from_slice(&bad_fileoff.to_le_bytes());
    let align_err = inject_macho_payload(&unaligned, b"payload", "app")
        .expect_err("unaligned __LINKEDIT must fail")
        .to_string();
    assert!(align_err.contains("aligned"), "{align_err}");
}
