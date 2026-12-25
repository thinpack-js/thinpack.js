use thinpack_ops::{OpDecl, op2};
use url::{Host, Origin, Url};

const SCHEME_END: usize = 0;
const USER_START: usize = 1;
const USER_END: usize = 2;
const PASS_START: usize = 3;
const PASS_END: usize = 4;
const HOST_START: usize = 5;
const HOST_END: usize = 6;
const PORT_END: usize = 7;
const PATH_START: usize = 8;
const PATH_END: usize = 9;
const QUERY_START: usize = 10;
const QUERY_END: usize = 11;
const HASH_START: usize = 12;
const HASH_END: usize = 13;
const ORIGIN_KIND: usize = 14;
const ORIGIN_END: usize = 15;
const OFFSET_COUNT: usize = 16;

const ORIGIN_OPAQUE: u32 = 0;
const ORIGIN_HREF_PREFIX: u32 = 1;
const ORIGIN_SCHEME_HOST: u32 = 2;
const ORIGIN_BLOB_PREFIX: u32 = 3;
const ORIGIN_SUFFIX: u32 = 4;

pub(crate) const OPS: &[OpDecl] = &[
    op_url_parse(),
    op_url_can_parse(),
    op_url_apply(),
    op_url_domain_to_ascii(),
];

#[op2]
#[string]
fn op_url_parse(#[string] input: &str, #[string] base: &str, #[buffer] out: &mut [u8]) -> String {
    parse(input, base).map_or_default(|url| encode(url, out))
}

#[op2]
fn op_url_can_parse(#[string] input: &str, #[string] base: &str) -> bool {
    parse(input, base).is_ok()
}

fn parse(input: &str, base: &str) -> Result<Url, url::ParseError> {
    if base.is_empty() {
        return Url::parse(input);
    }
    let base = Url::parse(base)?;
    Url::options().base_url(Some(&base)).parse(input)
}

#[op2]
#[string]
fn op_url_apply(
    #[string] href: &str,
    #[string] name: &str,
    #[string] value: &str,
    #[buffer] out: &mut [u8],
) -> String {
    let Ok(mut url) = Url::parse(href) else {
        return String::new();
    };

    match name {
        "href" => match Url::parse(value) {
            Ok(replacement) => url = replacement,
            Err(_) => return String::new(),
        },
        "protocol" => {
            let _ = url.set_scheme(value.strip_suffix(':').unwrap_or(value));
        }
        "username" => {
            let _ = url.set_username(value);
        }
        "password" => {
            let password = if value.is_empty() { None } else { Some(value) };
            let _ = url.set_password(password);
        }
        "host" => set_host(&mut url, value),
        "hostname" => {
            let _ = url.set_host(Some(value));
        }
        "port" => set_port(&mut url, value),
        "pathname" => {
            if !url.cannot_be_a_base() {
                url.set_path(value);
            }
        }
        "search" => {
            if value.is_empty() {
                url.set_query(None);
            } else {
                url.set_query(Some(value.strip_prefix('?').unwrap_or(value)));
            }
        }
        "hash" => {
            if value.is_empty() {
                url.set_fragment(None);
            } else {
                url.set_fragment(Some(value.strip_prefix('#').unwrap_or(value)));
            }
        }
        _ => {}
    }

    encode(url, out)
}

#[op2]
#[string]
fn op_url_domain_to_ascii(#[string] domain: &str) -> String {
    Host::parse(domain).map_or_default(|host| host.to_string())
}

const fn port_digits(port: u16) -> usize {
    match port {
        0..=9 => 1,
        10..=99 => 2,
        100..=999 => 3,
        1000..=9999 => 4,
        10000..=u16::MAX => 5,
    }
}

fn authority_offsets(
    href: &str,
    url: &Url,
    scheme_end: usize,
) -> (usize, usize, usize, usize, usize, usize, usize) {
    let bytes = href.as_bytes();
    let after_slashes = scheme_end + 3;
    let user_end = after_slashes + url.username().len();
    let (user_start, user_end, pass_start, pass_end, host_start) = url.password().map_or_else(
        || {
            if bytes.get(user_end) == Some(&b':') && bytes.get(user_end + 1) == Some(&b'@') {
                (after_slashes, user_end, 0, 0, user_end + 2)
            } else if bytes.get(user_end) == Some(&b'@') {
                (after_slashes, user_end, 0, 0, user_end + 1)
            } else {
                (0, 0, 0, 0, after_slashes)
            }
        },
        |password| {
            let pass_start = user_end + 1;
            let pass_end = pass_start + password.len();
            (after_slashes, user_end, pass_start, pass_end, pass_end + 1)
        },
    );
    let host_end = host_start + url.host_str().map_or(0, str::len);
    let port_end = url
        .port()
        .map_or(host_end, |port| host_end + 1 + port_digits(port));
    (
        user_start, user_end, pass_start, pass_end, host_start, host_end, port_end,
    )
}

