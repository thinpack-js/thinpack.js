use std::fs::{self, File};
use std::io::Write as _;
use std::path::PathBuf;

use thinpack_pack::Backend;

use crate::build;

use super::elf::{
    glibc_requirement_from_bytes, parse_glibc_requirement, parse_version, version_text,
};
use super::{Config, HashingWriter, distribution_files};

#[test]
fn windows_archive_keeps_the_published_asset_label() {
    let config = Config {
        backend: Backend::QuickJs,
        target: "x86_64-pc-windows-gnullvm".to_owned(),
        out: PathBuf::new(),
        skip_verify: false,
    };
    assert_eq!(
        config.stem(),
        concat!(
            "thinpack-",
            env!("CARGO_PKG_VERSION"),
            "-x86_64-pc-windows-msvc"
        ),
    );
    assert_eq!(config.file_name("thinpack", true), "thinpack.exe");
}

#[test]
fn ignores_libstdcxx_and_unnumbered_versions() {
    assert_eq!(parse_glibc_requirement("GLIBC_2.38"), Some((2, 38, 0)));
    assert_eq!(parse_glibc_requirement("GLIBC_2.2.5"), Some((2, 2, 5)));
    assert_eq!(parse_glibc_requirement("GLIBC_PRIVATE"), None);
    assert_eq!(parse_glibc_requirement("GLIBCXX_3.4.30"), None);
    assert_eq!(parse_glibc_requirement("GCC_3.0"), None);
}

#[test]
fn compares_glibc_versions_by_component() {
    assert_eq!(parse_version("2.2.5"), Some((2, 2, 5)));
    assert!(parse_version("2.40").unwrap() > parse_version("2.9").unwrap());
    assert_eq!(version_text((2, 2, 5)), "2.2.5");
    assert_eq!(version_text((2, 38, 0)), "2.38");
    assert_eq!(parse_version("2"), None);
}

#[test]
fn rejects_non_elf_bytes_when_measuring_glibc() {
    assert!(glibc_requirement_from_bytes(b"not an ELF binary").is_err());
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn reads_glibc_requirement_directly_from_elf_verneed() {
    let exe = std::env::current_exe().expect("locate test binary");
    let version = super::elf::glibc_requirement(&exe)
        .expect("parse ELF .gnu.version_r")
        .expect("linux-gnu binary requires glibc");
    assert!(version >= (2, 2, 5), "unexpected glibc version {version:?}");
}

#[test]
fn hashing_writer_matches_streaming_sha256_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.bin");
    let payload = b"thinpack release archive payload ".repeat(4096);
    let mut writer = HashingWriter::new(File::create(&path).unwrap());
    writer.write_all(&payload).unwrap();
    writer.flush().unwrap();
    let (written, digest) = writer.finish();

    assert_eq!(written, payload.len() as u64);
    assert_eq!(digest, build::sha256_file(&path).unwrap());
}

#[test]
fn distribution_files_lists_sorted_regular_files_and_rejects_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let stage = dir.path();
    fs::create_dir_all(stage.join("link-kit/lib")).unwrap();
    fs::create_dir_all(stage.join("host/bin")).unwrap();
    fs::write(stage.join("link-kit/kit.json"), "{}").unwrap();
    fs::write(stage.join("link-kit/lib/a.a"), "lib").unwrap();
    fs::write(stage.join("host/bin/lld"), "bin").unwrap();

    assert_eq!(
        distribution_files(stage).unwrap(),
        vec![
            PathBuf::from("host/bin/lld"),
            PathBuf::from("link-kit/kit.json"),
            PathBuf::from("link-kit/lib/a.a"),
        ]
    );

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            stage.join("link-kit/kit.json"),
            stage.join("link-kit/extra-link"),
        )
        .unwrap();
        let error = distribution_files(stage)
            .expect_err("symlinks in the distribution must fail")
            .to_string();
        assert!(error.contains("unexpected distribution entry"), "{error}");
    }
}

/// `install.sh` against a release directory served over `file://`. The stubbed `uname` and
/// `ldd` put the host's libc to the test instead of whatever built the suite.
#[cfg(unix)]
mod installer {
    use std::fmt::Write as _;
    use std::fs::{self, File};
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;
    use std::process::{Command, Output};

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use tar::{Builder, EntryType, Header};
    use tempfile::TempDir;

    use crate::build;

