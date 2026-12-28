//! Abstract domain values and filesystem path arithmetic for the unified
//! bounded evaluator.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use thinpack_resolve::normalize;

/// Upper bound on distinct variants kept in a [`Value::Union`]. Overflowing
/// widens cleanly to [`Value::Unknown`].
pub(crate) const MAX_UNION: usize = 16;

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

    pub(crate) fn normalized_rooted(&self) -> Option<PathBuf> {
        self.rooted().filter(|path| path.has_root()).map(normalize)
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        match self {
            Self::Rooted(path) | Self::Relative(path) => Some(path),
            Self::CwdRelative => None,
        }
    }

    /// `path.join`: concatenate the arguments, then normalize. A leading
    /// separator on a later argument does not reset the path, so
    /// `join(__dirname, "/asset")` stays inside `__dirname`.
    pub(crate) fn join(arguments: &[Self]) -> Self {
        if arguments
            .iter()
            .any(|argument| matches!(argument, Self::CwdRelative))
        {
            return Self::CwdRelative;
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
            Self::Rooted(path)
        } else if path.as_os_str().is_empty() {
            Self::Relative(PathBuf::from("."))
        } else {
            Self::Relative(path)
        }
    }

    /// `path.resolve`: a rooted argument resets the result, so
    /// `resolve(__dirname, "/asset")` leaves the module directory. Without a
    /// rooted argument the result depends on the process working directory.
    pub(crate) fn resolve(arguments: &[Self]) -> Self {
        let mut resolved: Option<PathBuf> = None;
        for argument in arguments {
            match argument {
                Self::Rooted(path) => resolved = Some(path.clone()),
                Self::Relative(path) => {
                    if let Some(current) = &mut resolved {
                        current.push(path);
                    }
                }
                Self::CwdRelative => resolved = None,
            }
        }
        resolved.map_or(Self::CwdRelative, |path| Self::Rooted(normalize(&path)))
    }

    /// `path.dirname`: keep the argument's anchoring while dropping its final
    /// segment, matching Node.js (`path.dirname("foo") === "."`).
    pub(crate) fn dirname(&self) -> Self {
        match self {
            Self::Rooted(path) => Self::Rooted(path.parent().unwrap_or(path).to_path_buf()),
            Self::Relative(path) => {
                let parent = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
                Self::Relative(parent)
            }
            Self::CwdRelative => Self::CwdRelative,
        }
    }

    /// Raw string concatenation of two paths (preserving a trailing separator
    /// so subsequent dynamic concatenation can form a [`Value::PathGlob`]).
    pub(crate) fn concat(left: Self, right: Self) -> Self {
        let (left_path, left_rooted) = match left {
            Self::Rooted(path) => (path, true),
            Self::Relative(path) => (path, false),
            Self::CwdRelative => return Self::CwdRelative,
        };
        let (right_path, right_rooted) = match right {
            Self::Rooted(path) => (path, true),
            Self::Relative(path) => (path, false),
            Self::CwdRelative => return Self::CwdRelative,
        };
        let rooted = left_rooted || (left_path.as_os_str().is_empty() && right_rooted);
        let mut path = left_path.into_os_string();
        path.push(right_path);
        let path = PathBuf::from(path);
        if rooted {
            Self::Rooted(path)
        } else {
            Self::Relative(path)
        }
    }
}

/// Nullish primitive identity, kept distinct so `null === undefined` folds to
/// `false` while both satisfy `is_nullish`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NullishKind {
    Null,
    Undefined,
}

/// Proven identity of an imported, required, or intrinsic runtime module or
/// exported member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModuleIdentity {
    Builtin(String),
    Package(String),
    GlobalObject,
    Process,
    RuntimeRequire,
    ImporterRequire,
    PathModule,
    UrlModule,
    FsModule { promises: bool },
    WorkerThreads,
    Member(Box<(Self, String)>),
}

