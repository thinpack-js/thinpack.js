(() => {
  const { Buffer } = require("node:buffer");

  const kIncompleteCharactersStart = 0;
  const kIncompleteCharactersEnd = 4;
  const kMissingBytes = 4;
  const kBufferedBytes = 5;
  const kEncodingField = 6;
  const kSize = 7;

  const encodings = ["ascii", "utf8", "base64", "utf16le", "latin1", "hex", "buffer", "base64url"];

  const reset = (state) => {
    state[kMissingBytes] = 0;
    state[kBufferedBytes] = 0;
  };
  // Length of the multi-byte sequence that starts at `start` (2-4 bytes).
  // Only called on a leading byte that `incompleteUtf8Tail` has already
  // classified as the start of an incomplete sequence.
  const leadingSequenceLength = (bytes, start) => {
    const byte = bytes[start];
    if (byte >= 0xf0) return 4;
    if (byte >= 0xe0) return 3;
    return 2;
  };
  const incompleteUtf8Tail = (bytes) => {
    const length = bytes.length;
    for (let back = 1; back <= 3 && back <= length; back += 1) {
      const byte = bytes[length - back];
      if ((byte & 0xc0) === 0x80) continue;
      let expected;
      if (byte < 0x80) return 0;
      if (byte >= 0xf0) expected = 4;
      else if (byte >= 0xe0) expected = 3;
      else if (byte >= 0xc0) expected = 2;
      else return 0;
      return back < expected ? back : 0;
    }
    return 0;
  };

  // `kMissingBytes` is how many bytes the next chunk must still supply to
  // complete the buffered character: the full length of the leading sequence
  // minus what is already buffered.
  const decodeUtf8 = (state, buffer) => {
    const buffered = state[kBufferedBytes];
    const bytes =
      buffered === 0
        ? buffer
        : Buffer.concat([
            Buffer.from(state.subarray(kIncompleteCharactersStart, buffered)),
            buffer,
          ]);
    const tail = incompleteUtf8Tail(bytes);
    const complete = tail === 0 ? bytes.length : bytes.length - tail;
    const decoded = bytes.toString("utf8", 0, complete);
    state[kBufferedBytes] = tail;
    state[kMissingBytes] = tail === 0 ? 0 : leadingSequenceLength(bytes, complete) - tail;
    if (tail > 0) {
      bytes.copy(
        state,
        kIncompleteCharactersStart,
        complete,
        complete + tail,
      );
    }
    return decoded;
  };

  const decodeUtf16le = (state, buffer) => {
    const buffered = state[kBufferedBytes];
    const bytes =
      buffered === 0
        ? buffer
        : Buffer.concat([
            Buffer.from(state.subarray(kIncompleteCharactersStart, buffered)),
            buffer,
          ]);
    const tail = bytes.length & 1;
    const complete = bytes.length - tail;
    const decoded = bytes.toString("utf16le", 0, complete);
    state[kBufferedBytes] = tail;
    state[kMissingBytes] = tail;
    if (tail > 0) {
      bytes.copy(state, kIncompleteCharactersStart, complete);
    }
    return decoded;
  };

  const decodeBase64 = (state, buffer, encoding) => {
    let start = 0;
    let decoded = "";
    const buffered = state[kBufferedBytes];
    if (buffered !== 0) {
      const count = Math.min(3 - buffered, buffer.length);
      buffer.copy(state, buffered, 0, count);
      const available = buffered + count;
      if (available < 3) {
        state[kBufferedBytes] = available;
        state[kMissingBytes] = 3 - available;
        return "";
      }
      decoded = state.toString(encoding, kIncompleteCharactersStart, 3);
      start = count;
    }

    const tail = (buffer.length - start) % 3;
    const end = buffer.length - tail;
    if (tail !== 0) buffer.copy(state, kIncompleteCharactersStart, end);
    state[kBufferedBytes] = tail;
    state[kMissingBytes] = tail === 0 ? 0 : 3 - tail;
    return decoded + buffer.toString(encoding, start, end);
  };

  const decode = (state, buffer) => {
    const encoding = encodings[state[kEncodingField]];
    if (encoding === undefined) return "";
    if (encoding === "utf8") return decodeUtf8(state, buffer);
    if (encoding === "utf16le") return decodeUtf16le(state, buffer);
    if (encoding === "base64" || encoding === "base64url") {
      return decodeBase64(state, buffer, encoding);
    }
    return buffer.toString(encoding);
  };

  const flush = (state) => {
    const buffered = state[kBufferedBytes];
    if (buffered === 0) return "";
    const encoding = encodings[state[kEncodingField]];
    reset(state);
    return state.toString(encoding, kIncompleteCharactersStart, buffered);
  };

  module.exports = {
    kIncompleteCharactersStart,
    kIncompleteCharactersEnd,
    kMissingBytes,
    kBufferedBytes,
    kEncodingField,
    kSize,
    decode,
    flush,
  };
})();