fn encode_origin(
    url: &Url,
    href: &str,
    has_authority: bool,
    has_userinfo: bool,
    port_end_utf16: u32,
    mut to_utf16: impl FnMut(usize) -> u32,
) -> (u32, u32, Option<String>) {
    // Compute origin without calling `url.origin()` or allocating
    // `ascii_serialization()` on the common schemes (WHATWG URL §4.5).
    match url.scheme() {
        "http" | "https" | "ws" | "wss" | "ftp" if has_authority && url.host().is_some() => {
            if has_userinfo {
                (ORIGIN_SCHEME_HOST, 0, None)
            } else {
                (ORIGIN_HREF_PREFIX, port_end_utf16, None)
            }
        }
        "blob" => {
            let origin = url.origin();
            if let Origin::Tuple(..) = origin {
                let serialized = origin.ascii_serialization();
                if href
                    .strip_prefix("blob:")
                    .is_some_and(|rest| rest.starts_with(&serialized))
                {
                    // `"blob:"` and `ascii_serialization()` are pure ASCII, so UTF-16 length == byte length.
                    (
                        ORIGIN_BLOB_PREFIX,
                        u32::try_from(5 + serialized.len()).unwrap_or(u32::MAX),
                        None,
                    )
                } else {
                    (ORIGIN_SUFFIX, to_utf16(href.len()), Some(serialized))
                }
            } else {
                (ORIGIN_OPAQUE, 0, None)
            }
        }
        _ => (ORIGIN_OPAQUE, 0, None),
    }
}

fn encode(url: Url, out: &mut [u8]) -> String {
    debug_assert!(out.len() >= OFFSET_COUNT * 4);
    let (offsets, suffix) = {
        let href = url.as_str();
        let is_ascii = href.is_ascii();
        let mut cursor_byte = 0usize;
        let mut cursor_utf16 = 0usize;
        let mut to_utf16 = |offset: usize| -> u32 {
            if is_ascii || offset == 0 {
                return u32::try_from(offset).unwrap_or(u32::MAX);
            }
            debug_assert!(offset >= cursor_byte);
            if offset > cursor_byte {
                cursor_utf16 += href[cursor_byte..offset].encode_utf16().count();
                cursor_byte = offset;
            }
            u32::try_from(cursor_utf16).unwrap_or(u32::MAX)
        };

        let scheme = url.scheme();
        let scheme_end = scheme.len();
        let has_authority = href
            .get(scheme_end + 1..)
            .is_some_and(|rest| rest.starts_with("//"));

        let (
            user_start,
            user_end,
            pass_start,
            pass_end,
            host_start,
            host_end,
            port_end,
            path_start,
        ) = if has_authority {
            let (u_start, u_end, p_start, p_end, h_start, h_end, h_port_end) =
                authority_offsets(href, &url, scheme_end);
            (
                u_start, u_end, p_start, p_end, h_start, h_end, h_port_end, h_port_end,
            )
        } else {
            (0, 0, 0, 0, 0, 0, 0, scheme_end + 1)
        };

        let path_end = path_start + url.path().len();
        let raw_query = url.query();
        let (query_start, query_end) = raw_query
            .filter(|query| !query.is_empty())
            .map_or((0, 0), |query| (path_end, path_end + 1 + query.len()));
        let after_query = raw_query.map_or(path_end, |query| path_end + 1 + query.len());
        let (hash_start, hash_end) = url
            .fragment()
            .filter(|fragment| !fragment.is_empty())
            .map_or((0, 0), |fragment| {
                (after_query, after_query + 1 + fragment.len())
            });

        let mut offsets = [0u32; OFFSET_COUNT];
        offsets[SCHEME_END] = to_utf16(scheme_end);
        offsets[USER_START] = to_utf16(user_start);
        offsets[USER_END] = to_utf16(user_end);
        offsets[PASS_START] = to_utf16(pass_start);
        offsets[PASS_END] = to_utf16(pass_end);
        offsets[HOST_START] = to_utf16(host_start);
        offsets[HOST_END] = to_utf16(host_end);
        offsets[PORT_END] = to_utf16(port_end);
        offsets[PATH_START] = to_utf16(path_start);
        offsets[PATH_END] = to_utf16(path_end);
        offsets[QUERY_START] = to_utf16(query_start);
        offsets[QUERY_END] = to_utf16(query_end);
        offsets[HASH_START] = to_utf16(hash_start);
        offsets[HASH_END] = to_utf16(hash_end);

        let (origin_kind, origin_end, suffix) = encode_origin(
            &url,
            href,
            has_authority,
            host_start != scheme_end + 3,
            offsets[PORT_END],
            to_utf16,
        );
        offsets[ORIGIN_KIND] = origin_kind;
        offsets[ORIGIN_END] = origin_end;
        (offsets, suffix)
    };

    for (slot, value) in out.as_chunks_mut::<4>().0.iter_mut().zip(offsets) {
        *slot = value.to_ne_bytes();
    }

    let mut combined = String::from(url);
    if let Some(origin) = suffix {
        combined.reserve(1 + origin.len());
        combined.push('\0');
        combined.push_str(&origin);
    }
    combined
}

