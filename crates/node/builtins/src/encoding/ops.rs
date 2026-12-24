use encoding_rs::{CoderResult, Decoder, DecoderResult, Encoding, REPLACEMENT};
use thinpack_engine::ResourceId;
use thinpack_ops::{OpDecl, OpState, op2};

pub(crate) const OPS: &[OpDecl] = &[
    op_legacy_decoder_close(),
    op_legacy_decoder_decode(),
    op_legacy_decoder_label(),
];

fn lookup_encoding(label: &str) -> Option<&'static Encoding> {
    Encoding::for_label(label.as_bytes()).filter(|&encoding| encoding != REPLACEMENT)
}

fn new_decoder(encoding: &'static Encoding, ignore_bom: bool) -> Decoder {
    if ignore_bom {
        encoding.new_decoder_without_bom_handling()
    } else {
        encoding.new_decoder()
    }
}

fn decode_bytes(decoder: &mut Decoder, bytes: &[u8], fatal: bool, last: bool) -> Option<String> {
    let mut out = String::with_capacity(bytes.len().saturating_add(16));
    let mut offset = 0;
    loop {
        let (done, read) = if fatal {
            let (result, read) =
                decoder.decode_to_string_without_replacement(&bytes[offset..], &mut out, last);
            match result {
                DecoderResult::InputEmpty => (true, read),
                DecoderResult::OutputFull => (false, read),
                DecoderResult::Malformed(_, _) => return None,
            }
        } else {
            let (result, read, _) = decoder.decode_to_string(&bytes[offset..], &mut out, last);
            (matches!(result, CoderResult::InputEmpty), read)
        };
        offset += read;
        if done {
            return Some(out);
        }
        let extra = decoder
            .max_utf8_buffer_length(bytes.len() - offset)
            .unwrap_or(16)
            .max(16);
        out.reserve(extra);
    }
}

/// Resolves a WHATWG `TextDecoder` label to its lowercase canonical name,
/// rejecting the `replacement` encoding to match Node.
#[op2]
#[string]
fn op_legacy_decoder_label(#[string] label: &str) -> Option<String> {
    lookup_encoding(label).map(|encoding| encoding.name().to_ascii_lowercase())
}

/// Decodes `bytes` using `encoding_rs`. Non-streaming calls avoid allocating an
/// `OpState` slot; streaming calls keep a `Decoder` resource alive until `!stream`
/// or a fatal decoding error.
#[op2]
#[serde]
fn op_legacy_decoder_decode(
    state: &mut OpState,
    #[string] encoding: &str,
    handle: Option<u32>,
    #[buffer] bytes: &[u8],
    fatal: bool,
    ignore_bom: bool,
    stream: bool,
) -> Option<(Option<u32>, String)> {
    let last = !stream;
    if let Some(id) = handle {
        let resource_id = ResourceId(id);
        let decoded = if stream {
            let decoder = state.get_resource_mut::<Decoder>(resource_id)?;
            decode_bytes(decoder, bytes, fatal, false)
        } else {
            let mut decoder = state.take_resource::<Decoder>(resource_id)?;
            decode_bytes(&mut decoder, bytes, fatal, true)
        };
        let Some(text) = decoded else {
            if stream {
                let _ = state.remove_resource(resource_id);
            }
            return None;
        };
        return Some((stream.then_some(id), text));
    }

    let enc = lookup_encoding(encoding)?;
    let mut decoder = new_decoder(enc, ignore_bom);
    let text = decode_bytes(&mut decoder, bytes, fatal, last)?;
    let next_handle = stream.then(|| state.insert_resource(decoder).0);
    Some((next_handle, text))
}

/// Releases an active streaming legacy `TextDecoder` resource when JS resets
/// after a non-decoding error (such as an invalid input argument).
#[op2]
fn op_legacy_decoder_close(state: &mut OpState, #[smi] handle: u32) {
    let _ = state.remove_resource(ResourceId(handle));
}
