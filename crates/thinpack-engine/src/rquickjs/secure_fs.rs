//! Random filename suffix helper and re-exports of `thinpack-secure-fs`'s private-directory helpers.

#[cfg(unix)]
pub(crate) use thinpack_secure_fs::effective_uid;
pub(crate) use thinpack_secure_fs::prepare_private_directory;

pub(crate) fn random_suffix() -> Result<String, getrandom::Error> {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)?;
    let mut suffix = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        suffix.push(char::from(HEX[usize::from(byte >> 4)]));
        suffix.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(suffix)
}
