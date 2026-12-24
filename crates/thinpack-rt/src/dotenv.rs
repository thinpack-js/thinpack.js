use crate::self_exec::{ParsedSelfExec, parse_self_exec_args};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EnvFile {
    pub(crate) path: String,
    pub(crate) optional: bool,
}

pub(crate) fn read_env_files(
    node_options: Option<&str>,
    fork_exec_argv: &[String],
    handle_self_exec: bool,
) -> Result<ParsedSelfExec, String> {
    let mut env_files = Vec::new();
    if let Some(options) = node_options {
        let tokens = tokenize_node_options(options);
        collect_env_file_flags(&tokens, &mut env_files);
    }
    collect_env_file_flags(fork_exec_argv, &mut env_files);

    if handle_self_exec {
        let args: Vec<String> = std::env::args_os()
            .skip(1)
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let mut parsed = parse_self_exec_args(&args)?;
        env_files.extend(parsed.env_files);
        parsed.env_files = env_files;
        Ok(parsed)
    } else {
        Ok(ParsedSelfExec {
            action: None,
            env_files,
            script_offset: 0,
        })
    }
}

/// Tokenizes `NODE_OPTIONS` following Node's `ParseNodeOptionsEnvVariable`:
/// ASCII whitespace separates arguments, double quotes group spaces, and `\`
/// escapes the following character inside double quotes.
fn tokenize_node_options(value: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch.is_ascii_whitespace() {
            continue;
        }
        let mut token = String::new();
        let mut current = Some(ch);
        let mut in_quotes = false;
        while let Some(c) = current {
            if c == '"' {
                in_quotes = !in_quotes;
            } else if in_quotes && c == '\\' {
                if let Some(escaped) = chars.next() {
                    token.push(escaped);
                }
            } else if !in_quotes && c.is_ascii_whitespace() {
                break;
            } else {
                token.push(c);
            }
            current = chars.next();
        }
        if token == "--" {
            break;
        }
        tokens.push(token);
    }
    tokens
}

/// Parses `--env-file[=PATH]` and `--env-file-if-exists[=PATH]` starting at
/// `args[index]`.
///
/// Returns `Ok(None)` for unrelated arguments, `Ok(Some((file, consumed)))`
/// when matched, or `Err(flag)` when a bare flag lacks its path argument.
pub(crate) fn parse_env_file_flag(
    args: &[String],
    index: usize,
) -> Result<Option<(EnvFile, usize)>, &str> {
    let arg = args[index].as_str();
    let (optional, inline_path) = if let Some(path) = arg.strip_prefix("--env-file=") {
        (false, Some(path))
    } else if arg == "--env-file" {
        (false, None)
    } else if let Some(path) = arg.strip_prefix("--env-file-if-exists=") {
        (true, Some(path))
    } else if arg == "--env-file-if-exists" {
        (true, None)
    } else {
        return Ok(None);
    };
    let (path, consumed) = if let Some(path) = inline_path {
        (path.to_owned(), 1)
    } else {
        (args.get(index + 1).ok_or(arg)?.clone(), 2)
    };
    Ok(Some((EnvFile { path, optional }, consumed)))
}

fn collect_env_file_flags(args: &[String], out: &mut Vec<EnvFile>) {
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--" {
            break;
        }
        match parse_env_file_flag(args, index) {
            Ok(Some((file, consumed))) => {
                out.push(file);
                index += consumed;
            }
            Ok(None) | Err(_) => index += 1,
        }
    }
}

