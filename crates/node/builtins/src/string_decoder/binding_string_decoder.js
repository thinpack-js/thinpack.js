(() => {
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

  // Matches Node's `StringDecoder::DecodeUTF8` byte-class check (`src/string_decoder.cc`):
  // 0xc0..=0xdf -> 2, 0xe0..=0xef -> 3, 0xf0..=0xf7 -> 4; bytes >= 0xf8 are never
  // buffered as multi-byte leaders.
  const leadingSequenceLength = (byte) => {
    if ((byte & 0xe0) === 0xc0) return 2;
    if ((byte & 0xf0) === 0xe0) return 3;
    if ((byte & 0xf8) === 0xf0) return 4;
    return 0;
  };

  const incompleteUtf8Tail = (bytes, start, end) => {
    const length = end - start;
    for (let back = 1; back <= 3 && back <= length; back += 1) {
      const byte = bytes[end - back];
      if ((byte & 0xc0) === 0x80) continue;
      const expected = leadingSequenceLength(byte);
      return back < expected ? back : 0;
    }
    return 0;
  };

  // `kMissingBytes` is how many bytes the next chunk must still supply to
  // complete the buffered character: the full length of the leading sequence
  // minus what is already buffered.
  const decodeUtf8 = (state, buffer) => {
    const length = buffer.length;
    if (length === 0) return "";

    let start = 0;
    let prefix = "";
    const buffered = state[kBufferedBytes];
    if (buffered !== 0) {
      const expected = leadingSequenceLength(state[kIncompleteCharactersStart]);
      const missing = expected - buffered;
      let take = 0;
      while (take < missing && take < length && (buffer[take] & 0xc0) === 0x80) {
        take += 1;
      }
      if (take > 0) {
        buffer.copy(state, kIncompleteCharactersStart + buffered, 0, take);
      }
      const available = buffered + take;
      if (take === length && available < expected) {
        state[kBufferedBytes] = available;
        state[kMissingBytes] = expected - available;
        return "";
      }
      prefix = state.toString(
        "utf8",
        kIncompleteCharactersStart,
        kIncompleteCharactersStart + available,
      );
      start = take;
    }

    const tail = incompleteUtf8Tail(buffer, start, length);
    const complete = length - tail;
    state[kBufferedBytes] = tail;
    state[kMissingBytes] = tail === 0 ? 0 : leadingSequenceLength(buffer[complete]) - tail;
    if (tail > 0) {
      buffer.copy(state, kIncompleteCharactersStart, complete, length);
    }
    if (complete === start) return prefix;
    const rest = buffer.toString("utf8", start, complete);
    return prefix === "" ? rest : prefix + rest;
  };

  const decodeUtf16le = (state, buffer) => {
    const length = buffer.length;
    if (length === 0) return "";

    let start = 0;
    let prefix = "";
    if (state[kBufferedBytes] !== 0) {
      prefix = String.fromCharCode(state[kIncompleteCharactersStart] | (buffer[0] << 8));
      start = 1;
    }

    const tail = (length - start) & 1;
    const complete = length - tail;
    state[kBufferedBytes] = tail;
    state[kMissingBytes] = tail;
    if (tail !== 0) {
      state[kIncompleteCharactersStart] = buffer[complete];
    }
    if (complete === start) return prefix;
    const rest = buffer.toString("utf16le", start, complete);
    return prefix === "" ? rest : prefix + rest;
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
