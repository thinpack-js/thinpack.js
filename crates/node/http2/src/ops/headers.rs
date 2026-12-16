use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Request, Response, Version};
use thinpack_ops::JsErrorBox;

use crate::events::Headers;

use super::invalid;

fn pseudo_text(bytes: Vec<u8>) -> Result<String, JsErrorBox> {
    String::from_utf8(bytes).map_err(|_| invalid("pseudo-header is not UTF-8"))
}

fn parse_header_pair(name: &[u8], value: &[u8]) -> Result<(HeaderName, HeaderValue), JsErrorBox> {
    let name = HeaderName::from_bytes(name).map_err(|_| {
        invalid(&format!(
            "invalid header name {}",
            String::from_utf8_lossy(name)
        ))
    })?;
    let value = HeaderValue::from_bytes(value)
        .map_err(|_| invalid(&format!("invalid header value for {name}")))?;
    Ok((name, value))
}

pub(super) fn request_from_headers(headers: Headers) -> Result<Request<()>, JsErrorBox> {
    let mut method = "GET".to_owned();
    let mut scheme = "http".to_owned();
    let mut authority = String::new();
    let mut path = "/".to_owned();
    let mut fields = Vec::new();
    for (name, value) in headers {
        let name_bytes: Vec<u8> = name.into();
        let value_bytes: Vec<u8> = value.into();
        match name_bytes.as_slice() {
            b":method" => method = pseudo_text(value_bytes)?,
            b":scheme" => scheme = pseudo_text(value_bytes)?,
            b":authority" => authority = pseudo_text(value_bytes)?,
            b":path" => path = pseudo_text(value_bytes)?,
            _ => fields.push(parse_header_pair(&name_bytes, &value_bytes)?),
        }
    }
    let uri = if authority.is_empty() {
        format!("{scheme}://{path}")
    } else {
        format!("{scheme}://{authority}{path}")
    };
    let mut builder = Request::builder()
        .method(method.as_str())
        .version(Version::HTTP_2)
        .uri(uri);
    for (name, value) in fields {
        builder = builder.header(name, value);
    }
    builder
        .body(())
        .map_err(|error| invalid(&error.to_string()))
}

pub(super) fn response_from_headers(headers: Headers) -> Result<Response<()>, JsErrorBox> {
    let mut status = 200u16;
    let mut fields = Vec::new();
    for (name, value) in headers {
        let name_bytes: Vec<u8> = name.into();
        let value_bytes: Vec<u8> = value.into();
        if name_bytes == b":status" {
            let text = std::str::from_utf8(&value_bytes).map_err(|_| invalid("invalid :status"))?;
            status = text.parse().map_err(|_| invalid("invalid :status"))?;
        } else if name_bytes.starts_with(b":") {
            return Err(invalid(&format!(
                "unsupported pseudo header {}",
                String::from_utf8_lossy(&name_bytes)
            )));
        } else {
            fields.push(parse_header_pair(&name_bytes, &value_bytes)?);
        }
    }
    let mut builder = Response::builder().version(Version::HTTP_2).status(status);
    for (name, value) in fields {
        builder = builder.header(name, value);
    }
    builder
        .body(())
        .map_err(|error| invalid(&error.to_string()))
}

pub(super) fn trailers_from_headers(headers: Headers) -> Result<HeaderMap, JsErrorBox> {
    let mut trailers = HeaderMap::new();
    for (name, value) in headers {
        let name_bytes: Vec<u8> = name.into();
        let value_bytes: Vec<u8> = value.into();
        let (name, value) = parse_header_pair(&name_bytes, &value_bytes)?;
        trailers.append(name, value);
    }
    Ok(trailers)
}

#[cfg(test)]
mod tests {
    use crate::events::ByteString;

    use super::{request_from_headers, response_from_headers, trailers_from_headers};

    #[test]
    fn trailers_preserve_duplicate_header_names() {
        let trailers = trailers_from_headers(vec![
            (ByteString::from("x-dup"), ByteString::from("first")),
            (ByteString::from("x-dup"), ByteString::from("second")),
            (
                ByteString::from("x-latin1"),
                ByteString::from(&b"caf\xe9"[..]),
            ),
        ])
        .expect("trailers");

        let values: Vec<&[u8]> = trailers
            .get_all("x-dup")
            .iter()
            .map(http::HeaderValue::as_bytes)
            .collect();
        assert_eq!(values, vec![b"first".as_slice(), b"second".as_slice()]);
        assert_eq!(trailers["x-latin1"].as_bytes(), b"caf\xe9");
    }

    #[test]
    fn request_and_response_accept_latin1_header_values() {
        let request = request_from_headers(vec![
            (ByteString::from(":method"), ByteString::from("GET")),
            (ByteString::from(":scheme"), ByteString::from("https")),
            (
                ByteString::from(":authority"),
                ByteString::from("example.com"),
            ),
            (ByteString::from(":path"), ByteString::from("/")),
            (
                ByteString::from("x-obs"),
                ByteString::from(&[0x80, 0xff][..]),
            ),
        ])
        .expect("request");
        assert_eq!(request.headers()["x-obs"].as_bytes(), &[0x80, 0xff]);

        let response = response_from_headers(vec![
            (ByteString::from(":status"), ByteString::from("200")),
            (ByteString::from("x-obs"), ByteString::from(&b"val\xff"[..])),
        ])
        .expect("response");
        assert_eq!(response.headers()["x-obs"].as_bytes(), b"val\xff");
    }
}