impl ModuleIdentity {
    pub(crate) fn from_specifier(specifier: &str) -> Self {
        match specifier {
            "path" | "node:path" | "path/posix" | "node:path/posix" | "path/win32"
            | "node:path/win32" => Self::PathModule,
            "url" | "node:url" => Self::UrlModule,
            "fs" | "node:fs" => Self::FsModule { promises: false },
            "fs/promises" | "node:fs/promises" => Self::FsModule { promises: true },
            "worker_threads" | "node:worker_threads" => Self::WorkerThreads,
            "process" | "node:process" => Self::Process,
            other => {
                if thinpack_caps::module_for_specifier(other).is_some()
                    || other.starts_with("node:")
                {
                    Self::Builtin(other.strip_prefix("node:").unwrap_or(other).to_owned())
                } else {
                    Self::Package(other.to_owned())
                }
            }
        }
    }

    pub(crate) fn member(self, name: &str) -> Self {
        match (&self, name) {
            (Self::GlobalObject, "globalThis" | "global" | "self") => Self::GlobalObject,
            (Self::GlobalObject, "process") => Self::Process,
            (Self::FsModule { promises: false }, "promises") => Self::FsModule { promises: true },
            // CJS / TypeScript default-interop namespaces expose the module
            // itself on `.default`.
            (_, "default") => self,
            _ => Self::Member(Box::new((self, name.to_owned()))),
        }
    }

    /// If this identity is a direct member of a parent module, returns
    /// `(parent, member_name)`.
    pub(crate) fn as_member(&self) -> Option<(&Self, &str)> {
        match self {
            Self::Member(inner) => Some((&inner.0, inner.1.as_str())),
            _ => None,
        }
    }
}

/// Result of inspecting a dynamic final argument to `path.join`/`path.resolve`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DynamicSegment {
    /// Cannot form a bounded [`Value::PathGlob`] (e.g. a separator or `..`
    /// appears after a dynamic part).
    Invalid,
    /// Bounded dynamic final segment with an optional directory prefix to fold
    /// onto preceding arguments and an optional trailing literal suffix.
    Bounded {
        dir_prefix: Option<String>,
        suffix: Option<String>,
    },
}

/// Bounded abstract value produced by [`super::Evaluator`].
#[derive(Clone, Debug)]
pub(crate) enum Value {
    Unknown,
    Nullish(NullishKind),
    Bool(bool),
    Number(f64),
    String(String),
    Path(PathValue),
    PathGlob {
        dir: PathBuf,
        suffix: Option<String>,
    },
    Union(Vec<Self>),
    Object(BTreeMap<String, Self>),
    Array(Vec<Self>),
    ModuleRef(ModuleIdentity),
}

