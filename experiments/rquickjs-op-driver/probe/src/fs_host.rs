use std::{fs::{self, DirBuilder, File, OpenOptions}, io, os::unix::fs::{DirBuilderExt, OpenOptionsExt}, path::Path};
const O_ACCMODE: i32 = 3;
const O_CREAT: i32 = 64;
const O_EXCL: i32 = 128;
const O_TRUNC: i32 = 512;
const O_APPEND: i32 = 1024;
#[cfg(unix)]
const TRANSLATED_FLAGS: i32 = O_ACCMODE | O_CREAT | O_EXCL | O_TRUNC | O_APPEND;

pub(crate) fn open(path: &str, flags: i32, mode: u32) -> io::Result<File> {
    let mut options = OpenOptions::new();
    match flags & O_ACCMODE {
        1 => options.write(true),
        2 => options.read(true).write(true),
        _ => options.read(true),
    }
    .create(flags & O_CREAT != 0)
    .truncate(flags & O_TRUNC != 0)
    .append(flags & O_APPEND != 0);
    if flags & O_EXCL != 0 {
        options.create_new(true);
    }
    #[cfg(unix)]
    {
        options.mode(mode).custom_flags(flags & !TRANSLATED_FLAGS);
    }
    #[cfg(windows)]
    {
        let _ = mode;
    }
    options.open(path)
}

#[cfg(unix)]
fn directory_builder(mode: u32) -> DirBuilder {
    let mut builder = DirBuilder::new();
    builder.mode(mode);
    builder
}

fn make_directory(path: &str, mode: u32) -> Result<String, io::Error> {
    let target = Path::new(path);
    match fs::metadata(target) {
        Ok(metadata) if metadata.is_dir() => return Ok(String::new()),
        Ok(_) => return Err(io::Error::from_raw_os_error(libc::EEXIST)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let mut missing: Vec<&Path> = target
        .ancestors()
        .take_while(|directory| !directory.exists())
        .collect();
    missing.reverse();

    let mut first_created = None;
    for directory in missing {
        if directory.as_os_str().is_empty() {
            continue;
        }
        match directory_builder(mode).create(directory) {
            Ok(()) => {
                if first_created.is_none() {
                    first_created = Some(directory);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Ok(first_created
        .map(|directory| directory.to_string_lossy().into_owned())
        .unwrap_or_default())
}

pub(crate) fn mkdir(path: &str, mode: u32, recursive: bool) -> Result<String, io::Error> {
    if recursive {
        return make_directory(path, mode);
    }
    directory_builder(mode)
        .create(path)
        .map(|()| String::new())
        
}

pub(crate) fn read_only(flags: i32) -> bool {
    flags & TRANSLATED_FLAGS == 0
}
