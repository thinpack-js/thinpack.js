use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};
use thinpack_pack::{TRAILER_LEN, append_to_binary, trailer_payload_len};

fn payload(executable: &[u8]) -> Option<&[u8]> {
    let end = executable.len().checked_sub(TRAILER_LEN)?;
    let size = usize::try_from(trailer_payload_len(&executable[end..])?).ok()?;
    let start = end.checked_sub(size)?;
    Some(&executable[start..end])
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [runtime, released, output, evidence]: [_; 4] = paths.try_into().map_err(|_| {
        "usage: attach_payload <runner> <released app> <candidate> <payload evidence>"
    })?;
    let runner = fs::read(runtime)?;
    let original = fs::read(released)?;
    let original_payload = payload(&original).ok_or("invalid release trailer")?;
    let candidate = append_to_binary(&runner, original_payload)?;
    let candidate_payload = payload(&candidate).ok_or("invalid candidate trailer")?;
    assert_eq!(candidate_payload, original_payload);
    fs::write(&output, &candidate)?;
    fs::set_permissions(output, fs::Permissions::from_mode(0o755))?;
    fs::write(evidence.with_extension("release.payload"), original_payload)?;
    fs::write(evidence.with_extension("candidate.payload"), candidate_payload)?;
    Ok(())
}