    use super::super::{Asset, Release};

    const VERSION: &str = env!("CARGO_PKG_VERSION");
    const GNU: &str = "x86_64-unknown-linux-gnu";
    const MUSL: &str = "x86_64-unknown-linux-musl";
    const DARWIN: &str = "aarch64-apple-darwin";

    #[derive(Clone, Copy)]
    struct Host {
        system: &'static str,
        machine: &'static str,
        ldd: Option<&'static str>,
    }

    const GLIBC_HOST: Host = Host {
        system: "Linux",
        machine: "x86_64",
        ldd: Some("ldd (Ubuntu GLIBC 2.39-0ubuntu8.3) 2.39"),
    };
    const MUSL_HOST: Host = Host {
        system: "Linux",
        machine: "x86_64",
        ldd: Some("musl libc (x86_64)"),
    };
    const MACOS_HOST: Host = Host {
        system: "Darwin",
        machine: "arm64",
        ldd: None,
    };

    /// A release directory as `cargo xtask dist` and the release job leave it.
    struct Mirror {
        root: TempDir,
        assets: PathBuf,
        bin: PathBuf,
        install: PathBuf,
    }

    impl Mirror {
        fn new(host: Host) -> Self {
            let root = TempDir::new().expect("create temporary mirror");
            let (assets, bin, install) = (
                root.path().join("assets"),
                root.path().join("bin"),
                root.path().join("install"),
            );
            for dir in [&assets, &bin, &install] {
                fs::create_dir_all(dir).expect("create the fixture directory");
            }

            let mirror = Self {
                root,
                assets,
                bin,
                install,
            };
            mirror.stub(
                "uname",
                &format!(
                    "#!/bin/sh\ncase \"$1\" in\n    -s) echo {} ;;\n    -m) echo {} ;;\nesac\n",
                    host.system, host.machine
                ),
            );
            if let Some(banner) = host.ldd {
                mirror.stub("ldd", &format!("#!/bin/sh\necho '{banner}'\n"));
            }
            mirror
        }

        fn stub(&self, name: &str, body: &str) {
            let path = self.bin.join(name);
            fs::write(&path, body).expect("write the stub");
            let mut permissions = fs::metadata(&path).expect("read the stub").permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&path, permissions).expect("make the stub executable");
        }

        /// Publishes one archive per `(target, min_glibc)` with its checksums and the
        /// `[[asset]]` tables concatenated the way the release job merges the fragments.
        fn publish(&self, assets: &[(&str, Option<&str>)]) {
            self.publish_layout(assets, false);
        }

        fn publish_legacy_layout(&self, assets: &[(&str, Option<&str>)]) {
            self.publish_layout(assets, true);
        }

        fn publish_layout(&self, assets: &[(&str, Option<&str>)], legacy: bool) {
            let mut manifest = String::new();
            let mut sums = String::new();
            for (target, min_glibc) in assets {
                let archive = format!("thinpack-{VERSION}-{target}.tar.gz");
                self.archive(&archive, target, legacy);
                let digest = build::sha256_file(&self.assets.join(&archive)).expect("digest");
                let _ = writeln!(sums, "{digest}  {archive}");
                manifest.push_str(
                    &toml::to_string(&Release {
                        asset: [Asset {
                            archive,
                            backend: "quickjs",
                            target: (*target).to_owned(),
                            min_glibc: min_glibc.map(ToOwned::to_owned),
                        }],
                    })
                    .expect("encode one release table"),
                );
            }
            fs::write(self.assets.join("thinpack-release.toml"), manifest)
                .expect("write the manifest");
            fs::write(self.assets.join("SHA256SUMS"), sums).expect("write the checksums");
        }

        /// Drops the manifest to exercise selection by archive name.
        fn predate_manifest(&self) {
            fs::remove_file(self.assets.join("thinpack-release.toml")).expect("drop the manifest");
        }

