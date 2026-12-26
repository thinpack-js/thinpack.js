use std::path::PathBuf;

use thinpack_loader::ModuleFs;
use thinpack_resolve::FileSystem;

/// Prepends a Node.js-style source line and caret (`^`) to a rendered uncaught
/// JavaScript exception when the failing stack frame's source is readable.
pub(crate) fn format_rendered_error(
    rendered: &str,
    fs: &ModuleFs,
    eval_source: Option<&str>,
) -> String {
    let Some(snippet) = source_snippet_for_error(rendered, fs, eval_source) else {
        return rendered.to_owned();
    };
    format!("{snippet}\n\n{rendered}")
}

#[derive(Debug, PartialEq, Eq)]
struct StackFrame<'a> {
    filename: &'a str,
    line: usize,
    column: usize,
}

fn source_snippet_for_error(
    rendered: &str,
    fs: &ModuleFs,
    eval_source: Option<&str>,
) -> Option<String> {
    for line in rendered.lines() {
        let is_property_block_start = line.starts_with("    at ") && line.ends_with(" {");
        if let Some(frame) = parse_stack_frame(line)
            && !is_internal_frame(frame.filename)
            && let Some(source) = read_frame_source(frame.filename, fs, eval_source)
            && let Some(snippet) = render_source_snippet(&frame, &source)
        {
            return Some(snippet);
        }
        if is_property_block_start {
            break;
        }
    }
    None
}

fn parse_stack_frame(line: &str) -> Option<StackFrame<'_>> {
    let rest = line.strip_prefix("    at ")?;
    let rest = rest.strip_suffix(" {").unwrap_or(rest);
    let location = if let Some(inner) = rest.strip_suffix(')') {
        let (_, loc) = inner.split_once(" (")?;
        loc
    } else {
        rest
    };
    let (before_col, col_str) = location.rsplit_once(':')?;
    let (filename, line_str) = before_col.rsplit_once(':')?;
    if filename.is_empty() {
        return None;
    }
    let line = line_str.parse::<usize>().ok().filter(|&n| n > 0)?;
    let column = col_str.parse::<usize>().ok().filter(|&n| n > 0)?;
    Some(StackFrame {
        filename,
        line,
        column,
    })
}

fn is_internal_frame(filename: &str) -> bool {
    filename.starts_with("node:")
        || filename.starts_with("thinpack:")
        || (filename.starts_with('<') && filename.ends_with('>'))
}

fn read_frame_source(filename: &str, fs: &ModuleFs, eval_source: Option<&str>) -> Option<String> {
    if is_eval_filename(filename) {
        return eval_source.map(str::to_owned);
    }
    let path = if filename.starts_with("file:") {
        thinpack_engine::path_from_file_url_str(filename)
    } else {
        Some(PathBuf::from(filename))
    };
    if let Some(path) = path
        && let Ok(bytes) = fs.read(&path)
        && let Ok(text) = String::from_utf8(bytes)
    {
        return Some(text);
    }
    thinpack_loader::lookup_source_map_content(filename)
}

fn is_eval_filename(filename: &str) -> bool {
    filename == "[eval]"
        || filename == "[worker eval]"
        || filename.ends_with("/[eval1]")
        || filename.ends_with("\\[eval1]")
}

fn render_source_snippet(frame: &StackFrame<'_>, source: &str) -> Option<String> {
    let raw_line = source.split('\n').nth(frame.line.checked_sub(1)?)?;
    let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
    let caret_prefix = build_caret_prefix(line, frame.column);
    Some(format!(
        "{}:{}\n{line}\n{caret_prefix}^",
        frame.filename, frame.line
    ))
}

fn build_caret_prefix(line: &str, column: usize) -> String {
    let target = column.saturating_sub(1);
    let mut prefix = String::with_capacity(target);
    for ch in line.chars().take(target) {
        prefix.push(if ch == '\t' { '\t' } else { ' ' });
    }
    prefix
}

#[cfg(test)]
mod tests {
    use super::{StackFrame, format_rendered_error, parse_stack_frame, render_source_snippet};
    use thinpack_loader::ModuleFs;

