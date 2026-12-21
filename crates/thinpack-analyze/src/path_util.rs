//! Shared `path.join`, `path.resolve`, and `path.dirname` emulation for static
//! path evaluation.

use std::path::{Component, Path, PathBuf};

use thinpack_resolve::normalize;

/// A statically evaluated path value and how it is anchored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PathValue {
    /// A path rooted in the file system, independent of the process working
    /// directory.
    Rooted(PathBuf),
    /// A relative path string. It becomes rooted only when a rooted segment
    /// anchors it, as in `path.join(__dirname, 'asset')`.
    Relative(PathBuf),
    /// A path that depends on the process working directory, such as
    /// `path.resolve('asset')` without a rooted argument.
    CwdRelative,
}

impl PathValue {
    pub(crate) fn from_str(value: &str) -> Self {
        let path = PathBuf::from(value);
        if path.has_root() {
            Self::Rooted(path)
        } else {
            Self::Relative(path)
        }
    }

    pub(crate) fn rooted(&self) -> Option<&Path> {
        match self {
            Self::Rooted(path) => Some(path),
            Self::Relative(_) | Self::CwdRelative => None,
        }
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        match self {
            Self::Rooted(path) | Self::Relative(path) => Some(path),
            Self::CwdRelative => None,
        }
    }
}

/// `path.join`: concatenate the arguments, then normalize. A leading separator on a
/// later argument does not reset the path, so `join(__dirname, "/asset")` stays
/// inside `__dirname`.
pub(crate) fn join(arguments: &[PathValue]) -> PathValue {
    if arguments
        .iter()
        .any(|argument| matches!(argument, PathValue::CwdRelative))
    {
        return PathValue::CwdRelative;
    }
    let mut joined = PathBuf::new();
    let mut rooted = false;
    let mut started = false;
    for argument in arguments {
        let Some(path) = argument.path() else {
            unreachable!("cwd-relative values return above");
        };
        if path.as_os_str().is_empty() {
            continue;
        }
        if !started {
            rooted = argument.rooted().is_some();
        }
        for component in path.components() {
            if started && matches!(component, Component::Prefix(_) | Component::RootDir) {
                continue;
            }
            joined.push(component.as_os_str());
        }
        started = true;
    }
    let path = normalize(&joined);
    if rooted {
        PathValue::Rooted(path)
    } else {
        PathValue::Relative(path)
    }
}

/// `path.resolve`: a rooted argument resets the result, so
/// `resolve(__dirname, "/asset")` leaves the module directory. Without a rooted
/// argument the result depends on the process working directory, which packing
/// does not know.
pub(crate) fn resolve(arguments: &[PathValue]) -> PathValue {
    let mut resolved: Option<PathBuf> = None;
    for argument in arguments {
        match argument {
            PathValue::Rooted(path) => resolved = Some(path.clone()),
            PathValue::Relative(path) => {
                if let Some(current) = &mut resolved {
                    current.push(path);
                }
            }
            PathValue::CwdRelative => resolved = None,
        }
    }
    resolved.map_or(PathValue::CwdRelative, |path| {
        PathValue::Rooted(normalize(&path))
    })
}

/// `path.dirname`: keep the argument's anchoring while dropping its final
/// segment.
pub(crate) fn dirname(value: &PathValue) -> Option<PathValue> {
    match value {
        PathValue::Rooted(path) => path
            .parent()
            .map(|parent| PathValue::Rooted(parent.to_path_buf())),
        PathValue::Relative(path) => path
            .parent()
            .map(|parent| PathValue::Relative(parent.to_path_buf())),
        PathValue::CwdRelative => Some(PathValue::CwdRelative),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_keeps_leading_slash_inside_rooted_prefix() {
        let result = join(&[
            PathValue::Rooted(PathBuf::from("/app/nested")),
            PathValue::from_str(""),
            PathValue::from_str("/public/style.css"),
        ]);
        assert_eq!(
            result,
            PathValue::Rooted(PathBuf::from("/app/nested/public/style.css"))
        );
    }

    #[test]
    fn join_keeps_cwd_relative_values_unknown() {
        assert_eq!(
            join(&[
                PathValue::Rooted(PathBuf::from("/app/nested")),
                PathValue::CwdRelative,
            ]),
            PathValue::CwdRelative
        );
    }

    #[test]
    fn resolve_resets_at_rooted_segment_and_tracks_rootedness() {
        let relative = resolve(&[PathValue::from_str("sub/file.js")]);
        assert_eq!(relative, PathValue::CwdRelative);

        let reset = resolve(&[
            PathValue::Relative(PathBuf::from("sub")),
            PathValue::from_str("/public/style.css"),
        ]);
        assert_eq!(reset, PathValue::Rooted(PathBuf::from("/public/style.css")));

        let anchored = resolve(&[
            PathValue::Rooted(PathBuf::from("/app/nested")),
            PathValue::from_str("sub/file.js"),
        ]);
        assert_eq!(
            anchored,
            PathValue::Rooted(PathBuf::from("/app/nested/sub/file.js"))
        );
    }

    #[test]
    fn resolve_after_a_cwd_relative_value_depends_on_cwd() {
        assert_eq!(
            resolve(&[
                PathValue::Rooted(PathBuf::from("/app/nested")),
                PathValue::CwdRelative,
                PathValue::from_str("asset.txt"),
            ]),
            PathValue::CwdRelative
        );
        assert_eq!(
            resolve(&[
                PathValue::CwdRelative,
                PathValue::Rooted(PathBuf::from("/app/nested")),
            ]),
            PathValue::Rooted(PathBuf::from("/app/nested"))
        );
    }
}