impl Value {
    pub(crate) fn same_value(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Unknown, Self::Unknown) => true,
            (Self::Nullish(a), Self::Nullish(b)) => a == b,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Number(a), Self::Number(b)) => a.to_bits() == b.to_bits(),
            (Self::String(a), Self::String(b)) => a == b,
            (Self::Path(a), Self::Path(b)) => a == b,
            (
                Self::PathGlob {
                    dir: a_dir,
                    suffix: a_suffix,
                },
                Self::PathGlob {
                    dir: b_dir,
                    suffix: b_suffix,
                },
            ) => a_dir == b_dir && a_suffix == b_suffix,
            (Self::ModuleRef(a), Self::ModuleRef(b)) => a == b,
            (Self::Array(a), Self::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.same_value(y))
            }
            (Self::Object(a), Self::Object(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b)
                        .all(|((ak, av), (bk, bv))| ak == bk && av.same_value(bv))
            }
            (Self::Union(a), Self::Union(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.same_value(y))
            }
            _ => false,
        }
    }

    /// Combine a sequence of abstract values into a bounded union. Flattens
    /// nested unions, deduplicates values, and widens to [`Self::Unknown`] if
    /// the union would exceed [`MAX_UNION`].
    pub(crate) fn union(values: impl IntoIterator<Item = Self>) -> Self {
        let mut flat: Vec<Self> = Vec::new();
        for value in values {
            match value {
                Self::Union(items) => {
                    for item in items {
                        if !flat.iter().any(|existing| existing.same_value(&item)) {
                            flat.push(item);
                            if flat.len() > MAX_UNION {
                                return Self::Unknown;
                            }
                        }
                    }
                }
                item => {
                    if !flat.iter().any(|existing| existing.same_value(&item)) {
                        flat.push(item);
                        if flat.len() > MAX_UNION {
                            return Self::Unknown;
                        }
                    }
                }
            }
        }
        match flat.len() {
            0 => Self::Unknown,
            1 => flat.into_iter().next().expect("length checked"),
            _ => Self::Union(flat),
        }
    }

    pub(crate) fn into_parts(self) -> Vec<Self> {
        match self {
            Self::Union(items) => items,
            other => vec![other],
        }
    }

    pub(crate) fn as_parts(&self) -> &[Self] {
        match self {
            Self::Union(items) => items,
            other => std::slice::from_ref(other),
        }
    }

    pub(crate) const fn exact_string(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value.as_str()),
            _ => None,
        }
    }

    /// Collect all statically known string values in `self`, returning
    /// `(strings, complete)` where `complete` is true only when every branch
    /// produced a concrete string.
    pub(crate) fn collect_strings(&self) -> (Vec<String>, bool) {
        let mut strings = Vec::new();
        let mut complete = true;
        for part in self.as_parts() {
            match part {
                Self::String(value) => strings.push(value.clone()),
                _ => complete = false,
            }
        }
        if strings.is_empty() {
            complete = false;
        }
        (strings, complete)
    }

    /// ECMAScript boolean truthiness when all possible values agree.
    pub(crate) fn truthiness(&self) -> Option<bool> {
        match self {
            Self::Unknown | Self::ModuleRef(_) | Self::Path(PathValue::CwdRelative) => None,
            Self::Nullish(_) => Some(false),
            Self::Bool(value) => Some(*value),
            Self::Number(value) => Some(*value != 0.0 && !value.is_nan()),
            Self::String(value) => Some(!value.is_empty()),
            Self::Path(PathValue::Rooted(_))
            | Self::PathGlob { .. }
            | Self::Object(_)
            | Self::Array(_) => Some(true),
            Self::Path(PathValue::Relative(path)) => Some(!path.as_os_str().is_empty()),
            Self::Union(items) => {
                let first = items.first()?.truthiness()?;
                items
                    .iter()
                    .skip(1)
                    .all(|item| item.truthiness() == Some(first))
                    .then_some(first)
            }
        }
    }

    /// Whether all possible values agree on being nullish (`null`/`undefined`).
    pub(crate) fn is_nullish(&self) -> Option<bool> {
        match self {
            Self::Unknown | Self::ModuleRef(_) => None,
            Self::Nullish(_) => Some(true),
            Self::Bool(_)
            | Self::Number(_)
            | Self::String(_)
            | Self::Path(_)
            | Self::PathGlob { .. }
            | Self::Object(_)
            | Self::Array(_) => Some(false),
            Self::Union(items) => {
                let first = items.first()?.is_nullish()?;
                items
                    .iter()
                    .skip(1)
                    .all(|item| item.is_nullish() == Some(first))
                    .then_some(first)
            }
        }
    }

    /// ECMAScript strict equality (`===`) for primitive values.
    pub(crate) fn strict_eq(&self, other: &Self) -> Option<bool> {
        match (self, other) {
            (
                Self::Unknown
                | Self::Object(_)
                | Self::Array(_)
                | Self::Union(_)
                | Self::ModuleRef(_)
                | Self::Path(_)
                | Self::PathGlob { .. },
                _,
            )
            | (
                _,
                Self::Unknown
                | Self::Object(_)
                | Self::Array(_)
                | Self::Union(_)
                | Self::ModuleRef(_)
                | Self::Path(_)
                | Self::PathGlob { .. },
            ) => None,
            (Self::Bool(a), Self::Bool(b)) => Some(a == b),
            (Self::Number(a), Self::Number(b)) => Some(a == b),
            (Self::String(a), Self::String(b)) => Some(a == b),
            (Self::Nullish(a), Self::Nullish(b)) => Some(a == b),
            _ => Some(false),
        }
    }

    pub(crate) fn as_path_value(&self) -> Option<PathValue> {
        match self {
            Self::Path(path) => Some(path.clone()),
            Self::String(value) => Some(PathValue::from_str(value)),
            _ => None,
        }
    }

    pub(crate) const fn as_module_ref(&self) -> Option<&ModuleIdentity> {
        match self {
            Self::ModuleRef(identity) => Some(identity),
            _ => None,
        }
    }

    /// String/path concatenation (`+` and template literals), preserving
    /// rooted path prefixes and forming [`Self::PathGlob`] when a rooted
    /// directory prefix ending with `/` is concatenated with an unknown final
    /// segment and optional literal suffix.
    pub(crate) fn concat(left: Self, right: Self) -> Self {
        if matches!(left, Self::Union(_)) || matches!(right, Self::Union(_)) {
            let left_parts = left.into_parts();
            let right_parts = right.into_parts();
            if left_parts.len().saturating_mul(right_parts.len()) > MAX_UNION {
                return Self::Unknown;
            }
            let mut results = Vec::with_capacity(left_parts.len() * right_parts.len());
            for l in &left_parts {
                for r in &right_parts {
                    results.push(Self::concat_scalar(l.clone(), r.clone()));
                }
            }
            return Self::union(results);
        }
        Self::concat_scalar(left, right)
    }

    fn concat_scalar(left: Self, right: Self) -> Self {
        match (left, right) {
            (Self::String(mut a), Self::String(b)) => {
                a.push_str(&b);
                Self::String(a)
            }
            (Self::Path(a), Self::Path(b)) => Self::Path(PathValue::concat(a, b)),
            (Self::Path(a), Self::String(b)) => {
                Self::Path(PathValue::concat(a, PathValue::from_str(&b)))
            }
            (Self::String(a), Self::Path(b)) => {
                Self::Path(PathValue::concat(PathValue::from_str(&a), b))
            }
            (Self::Path(PathValue::Rooted(path)), Self::Unknown)
                if path.to_string_lossy().ends_with('/') =>
            {
                Self::PathGlob {
                    dir: normalize(&path),
                    suffix: None,
                }
            }
            (Self::String(text), Self::Unknown)
                if Path::new(&text).has_root() && text.ends_with('/') =>
            {
                Self::PathGlob {
                    dir: normalize(Path::new(&text)),
                    suffix: None,
                }
            }
            (Self::PathGlob { dir, suffix }, Self::String(tail))
                if !tail.contains(['/', '\\']) && !tail.contains("..") =>
            {
                let combined = match suffix {
                    Some(mut current) => {
                        current.push_str(&tail);
                        current
                    }
                    None => tail,
                };
                if combined.contains("..") {
                    return Self::Unknown;
                }
                Self::PathGlob {
                    dir,
                    suffix: (!combined.is_empty()).then_some(combined),
                }
            }
            _ => Self::Unknown,
        }
    }

    /// Evaluate `path.join` or `path.resolve` across abstract argument values,
    /// distributing over bounded unions and producing [`Self::PathGlob`] when a
    /// rooted prefix is followed by an unknown final segment.
    pub(crate) fn path_combine(
        args: &[Self],
        is_resolve: bool,
        last_dynamic: &DynamicSegment,
    ) -> Self {
        if args.is_empty() {
            return if is_resolve {
                Self::Path(PathValue::CwdRelative)
            } else {
                Self::Path(PathValue::Relative(PathBuf::from(".")))
            };
        }

        // Expand bounded cartesian product of arguments.
        let mut combos: Vec<Vec<&Self>> = vec![Vec::with_capacity(args.len())];
        for arg in args {
            let parts = arg.as_parts();
            if combos.len().saturating_mul(parts.len()) > MAX_UNION {
                return Self::Unknown;
            }
            let mut next = Vec::with_capacity(combos.len() * parts.len());
            for combo in &combos {
                for part in parts {
                    let mut extended = combo.clone();
                    extended.push(part);
                    next.push(extended);
                }
            }
            combos = next;
        }

        let results = combos
            .into_iter()
            .map(|combo| combine_single(&combo, is_resolve, last_dynamic));
        Self::union(results)
    }

    pub(crate) fn path_dirname(arg: &Self) -> Self {
        let parts = arg.as_parts();
        let results = parts.iter().map(|part| {
            part.as_path_value()
                .map_or(Self::Unknown, |path| Self::Path(path.dirname()))
        });
        Self::union(results)
    }
}

