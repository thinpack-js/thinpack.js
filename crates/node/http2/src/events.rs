//! Typed results shared by the HTTP/2 ops and `node:http2`.
//!
//! Node bindings return structured values instead of hand-encoded byte blobs: results
//! derive `Serialize` through `thinpack_ops::serde`, so the Rust shape and the
//! JavaScript consumer are the same declaration. Events are adjacently tagged (`{ type, value }`)
//! so JavaScript dispatches on a stable name, header entries are `[name, value]` tuples of
//! Latin-1 strings that keep the HTTP/2 field bytes without inventing an object, and payloads use
//! `Uint8Array`s. Other built-in modules can adopt the same convention when their hand-written
//! encodings are next touched.

use std::fmt;

use h2::RecvStream;
use http::{HeaderMap, Request};
use thinpack_ops::JsBuffer;
use thinpack_ops::serde::de::{self, Visitor};
use thinpack_ops::serde::{Deserialize, Deserializer, Serialize, Serializer};

/// An HTTP/2 field name or value as a Latin-1 string.
///
/// HTTP/2 field bytes are not required to be UTF-8, while JavaScript strings are UTF-16 code
/// units. Each byte maps to the code unit with the same value (`0..=0xFF`), matching the V8
/// one-byte-string representation the old bindings used. Strings carrying any code point above
/// `U+00FF` are rejected on the way in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ByteString(Vec<u8>);

impl ByteString {
    fn as_latin1(&self) -> String {
        self.0.iter().copied().map(char::from).collect()
    }
}

impl From<&str> for ByteString {
    fn from(text: &str) -> Self {
        Self(text.as_bytes().to_vec())
    }
}

impl From<&[u8]> for ByteString {
    fn from(bytes: &[u8]) -> Self {
        Self(bytes.to_vec())
    }
}

impl From<Vec<u8>> for ByteString {
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

impl From<ByteString> for Vec<u8> {
    fn from(value: ByteString) -> Self {
        value.0
    }
}

impl Serialize for ByteString {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if self.0.is_ascii() {
            let text = std::str::from_utf8(&self.0).expect("ascii bytes are valid UTF-8");
            return serializer.serialize_str(text);
        }
        serializer.serialize_str(&self.as_latin1())
    }
}

struct ByteStringVisitor;

impl Visitor<'_> for ByteStringVisitor {
    type Value = ByteString;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a Latin-1 string")
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        let mut bytes = Vec::with_capacity(value.len());
        for character in value.chars() {
            let byte = u8::try_from(u32::from(character))
                .map_err(|_| E::invalid_value(de::Unexpected::Str(value), &"a Latin-1 string"))?;
            bytes.push(byte);
        }
        Ok(ByteString(bytes))
    }
}

impl<'de> Deserialize<'de> for ByteString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_str(ByteStringVisitor)
    }
}

/// HTTP/2 fields in wire order. Duplicates and `set-cookie` are meaningful, so this is a list
/// of pairs rather than an object.
pub(crate) type Headers = Vec<(ByteString, ByteString)>;

pub(crate) fn header_entries(headers: &HeaderMap) -> Headers {
    headers
        .iter()
        .map(|(name, value)| {
            (
                ByteString::from(name.as_str()),
                ByteString::from(value.as_bytes()),
            )
        })
        .collect()
}

pub(crate) fn request_entries(request: &Request<RecvStream>) -> Headers {
    let mut entries: Headers = vec![(
        ByteString::from(":method"),
        ByteString::from(request.method().as_str()),
    )];
    if let Some(scheme) = request.uri().scheme_str() {
        entries.push((ByteString::from(":scheme"), ByteString::from(scheme)));
    }
    if let Some(authority) = request.uri().authority() {
        entries.push((
            ByteString::from(":authority"),
            ByteString::from(authority.as_str()),
        ));
    }
    if let Some(path) = request.uri().path_and_query() {
        entries.push((ByteString::from(":path"), ByteString::from(path.as_str())));
    }
    entries.extend(header_entries(request.headers()));
    entries
}