    #[test]
    fn parses_quickjs_stack_frames() {
        assert_eq!(
            parse_stack_frame("    at <anonymous> (/app/boom.js:1:11)"),
            Some(StackFrame {
                filename: "/app/boom.js",
                line: 1,
                column: 11,
            })
        );
        assert_eq!(
            parse_stack_frame("    at fail (file:///app/boom.mjs:4:9)"),
            Some(StackFrame {
                filename: "file:///app/boom.mjs",
                line: 4,
                column: 9,
            })
        );
        assert_eq!(
            parse_stack_frame("    at /app/bad.js:1:7"),
            Some(StackFrame {
                filename: "/app/bad.js",
                line: 1,
                column: 7,
            })
        );
        assert_eq!(
            parse_stack_frame(r"    at <anonymous> (C:\Users\dev\boom.js:3:5)"),
            Some(StackFrame {
                filename: r"C:\Users\dev\boom.js",
                line: 3,
                column: 5,
            })
        );
        assert_eq!(
            parse_stack_frame("    at run (/tmp/dir (1)/boom.js:2:8)"),
            Some(StackFrame {
                filename: "/tmp/dir (1)/boom.js",
                line: 2,
                column: 8,
            })
        );
        assert_eq!(
            parse_stack_frame("    at Object.<anonymous> (/app/boom.js:1:11) {"),
            Some(StackFrame {
                filename: "/app/boom.js",
                line: 1,
                column: 11,
            })
        );
        assert_eq!(
            parse_stack_frame("    at [eval]:1:15 {"),
            Some(StackFrame {
                filename: "[eval]",
                line: 1,
                column: 15,
            })
        );
        assert_eq!(parse_stack_frame("      at [eval]:1:39"), None);
        assert_eq!(parse_stack_frame("    at call (native)"), None);
        assert_eq!(parse_stack_frame("    at proxy (missing)"), None);
        assert_eq!(parse_stack_frame("Error: boom"), None);
    }

    #[test]
    fn renders_source_line_and_caret_preserving_tabs_and_stripping_cr() {
        let frame = StackFrame {
            filename: "/app/boom.js",
            line: 2,
            column: 14,
        };
        let source = "const x = 1;\r\n\t  throw new Error(\"boom\")\r\n";
        assert_eq!(
            render_source_snippet(&frame, source).as_deref(),
            Some("/app/boom.js:2\n\t  throw new Error(\"boom\")\n\t            ^")
        );
    }

    #[test]
    fn skips_internal_frames_and_renders_eval_and_host_files() {
        let rendered = "\
Error: boom
    at strictEqual (node:assert:42:10)
    at execute (thinpack:loader:106:12)
    at <anonymous> ([eval]:1:11)";
        let formatted =
            format_rendered_error(rendered, &ModuleFs::Host, Some("throw new Error(\"boom\")"));
        assert_eq!(
            formatted,
            format!("[eval]:1\nthrow new Error(\"boom\")\n          ^\n\n{rendered}")
        );

        let dir = std::env::temp_dir().join(format!("thinpack-err-format-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("boom.js");
        std::fs::write(&file, "const ok = 1;\nthrow new Error(\"boom\");\n").expect("write script");
        let host_rendered = format!(
            "Error: boom\n    at <anonymous> ({}:2:11)\n    at call (native)",
            file.display()
        );
        let host_formatted = format_rendered_error(&host_rendered, &ModuleFs::Host, None);
        assert_eq!(
            host_formatted,
            format!(
                "{}:2\nthrow new Error(\"boom\");\n          ^\n\n{host_rendered}",
                file.display()
            )
        );

        let missing = "Error: boom\n    at <anonymous> (/nonexistent/thinpack-missing.js:1:1)";
        assert_eq!(
            format_rendered_error(missing, &ModuleFs::Host, None),
            missing
        );

        let with_props = "Error: fail\n    at [eval]:1:15 {\n  code: 'E_CUSTOM'\n}";
        assert_eq!(
            format_rendered_error(
                with_props,
                &ModuleFs::Host,
                Some("const e = new Error(\"fail\"); throw e")
            ),
            format!(
                "[eval]:1\nconst e = new Error(\"fail\"); throw e\n              ^\n\n{with_props}"
            )
        );

        assert_eq!(
            format_rendered_error("oops", &ModuleFs::Host, Some("throw 'oops'")),
            "oops"
        );
        assert_eq!(
            format_rendered_error("{ a: 1 }", &ModuleFs::Host, Some("throw { a: 1 }")),
            "{ a: 1 }"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