fn combine_single(args: &[&Value], is_resolve: bool, last_dynamic: &DynamicSegment) -> Value {
    if let Some(paths) = args
        .iter()
        .map(|value| value.as_path_value())
        .collect::<Option<Vec<_>>>()
    {
        let combined = if is_resolve {
            PathValue::resolve(&paths)
        } else {
            PathValue::join(&paths)
        };
        return Value::Path(combined);
    }

    // If only the final segment is unknown, check whether the prefix forms a
    // rooted directory to produce a bounded `PathGlob`.
    let Some((last, prefix)) = args.split_last() else {
        return Value::Unknown;
    };
    if prefix.is_empty() || !matches!(last, Value::Unknown) {
        return Value::Unknown;
    }
    let DynamicSegment::Bounded { dir_prefix, suffix } = last_dynamic else {
        return Value::Unknown;
    };
    let Some(mut prefix_paths) = prefix
        .iter()
        .map(|value| value.as_path_value())
        .collect::<Option<Vec<_>>>()
    else {
        return Value::Unknown;
    };
    if let Some(dir_prefix) = dir_prefix {
        prefix_paths.push(PathValue::from_str(dir_prefix));
    }
    let prefix_combined = if is_resolve {
        PathValue::resolve(&prefix_paths)
    } else {
        PathValue::join(&prefix_paths)
    };
    let Some(dir) = prefix_combined.normalized_rooted() else {
        return Value::Unknown;
    };
    if let Some(suffix) = suffix
        && (suffix.contains(['/', '\\']) || suffix.contains(".."))
    {
        return Value::Unknown;
    }
    Value::PathGlob {
        dir,
        suffix: suffix
            .as_deref()
            .filter(|suffix| !suffix.is_empty())
            .map(str::to_owned),
    }
}