/// Parses `.env` entries following Node's `src/node_dotenv.cc` rules: `#`
/// comments, optional `export ` prefix, single-quoted literal values,
/// double-quoted values with `\n`/`\r`/`\t`/`\\`/`\"` escapes, and inline `#`
/// comments on unquoted values.
fn parse_dotenv(content: &str) -> Vec<(String, String)> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut entries = Vec::new();
    let bytes = content.as_bytes();
    let mut pos = 0;

    while pos < bytes.len() {
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        if bytes[pos] == b'#' {
            skip_to_eol(bytes, &mut pos);
            continue;
        }
        if content[pos..].starts_with("export") && matches!(bytes.get(pos + 6), Some(b' ' | b'\t'))
        {
            pos += 6;
            skip_horizontal_ws(bytes, &mut pos);
        }

        let key_start = pos;
        while pos < bytes.len() && !matches!(bytes[pos], b'=' | b'\r' | b'\n') {
            pos += 1;
        }
        if pos >= bytes.len() || bytes[pos] != b'=' {
            skip_to_eol(bytes, &mut pos);
            continue;
        }
        let key = content[key_start..pos].trim_end();
        pos += 1;
        if key.is_empty() {
            skip_to_eol(bytes, &mut pos);
            continue;
        }
        skip_horizontal_ws(bytes, &mut pos);

        let value = if let Some(quote @ (b'"' | b'\'' | b'`')) = bytes.get(pos).copied() {
            parse_quoted_value(content, &mut pos, quote)
        } else {
            let value_start = pos;
            while pos < bytes.len() && !matches!(bytes[pos], b'#' | b'\r' | b'\n') {
                pos += 1;
            }
            let value = content[value_start..pos].trim_end().to_owned();
            skip_to_eol(bytes, &mut pos);
            value
        };
        entries.push((key.to_owned(), value));
    }

    entries
}

const fn skip_horizontal_ws(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && matches!(bytes[*pos], b' ' | b'\t') {
        *pos += 1;
    }
}

const fn skip_to_eol(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && bytes[*pos] != b'\n' {
        *pos += 1;
    }
}

fn parse_quoted_value(content: &str, pos: &mut usize, quote: u8) -> String {
    let bytes = content.as_bytes();
    let start = *pos;
    *pos += 1;
    let mut value = String::new();
    let mut closed = false;
    while *pos < bytes.len() {
        let byte = bytes[*pos];
        if byte == quote {
            *pos += 1;
            closed = true;
            break;
        }
        if quote == b'"' && byte == b'\\' && *pos + 1 < bytes.len() {
            *pos += 1;
            match bytes[*pos] {
                b'n' => {
                    value.push('\n');
                    *pos += 1;
                }
                b'r' => {
                    value.push('\r');
                    *pos += 1;
                }
                b't' => {
                    value.push('\t');
                    *pos += 1;
                }
                _ => push_next_char(content, pos, &mut value),
            }
            continue;
        }
        push_next_char(content, pos, &mut value);
    }
    if closed {
        skip_to_eol(bytes, pos);
        return value;
    }
    *pos = start;
    let fallback_start = *pos;
    while *pos < bytes.len() && !matches!(bytes[*pos], b'#' | b'\r' | b'\n') {
        *pos += 1;
    }
    let fallback = content[fallback_start..*pos].trim_end().to_owned();
    skip_to_eol(bytes, pos);
    fallback
}

fn push_next_char(content: &str, pos: &mut usize, out: &mut String) {
    if let Some(ch) = content[*pos..].chars().next() {
        out.push(ch);
        *pos += ch.len_utf8();
    }
}

