use std::fmt::Write as _;

use thinpack_ops::{OpDecl, op2};
use url::{Host, Url};

pub(crate) const OPS: &[OpDecl] = &[
    op_url_parse(),
    op_url_can_parse(),
    op_url_apply(),
    op_url_domain_to_ascii(),
];

#[op2]
#[string]
fn op_url_parse(#[string] input: &str, #[string] base: &str) -> String {
    parse(input, base).map_or_default(|url| encode(&url))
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
fn op_url_apply(#[string] href: &str, #[string] name: &str, #[string] value: &str) -> String {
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

    encode(&url)
}

#[op2]
#[string]
fn op_url_domain_to_ascii(#[string] domain: &str) -> String {
    Host::parse(domain).map_or_default(|host| host.to_string())
}

fn encode(url: &Url) -> String {
    let href = url.as_str();
    let scheme = url.scheme();
    let username = url.username();
    let password = url.password().unwrap_or_default();
    let hostname = url.host_str().unwrap_or_default();
    let port = url.port();
    let path = url.path();
    let query = url.query().filter(|query| !query.is_empty());
    let fragment = url.fragment().filter(|fragment| !fragment.is_empty());
    let origin = url.origin().ascii_serialization();

    // `u16` takes at most 5 ASCII digits; `host` adds `:<port>` (6) and `port` adds `<port>` (5).
    let port_extra = if port.is_some() { 11 } else { 0 };
    let capacity = href.len()
        + scheme.len()
        + 1
        + username.len()
        + password.len()
        + hostname.len() * 2
        + port_extra
        + path.len()
        + query.map_or(0, |query| query.len() + 1)
        + fragment.map_or(0, |fragment| fragment.len() + 1)
        + origin.len()
        + 10;

    let mut out = String::with_capacity(capacity);
    out.push_str(href);
    out.push('\0');
    out.push_str(scheme);
    out.push_str(":\0");
    out.push_str(username);
    out.push('\0');
    out.push_str(password);
    out.push('\0');
    out.push_str(hostname);
    if let Some(port) = port {
        let _ = write!(out, ":{port}");
    }
    out.push('\0');
    out.push_str(hostname);
    out.push('\0');
    if let Some(port) = port {
        let _ = write!(out, "{port}");
    }
    out.push('\0');
    out.push_str(path);
    out.push('\0');
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
    }
    out.push('\0');
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    out.push('\0');
    out.push_str(&origin);
    out
}

fn set_host(url: &mut Url, value: &str) {
    let (host, port) = split_host_port(value);
    if url.set_host(Some(host)).is_err() {
        return;
    }
    if let Some(port) = port {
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

    use super::encode;

    #[test]
    fn encodes_all_url_components() {
        let url = Url::parse("https://user:pass@example.com:8443/a/b?k=1#frag").expect("valid url");
        let encoded = encode(&url);
        let parts: Vec<&str> = encoded.split('\0').collect();
        assert_eq!(
            parts,
            [
                "https://user:pass@example.com:8443/a/b?k=1#frag",
                "https:",
                "user",
                "pass",
                "example.com:8443",
                "example.com",
                "8443",
                "/a/b",
                "?k=1",
                "#frag",
                "https://example.com:8443",
            ]
        );
    }

    #[test]
    fn blob_url_inherits_inner_origin() {
        let url = Url::parse("blob:https://example.com:8443/550e8400-e29b-41d4-a716-446655440000")
            .expect("valid blob url");
        let encoded = encode(&url);
        let parts: Vec<&str> = encoded.split('\0').collect();
        assert_eq!(parts[10], "https://example.com:8443");

        let file = Url::parse("file:///tmp/example.txt").expect("valid file url");
        let file_encoded = encode(&file);
        let file_parts: Vec<&str> = file_encoded.split('\0').collect();
        assert_eq!(file_parts[10], "null");
    }
}
