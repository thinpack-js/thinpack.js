//! Shared `path.join` and `path.resolve` emulation for static path evaluation.

use std::path::{Component, Path, PathBuf};

use thinpack_resolve::normalize;

/// A statically evaluated path together with whether its origin is rooted away
/// from the process working directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PathValue {
    pub(crate) path: PathBuf,
    pub(crate) rooted: bool,
}

impl PathValue {
    pub(crate) fn from_str(value: &str) -> Self {
        let path = PathBuf::from(value);
        let rooted = path.has_root();
        Self { path, rooted }
    }
}

/// `path.join`: concatenate the arguments, then normalize. A leading separator on a
/// later argument does not reset the path, so `join(__dirname, "/asset")` stays
/// inside `__dirname`.
pub(crate) fn join(arguments: &[PathValue]) -> PathValue {
    let mut joined = PathBuf::new();
    let mut rooted = false;
    let mut started = false;
    for argument in arguments
        .iter()
        .filter(|argument| !argument.path.as_os_str().is_empty())
    {
        if !started {
            rooted = argument.rooted;
        }
        for component in argument.path.components() {
            if started && matches!(component, Component::Prefix(_) | Component::RootDir) {
                continue;
            }
            joined.push(component.as_os_str());
        }
        started = true;
    }
    PathValue {
        path: normalize(&joined),
        rooted,
    }
}

/// `path.resolve`: a rooted argument resets the result, so
/// `resolve(__dirname, "/asset")` leaves the module directory. `base` stands in for
/// the process working directory; the result is rooted only when an argument
/// overrides it.
pub(crate) fn resolve(arguments: &[PathValue], base: &Path) -> PathValue {
    let mut resolved = base.to_path_buf();
    for argument in arguments {
        if argument.path.has_root() {
            resolved.clone_from(&argument.path);
        } else {
            resolved.push(&argument.path);
        }
    }
    PathValue {
        path: normalize(&resolved),
        rooted: arguments.iter().any(|argument| argument.rooted),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_keeps_leading_slash_inside_rooted_prefix() {
        let result = join(&[
            PathValue {
                path: PathBuf::from("/app/nested"),
                rooted: true,
            },
            PathValue::from_str(""),
            PathValue::from_str("/public/style.css"),
        ]);
        assert_eq!(
            result,
            PathValue {
                path: PathBuf::from("/app/nested/public/style.css"),
                rooted: true,
            }
        );
    }

    #[test]
    fn resolve_resets_at_rooted_segment_and_tracks_rootedness() {
        let base = Path::new("/app/nested");
        let relative = resolve(&[PathValue::from_str("sub/file.js")], base);
        assert_eq!(
            relative,
            PathValue {
                path: PathBuf::from("/app/nested/sub/file.js"),
                rooted: false,
            }
        );

        let reset = resolve(
            &[
                PathValue {
                    path: base.to_path_buf(),
                    rooted: true,
                },
                PathValue::from_str("/public/style.css"),
            ],
            base,
        );
        assert_eq!(
            reset,
            PathValue {
                path: PathBuf::from("/public/style.css"),
                rooted: true,
            }
        );
    }
}