/// The path a relative URL literal names from the directory at `base`.
///
/// An absolute URL, an encoded segment, a query, a fragment, or whitespace the
/// URL parser strips would need full URL evaluation; a path join reproduces the
/// remaining literals exactly.
pub(crate) fn relative_url_path(literal: &str, base: &Path) -> Option<PathBuf> {
    if literal.starts_with('/')
        || literal.ends_with('/')
        || literal.trim() != literal
        || literal.chars().any(|character| {
            matches!(character, '?' | '#' | '\\' | ':' | '%') || character.is_ascii_control()
        })
    {
        return None;
    }
    let relative = Path::new(literal);
    // A final `.` segment is a directory URL even though `Path` drops it.
    relative.file_name()?;
    if matches!(literal.rsplit('/').next(), Some("." | "..")) {
        return None;
    }
    Some(normalize(&base.join(relative)))
}

/// Extract a clean file extension (without leading dot) from a literal suffix
/// such as `".js"` or `".json"`.
pub(crate) fn extension_from_suffix(suffix: &str) -> Option<&str> {
    let extension = suffix.strip_prefix('.')?;
    (!extension.is_empty()
        && extension.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        }))
    .then_some(extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_keeps_leading_slash_inside_rooted_prefix() {
        let result = PathValue::join(&[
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
            PathValue::join(&[
                PathValue::Rooted(PathBuf::from("/app/nested")),
                PathValue::CwdRelative,
            ]),
            PathValue::CwdRelative
        );
    }

    #[test]
    fn resolve_resets_at_rooted_segment_and_tracks_rootedness() {
        let relative = PathValue::resolve(&[PathValue::from_str("sub/file.js")]);
        assert_eq!(relative, PathValue::CwdRelative);

        let reset = PathValue::resolve(&[
            PathValue::Relative(PathBuf::from("sub")),
            PathValue::from_str("/public/style.css"),
        ]);
        assert_eq!(reset, PathValue::Rooted(PathBuf::from("/public/style.css")));

        let anchored = PathValue::resolve(&[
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
            PathValue::resolve(&[
                PathValue::Rooted(PathBuf::from("/app/nested")),
                PathValue::CwdRelative,
                PathValue::from_str("asset.txt"),
            ]),
            PathValue::CwdRelative
        );
        assert_eq!(
            PathValue::resolve(&[
                PathValue::CwdRelative,
                PathValue::Rooted(PathBuf::from("/app/nested")),
            ]),
            PathValue::Rooted(PathBuf::from("/app/nested"))
        );
    }

    #[test]
    fn relative_url_paths_reject_literals_the_url_parser_rewrites() {
        let base = Path::new("/app");
        assert_eq!(
            relative_url_path("./sub/../worker.mjs", base),
            Some(PathBuf::from("/app/worker.mjs"))
        );
        for literal in [
            "/app/worker.mjs",
            "//host/worker.mjs",
            "./worker.mjs?x",
            "./worker.mjs#f",
            "./w%20r.mjs",
            "src\\worker.mjs",
            "c:/worker.mjs",
            ".",
            "..",
            "./worker.mjs/.",
            "./worker.mjs/..",
            "./dir/",
            "",
            " ./worker.mjs",
            "./worker.mjs ",
            "./wor\tker.mjs",
            "./wor\u{0}ker.mjs",
        ] {
            assert_eq!(relative_url_path(literal, base), None, "{literal:?}");
        }
    }

    #[test]
    fn union_caps_at_max_union_and_widens_to_unknown() {
        let within = Value::union((0..MAX_UNION).map(|i| Value::String(format!("v{i}"))));
        assert!(matches!(within, Value::Union(ref items) if items.len() == MAX_UNION));
        let overflow = Value::union((0..=MAX_UNION).map(|i| Value::String(format!("v{i}"))));
        assert!(matches!(overflow, Value::Unknown));
    }

    #[test]
    fn join_and_dirname_collapse_empty_relative_paths_to_dot_and_stay_truthy() {
        let dot = PathValue::Relative(PathBuf::from("."));
        assert_eq!(PathValue::join(&[]), dot);
        assert_eq!(PathValue::join(&[PathValue::from_str("")]), dot);
        assert_eq!(
            PathValue::join(&[PathValue::from_str("a"), PathValue::from_str("..")]),
            dot
        );
        assert_eq!(PathValue::from_str("foo").dirname(), dot);
        assert_eq!(PathValue::from_str("").dirname(), dot);
        assert_eq!(
            PathValue::from_str("a/b").dirname(),
            PathValue::Relative(PathBuf::from("a"))
        );
        assert_eq!(
            PathValue::Rooted(PathBuf::from("/")).dirname(),
            PathValue::Rooted(PathBuf::from("/"))
        );
        assert_eq!(Value::Path(dot).truthiness(), Some(true));
        assert_eq!(
            Value::Path(PathValue::from_str("")).truthiness(),
            Some(false)
        );
    }
}