fn set_host(url: &mut Url, value: &str) {
    let (host, port) = split_host_port(value);
    if url.set_host(Some(host)).is_err() {
        return;
    }
    if let Some(port) = port
        && !port.is_empty()
    {
        set_port(url, port);
    }
}

fn split_host_port(value: &str) -> (&str, Option<&str>) {
    let host_end = value.strip_prefix('[').map_or_else(
        || value.find(':').unwrap_or(value.len()),
        |rest| rest.find(']').map_or(value.len(), |end| end + 2),
    );
    (&value[..host_end], value[host_end..].strip_prefix(':'))
}

fn set_port(url: &mut Url, value: &str) {
    if value.is_empty() {
        let _ = url.set_port(None);
        return;
    }
    let end = value.bytes().take_while(u8::is_ascii_digit).count();
    if let Ok(port) = value[..end].parse::<u16>() {
        let _ = url.set_port(Some(port));
    }
}

#[cfg(test)]
mod tests {
    use url::Url;

    use super::{
        HASH_END, HASH_START, HOST_END, HOST_START, OFFSET_COUNT, ORIGIN_BLOB_PREFIX, ORIGIN_END,
        ORIGIN_HREF_PREFIX, ORIGIN_KIND, ORIGIN_OPAQUE, ORIGIN_SCHEME_HOST, ORIGIN_SUFFIX,
        PASS_END, PASS_START, PATH_END, PATH_START, PORT_END, QUERY_END, QUERY_START, SCHEME_END,
        USER_END, USER_START, encode,
    };