pub(crate) fn load_env_files(files: &[EnvFile]) -> Result<(), String> {
    for file in files {
        let content = match std::fs::read_to_string(&file.path) {
            Ok(content) => content,
            Err(error) if file.optional && error.kind() == std::io::ErrorKind::NotFound => {
                continue;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("{}: not found", file.path));
            }
            Err(error) => return Err(format!("{}: {error}", file.path)),
        };
        for (key, value) in parse_dotenv(&content) {
            if key.contains('\0') || value.contains('\0') {
                continue;
            }
            if std::env::var_os(&key).is_none() {
                // SAFETY: startup is single-threaded and no user code or worker threads run yet.
                unsafe {
                    std::env::set_var(&key, &value);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        EnvFile, collect_env_file_flags, load_env_files, parse_dotenv, tokenize_node_options,
    };

    #[test]
    fn tokenizes_node_options_with_quotes_and_escapes() {
        let tokens = tokenize_node_options(
            r#"--no-warnings  --env-file="/tmp/my dir/.env"  "--env-file-if-exists=/tmp/a\"b.env" -- --env-file=ignored"#,
        );
        assert_eq!(
            tokens,
            vec![
                "--no-warnings",
                "--env-file=/tmp/my dir/.env",
                r#"--env-file-if-exists=/tmp/a"b.env"#,
            ]
        );
    }

    #[test]
    fn collects_env_file_flags_and_ignores_unrelated_options() {
        let args: Vec<String> = [
            "--max-old-space-size=4096",
            "--env-file=.env",
            "--env-file",
            "second.env",
            "--env-file-if-exists=opt.env",
            "--env-file-if-exists",
            "opt2.env",
            "--",
            "--env-file=after-sep.env",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let mut files = Vec::new();
        collect_env_file_flags(&args, &mut files);
        assert_eq!(
            files,
            vec![
                EnvFile {
                    path: ".env".to_owned(),
                    optional: false,
                },
                EnvFile {
                    path: "second.env".to_owned(),
                    optional: false,
                },
                EnvFile {
                    path: "opt.env".to_owned(),
                    optional: true,
                },
                EnvFile {
                    path: "opt2.env".to_owned(),
                    optional: true,
                },
            ]
        );
    }

    #[test]
    fn parses_dotenv_matching_node_rules() {
        let content = "\
# comment\r\n\
  # indented\n\
SIMPLE=hello\n\
SPACED =  trimmed value  \n\
export EXPORTED=yes\n\
export=literal-key\n\
SINGLE='a # b\\nc'\n\
DOUBLE=\"a\\nb\\rc\\td\\\"e\\\\f\"\n\
MULTI=\"line1\nline2\"\n\
INLINE=foo # trailing\n\
INLINE_TIGHT=foo#bar\n\
EMPTY=\n\
EQ=a=b=c\n\
INVALID_NO_EQ\n\
UNCLOSED=\"raw # comment\n\
";
        assert_eq!(
            parse_dotenv(content),
            vec![
                ("SIMPLE".to_owned(), "hello".to_owned()),
                ("SPACED".to_owned(), "trimmed value".to_owned()),
                ("EXPORTED".to_owned(), "yes".to_owned()),
                ("export".to_owned(), "literal-key".to_owned()),
                ("SINGLE".to_owned(), r"a # b\nc".to_owned()),
                ("DOUBLE".to_owned(), "a\nb\rc\td\"e\\f".to_owned()),
                ("MULTI".to_owned(), "line1\nline2".to_owned()),
                ("INLINE".to_owned(), "foo".to_owned()),
                ("INLINE_TIGHT".to_owned(), "foo".to_owned()),
                ("EMPTY".to_owned(), String::new()),
                ("EQ".to_owned(), "a=b=c".to_owned()),
                ("UNCLOSED".to_owned(), "\"raw".to_owned()),
            ]
        );
    }

    #[test]
    fn loads_env_files_without_overwriting_existing_vars() {
        let dir = std::env::temp_dir().join(format!("thinpack-dotenv-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).expect("temp dir");
        let path = dir.join(".env");
        let existing = "THINPACK_DOTENV_TEST_EXISTING";
        let fresh = "THINPACK_DOTENV_TEST_FRESH";
        std::fs::write(&path, format!("{existing}=from_file\n{fresh}=from_file\n"))
            .expect("write env file");

        // SAFETY: unique variable names scoped to this unit test.
        unsafe {
            std::env::set_var(existing, "keep");
            std::env::remove_var(fresh);
        }

        let missing = dir.join("missing.env");
        let optional_missing = EnvFile {
            path: missing.to_string_lossy().into_owned(),
            optional: true,
        };
        load_env_files(&[optional_missing]).expect("optional missing succeeds");

        let required_missing = EnvFile {
            path: missing.to_string_lossy().into_owned(),
            optional: false,
        };
        assert!(load_env_files(&[required_missing]).is_err());

        let present = EnvFile {
            path: path.to_string_lossy().into_owned(),
            optional: false,
        };
        load_env_files(&[present]).expect("load existing env file");
        assert_eq!(std::env::var(existing).as_deref(), Ok("keep"));
        assert_eq!(std::env::var(fresh).as_deref(), Ok("from_file"));

        // SAFETY: clean up unique variable names scoped to this unit test.
        unsafe {
            std::env::remove_var(existing);
            std::env::remove_var(fresh);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