        /// The CLI contains the target name so the installed file identifies the archive.
        fn archive(&self, archive: &str, marker: &str, legacy: bool) {
            let stem = archive.strip_suffix(".tar.gz").expect("archive suffix");
            let encoder = GzEncoder::new(
                File::create(self.assets.join(archive)).expect("create the archive"),
                Compression::fast(),
            );
            let mut tar = Builder::new(encoder);
            let files: &[&str] = if legacy {
                &["thinpack", "link-kit/kit.json", "link-kit/bin/rust-lld"]
            } else {
                &["thinpack", "link-kit/kit.json", "host/bin/lld"]
            };
            for file in files {
                let mut header = Header::new_ustar();
                header.set_entry_type(EntryType::Regular);
                header.set_size(marker.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                tar.append_data(&mut header, format!("{stem}/{file}"), marker.as_bytes())
                    .expect("append the staged file");
            }
            tar.into_inner()
                .expect("finish the tarball")
                .finish()
                .expect("compress the tarball");
        }

        /// Runs the installer and returns the marker it installed.
        fn installed(&self, static_: bool) -> String {
            let output = self.install(static_);
            assert!(
                output.status.success(),
                "install failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            fs::read_to_string(self.install.join("thinpack")).expect("read the installed binary")
        }

        fn install(&self, static_: bool) -> Output {
            let path = std::iter::once(self.bin.clone())
                .chain(std::env::split_paths(
                    &std::env::var_os("PATH").unwrap_or_default(),
                ))
                .collect::<Vec<_>>();
            let mut command = Command::new("sh");
            command
                .arg(crate::repo_root().join("scripts/install.sh"))
                .env("HOME", self.root.path())
                .env("PATH", std::env::join_paths(path).expect("join PATH"))
                .env("THINPACK_BACKEND", "quickjs")
                .env("THINPACK_VERSION", VERSION)
                .env(
                    "THINPACK_BASE_URL",
                    format!("file://{}", self.assets.display()),
                )
                .env("THINPACK_INSTALL_DIR", &self.install)
                .env_remove("THINPACK_STATIC");
            if static_ {
                command.env("THINPACK_STATIC", "1");
            }
            command.output().expect("run the installer")
        }
    }

    #[test]
    fn manifest_prefers_a_runnable_glibc_archive() {
        let release = Mirror::new(GLIBC_HOST);
        release.publish(&[(GNU, Some("2.39")), (MUSL, None)]);
        assert_eq!(release.installed(false), GNU);

        // A floor above the host's glibc leaves only the static archive.
        let old = Mirror::new(GLIBC_HOST);
        old.publish(&[(GNU, Some("99.0")), (MUSL, None)]);
        assert_eq!(old.installed(false), MUSL);

        // A musl host has no glibc at all.
        let alpine = Mirror::new(MUSL_HOST);
        alpine.publish(&[(GNU, Some("2.39")), (MUSL, None)]);
        assert_eq!(alpine.installed(false), MUSL);

        // macOS publishes a single archive and no glibc floor.
        let mac = Mirror::new(MACOS_HOST);
        mac.publish(&[(DARWIN, None)]);
        assert_eq!(mac.installed(false), DARWIN);
    }

    #[test]
    fn static_flag_selects_the_static_archive() {
        let release = Mirror::new(GLIBC_HOST);
        release.publish(&[(GNU, Some("2.39")), (MUSL, None)]);
        assert_eq!(release.installed(true), MUSL);

        // The flag is a Linux choice: macOS installs its only archive either way.
        let mac = Mirror::new(MACOS_HOST);
        mac.publish(&[(DARWIN, None)]);
        assert_eq!(mac.installed(true), DARWIN);
    }

    #[test]
    fn legacy_link_kit_layouts_still_install() {
        let release = Mirror::new(GLIBC_HOST);
        release.publish_legacy_layout(&[(GNU, Some("2.39"))]);
        assert_eq!(release.installed(false), GNU);
    }

    #[test]
    fn archives_without_a_release_manifest_are_selected_by_name() {
        let release = Mirror::new(GLIBC_HOST);
        release.publish(&[(GNU, Some("2.39")), (MUSL, None)]);
        release.predate_manifest();
        assert_eq!(release.installed(false), GNU);
        assert_eq!(release.installed(true), MUSL);

        // A release without the glibc archive falls through to the static one.
        let static_only = Mirror::new(GLIBC_HOST);
        static_only.publish(&[(MUSL, None)]);
        static_only.predate_manifest();
        assert_eq!(static_only.installed(false), MUSL);

        let mac = Mirror::new(MACOS_HOST);
        mac.publish(&[(DARWIN, None)]);
        mac.predate_manifest();
        assert_eq!(mac.installed(false), DARWIN);
        assert_eq!(mac.installed(true), DARWIN);
    }
}