    fn decode(input: &str) -> (String, [u32; OFFSET_COUNT]) {
        let url = Url::parse(input).expect("valid url");
        let mut bytes = [0u8; OFFSET_COUNT * 4];
        let encoded = encode(url, &mut bytes);
        let mut offsets = [0u32; OFFSET_COUNT];
        for (slot, &chunk) in offsets.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *slot = u32::from_ne_bytes(chunk);
        }
        (encoded, offsets)
    }

    fn slice_utf16(text: &str, start: u32, end: u32) -> String {
        if start == end {
            return String::new();
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        String::from_utf16(&units[start as usize..end as usize]).expect("valid utf16 slice")
    }

    fn origin_of(raw: &str, o: &[u32; OFFSET_COUNT]) -> String {
        match o[ORIGIN_KIND] {
            ORIGIN_OPAQUE => "null".to_owned(),
            ORIGIN_HREF_PREFIX => slice_utf16(raw, 0, o[ORIGIN_END]),
            ORIGIN_SCHEME_HOST => format!(
                "{}//{}",
                slice_utf16(raw, 0, o[SCHEME_END] + 1),
                slice_utf16(raw, o[HOST_START], o[PORT_END]),
            ),
            ORIGIN_BLOB_PREFIX => slice_utf16(raw, 5, o[ORIGIN_END]),
            ORIGIN_SUFFIX => {
                let units: Vec<u16> = raw.encode_utf16().collect();
                String::from_utf16(&units[o[ORIGIN_END] as usize + 1..]).expect("valid origin")
            }
            kind => panic!("unexpected origin kind {kind}"),
        }
    }

    #[test]
    fn encodes_all_url_components() {
        let (href, o) = decode("https://user:pass@example.com:8443/a/b?k=1#frag");
        assert_eq!(href, "https://user:pass@example.com:8443/a/b?k=1#frag");
        assert_eq!(slice_utf16(&href, 0, o[SCHEME_END] + 1), "https:");
        assert_eq!(slice_utf16(&href, o[USER_START], o[USER_END]), "user");
        assert_eq!(slice_utf16(&href, o[PASS_START], o[PASS_END]), "pass");
        assert_eq!(
            slice_utf16(&href, o[HOST_START], o[PORT_END]),
            "example.com:8443"
        );
        assert_eq!(
            slice_utf16(&href, o[HOST_START], o[HOST_END]),
            "example.com"
        );
        assert_eq!(slice_utf16(&href, o[HOST_END] + 1, o[PORT_END]), "8443");
        assert_eq!(slice_utf16(&href, o[PATH_START], o[PATH_END]), "/a/b");
        assert_eq!(slice_utf16(&href, o[QUERY_START], o[QUERY_END]), "?k=1");
        assert_eq!(slice_utf16(&href, o[HASH_START], o[HASH_END]), "#frag");
        assert_eq!(o[ORIGIN_KIND], ORIGIN_SCHEME_HOST);
        assert_eq!(origin_of(&href, &o), "https://example.com:8443");
    }

    #[test]
    fn blob_url_inherits_inner_origin() {
        let (href, o) =
            decode("blob:https://example.com:8443/550e8400-e29b-41d4-a716-446655440000");
        assert_eq!(o[ORIGIN_KIND], ORIGIN_BLOB_PREFIX);
        assert_eq!(origin_of(&href, &o), "https://example.com:8443");

        let (file_href, file_o) = decode("file:///tmp/example.txt");
        assert_eq!(file_o[ORIGIN_KIND], ORIGIN_OPAQUE);
        assert_eq!(origin_of(&file_href, &file_o), "null");
        assert_eq!(
            slice_utf16(&file_href, file_o[PATH_START], file_o[PATH_END]),
            "/tmp/example.txt"
        );
    }

    #[test]
    fn handles_empty_query_ipv6_and_non_ascii_offsets() {
        let (href, o) = decode("https://[::1]:443/a?#frag");
        assert_eq!(href, "https://[::1]/a?#frag");
        assert_eq!(slice_utf16(&href, o[HOST_START], o[HOST_END]), "[::1]");
        assert_eq!(o[PORT_END], o[HOST_END]);
        assert_eq!(slice_utf16(&href, o[PATH_START], o[PATH_END]), "/a");
        assert_eq!(slice_utf16(&href, o[QUERY_START], o[QUERY_END]), "");
        assert_eq!(slice_utf16(&href, o[HASH_START], o[HASH_END]), "#frag");
        assert_eq!(o[ORIGIN_KIND], ORIGIN_HREF_PREFIX);
        assert_eq!(origin_of(&href, &o), "https://[::1]");

        let (data_href, data_o) = decode("data:text/plain,\u{1F389}#hi");
        assert_eq!(
            slice_utf16(&data_href, data_o[PATH_START], data_o[PATH_END]),
            "text/plain,%F0%9F%8E%89"
        );
        assert_eq!(
            slice_utf16(&data_href, data_o[HASH_START], data_o[HASH_END]),
            "#hi"
        );
    }

    #[test]
    fn fast_origin_matches_url_crate_across_schemes_and_non_ascii() {
        for input in [
            "http://example.com/a",
            "http://example.com:80/a",
            "http://example.com:8080/a",
            "https://user:pass@example.com:443/café?q=🎉#é",
            "https://user:@example.com:8443/p",
            "https://[::1]:8443/a",
            "ws://example.com:80/chat",
            "wss://example.com:9000/chat",
            "ftp://user@ftp.example.com:21/file",
            "ftp://ftp.example.com:2121/file",
            "file:///tmp/test.txt",
            "blob:https://example.com:8443/uuid",
            "blob:https://user:pass@example.com/uuid",
            "blob:file:///tmp/test.txt",
            "data:text/plain;base64,SGVsbG8=",
            "mailto:user@example.com",
            "custom://example.com:1234/path?x=1#y",
            "https://bücher.example/straße?k=🎉#💡",
        ] {
            let parsed = Url::parse(input).expect("valid url");
            let expected = parsed.origin().ascii_serialization();
            let (raw, o) = decode(input);
            assert_eq!(origin_of(&raw, &o), expected, "origin mismatch for {input}");
        }
    }
}