#[derive(Debug, Serialize)]
#[serde(crate = "thinpack_ops::serde", tag = "type", content = "value")]
pub(crate) enum StreamEvent {
    #[serde(rename = "response")]
    Response {
        #[serde(rename = "endStream")]
        end_stream: bool,
        status: u16,
        headers: Headers,
    },
    #[serde(rename = "data")]
    Data(JsBuffer),
    #[serde(rename = "trailers")]
    Trailers(Headers),
    #[serde(rename = "end")]
    End,
    #[serde(rename = "close")]
    Close { reason: u32 },
    #[serde(rename = "error")]
    Failure(String),
}

#[derive(Debug, Serialize)]
#[serde(crate = "thinpack_ops::serde", tag = "type", content = "value")]
pub(crate) enum SessionEvent {
    #[serde(rename = "stream")]
    Stream { id: u32, headers: Headers },
    #[serde(rename = "goaway")]
    Goaway {
        code: u32,
        #[serde(rename = "lastStreamId")]
        last_stream_id: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        opaque: Option<JsBuffer>,
    },
    #[serde(rename = "close")]
    Close,
    #[serde(rename = "error")]
    Failure(String),
}

#[derive(Clone, Debug, Serialize)]
#[serde(crate = "thinpack_ops::serde")]
pub(crate) struct SessionInfo {
    pub local: String,
    pub remote: String,
}

#[derive(Debug, Serialize)]
#[serde(crate = "thinpack_ops::serde")]
pub(crate) struct ListenerInfo {
    pub id: u32,
    pub local: String,
}

#[cfg(test)]
mod tests {
    use thinpack_ops::{OpError, OpValue, from_serde, to_serde};

    use super::{ByteString, Headers, ListenerInfo, SessionEvent, SessionInfo, StreamEvent};

    fn text(value: &str) -> OpValue {
        OpValue::Text(value.to_owned())
    }

    fn number(value: u32) -> OpValue {
        OpValue::Number(f64::from(value))
    }

    fn headers(values: &[(&str, &str)]) -> OpValue {
        OpValue::Array(
            values
                .iter()
                .map(|(name, value)| OpValue::Array(vec![text(name), text(value)]))
                .collect(),
        )
    }

    fn field<'a>(value: &'a OpValue, name: &str) -> &'a OpValue {
        let OpValue::Object(entries) = value else {
            panic!("expected object, got {value:?}");
        };
        entries
            .iter()
            .find_map(|(key, value)| (key == name).then_some(value))
            .unwrap_or_else(|| panic!("missing field `{name}` in {value:?}"))
    }

    #[test]
    fn byte_string_preserves_latin1_bytes_and_rejects_non_latin1() {
        let bytes = ByteString::from(&[0x00, 0x7f, 0x80, 0xff][..]);
        let serialized = to_serde(&bytes).expect("serialize byte string");
        assert_eq!(serialized, text("\u{0}\u{7f}\u{80}\u{ff}"));
        assert_eq!(
            from_serde::<ByteString>(&serialized).expect("deserialize"),
            bytes
        );

        assert_eq!(
            from_serde::<ByteString>(&text("caf\u{e9}")).expect("latin1"),
            ByteString::from(&[b'c', b'a', b'f', 0xe9][..])
        );
        let error = from_serde::<ByteString>(&text("\u{20ac}")).expect_err("non-latin1");
        assert_eq!(error.name, "TypeError");
        assert!(matches!(
            from_serde::<ByteString>(&number(1)),
            Err(OpError { .. })
        ));
    }

    #[test]
    fn headers_round_trip_as_latin1_pair_arrays() {
        let input = headers(&[("set-cookie", "a=\u{ff}"), ("x-repeat", "one")]);
        let parsed = from_serde::<Headers>(&input).expect("deserialize headers");
        assert_eq!(
            parsed,
            vec![
                (
                    ByteString::from("set-cookie"),
                    ByteString::from(&b"a=\xff"[..]),
                ),
                (ByteString::from("x-repeat"), ByteString::from("one"),),
            ]
        );
        assert_eq!(to_serde(&parsed).expect("serialize headers"), input);
    }

    #[test]
    fn stream_events_keep_adjacent_tagged_shapes() {
        let response = to_serde(&StreamEvent::Response {
            end_stream: true,
            status: 204,
            headers: vec![(ByteString::from("x"), ByteString::from("y"))],
        })
        .expect("response");
        assert_eq!(
            response,
            OpValue::Object(vec![
                ("type".into(), text("response")),
                (
                    "value".into(),
                    OpValue::Object(vec![
                        ("endStream".into(), OpValue::Bool(true)),
                        ("status".into(), number(204)),
                        ("headers".into(), headers(&[("x", "y")]),),
                    ]),
                ),
            ])
        );

        assert_eq!(
            to_serde(&StreamEvent::Data(vec![1, 2, 255].into())).expect("data"),
            OpValue::Object(vec![
                ("type".into(), text("data")),
                ("value".into(), OpValue::Bytes(vec![1, 2, 255])),
            ])
        );
        assert_eq!(
            to_serde(&StreamEvent::Trailers(vec![(
                ByteString::from("x"),
                ByteString::from("y"),
            )]))
            .expect("trailers"),
            OpValue::Object(vec![
                ("type".into(), text("trailers")),
                ("value".into(), headers(&[("x", "y")])),
            ])
        );
        assert_eq!(
            to_serde(&StreamEvent::End).expect("end"),
            OpValue::Object(vec![("type".into(), text("end"))])
        );
        assert_eq!(
            to_serde(&StreamEvent::Close { reason: 7 }).expect("close"),
            OpValue::Object(vec![
                ("type".into(), text("close")),
                (
                    "value".into(),
                    OpValue::Object(vec![("reason".into(), number(7))]),
                ),
            ])
        );
        assert_eq!(
            to_serde(&StreamEvent::Failure("boom".into())).expect("failure"),
            OpValue::Object(vec![
                ("type".into(), text("error")),
                ("value".into(), text("boom")),
            ])
        );
    }

    #[test]
    fn session_events_keep_adjacent_tagged_shapes() {
        let stream = to_serde(&SessionEvent::Stream {
            id: 3,
            headers: vec![(ByteString::from(":path"), ByteString::from("/"))],
        })
        .expect("stream");
        assert_eq!(
            stream,
            OpValue::Object(vec![
                ("type".into(), text("stream")),
                (
                    "value".into(),
                    OpValue::Object(vec![
                        ("id".into(), number(3)),
                        ("headers".into(), headers(&[(":path", "/")])),
                    ]),
                ),
            ])
        );

        let goaway = to_serde(&SessionEvent::Goaway {
            code: 0,
            last_stream_id: 5,
            opaque: Some(vec![0xde, 0xad].into()),
        })
        .expect("goaway");
        assert_eq!(
            goaway,
            OpValue::Object(vec![
                ("type".into(), text("goaway")),
                (
                    "value".into(),
                    OpValue::Object(vec![
                        ("code".into(), number(0)),
                        ("lastStreamId".into(), number(5)),
                        ("opaque".into(), OpValue::Bytes(vec![0xde, 0xad]),),
                    ]),
                ),
            ])
        );

        let empty = to_serde(&SessionEvent::Goaway {
            code: 0,
            last_stream_id: 5,
            opaque: None,
        })
        .expect("goaway without opaque");
        assert_eq!(
            empty,
            OpValue::Object(vec![
                ("type".into(), text("goaway")),
                (
                    "value".into(),
                    OpValue::Object(vec![
                        ("code".into(), number(0)),
                        ("lastStreamId".into(), number(5)),
                    ]),
                ),
            ])
        );
        assert_eq!(field(&empty, "type"), &text("goaway"));

        assert_eq!(
            to_serde(&SessionEvent::Close).expect("close"),
            OpValue::Object(vec![("type".into(), text("close"))])
        );
        assert_eq!(
            to_serde(&SessionEvent::Failure("boom".into())).expect("failure"),
            OpValue::Object(vec![
                ("type".into(), text("error")),
                ("value".into(), text("boom")),
            ])
        );
    }

    #[test]
    fn info_objects_keep_field_names() {
        assert_eq!(
            to_serde(&SessionInfo {
                local: "127.0.0.1:1".into(),
                remote: "127.0.0.1:2".into(),
            })
            .expect("session info"),
            OpValue::Object(vec![
                ("local".into(), text("127.0.0.1:1")),
                ("remote".into(), text("127.0.0.1:2")),
            ])
        );
        assert_eq!(
            to_serde(&ListenerInfo {
                id: 9,
                local: "127.0.0.1:3".into(),
            })
            .expect("listener info"),
            OpValue::Object(vec![
                ("id".into(), number(9)),
                ("local".into(), text("127.0.0.1:3")),
            ])
        );
    }
}
