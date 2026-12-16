(() => {
  const unsupported = (encoding) => {
    const error = new RangeError(
      "The encoding label provided ('" + encoding + "') is invalid.",
    );
    error.code = "ERR_ENCODING_NOT_SUPPORTED";
    return error;
  };

  const toBytes = (input) => {
    if (input instanceof Uint8Array) return input;
    if (input instanceof ArrayBuffer) return new Uint8Array(input);
    if (ArrayBuffer.isView(input)) {
      return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
    }
    throw new TypeError(
      "The input argument must be an instance of ArrayBuffer or ArrayBufferView",
    );
  };

  const {
    op_binding_latin1_slice,
    op_binding_utf8_decode,
    op_binding_utf8_encode,
    op_binding_utf8_write_into,
  } = globalThis.__thinpack.core.ops;

  const EMPTY_BYTES = new Uint8Array(0);

  const invalidEncoding = (encoding) =>
    new TypeError("The encoded data was not valid for encoding " + encoding);

  const utf8TailLength = (bytes) => {
    const end = bytes.length;
    for (let start = end - 1; start >= Math.max(0, end - 3); start--) {
      const lead = bytes[start];
      if ((lead & 0xc0) === 0x80) continue;
      if (lead < 0xc2 || lead > 0xf4) return 0;
      const expected = lead < 0xe0 ? 2 : lead < 0xf0 ? 3 : 4;
      if (end - start >= expected) return 0;
      if (start + 1 < end) {
        const next = bytes[start + 1];
        if (
          (lead === 0xe0 && next < 0xa0) ||
          (lead === 0xed && next > 0x9f) ||
          (lead === 0xf0 && next < 0x90) ||
          (lead === 0xf4 && next > 0x8f)
        ) return 0;
      }
      return end - start;
    }
    return 0;
  };

  const utf16Unit = (bytes, index) => bytes[index] | (bytes[index + 1] << 8);
  const isHighSurrogate = (unit) => unit >= 0xd800 && unit <= 0xdbff;
  const isLowSurrogate = (unit) => unit >= 0xdc00 && unit <= 0xdfff;

  const utf16TailLength = (bytes) => {
    const remainder = bytes.length % 2;
    const end = bytes.length - remainder;
    return end >= 2 && isHighSurrogate(utf16Unit(bytes, end - 2))
      ? remainder + 2
      : remainder;
  };

  const decodeUtf16le = (bytes, end, fatal) => {
    let out = "";
    let index = 0;
    while (index + 1 < end) {
      const unit = utf16Unit(bytes, index);
      index += 2;
      if (isHighSurrogate(unit) && index + 1 < end) {
        const next = utf16Unit(bytes, index);
        if (isLowSurrogate(next)) {
          out += String.fromCharCode(unit, next);
          index += 2;
          continue;
        }
      }
      if (isHighSurrogate(unit) || isLowSurrogate(unit)) {
        if (fatal) throw invalidEncoding("utf-16le");
        out += "\uFFFD";
        if (isHighSurrogate(unit) && index + 1 === end) index++;
      } else {
        out += String.fromCharCode(unit);
      }
    }
    if (index < end) {
      if (fatal) throw invalidEncoding("utf-16le");
      out += "\uFFFD";
    }
    return out;
  };

  const WINDOWS_1252_C1 = [
    "\u20AC", "\u0081", "\u201A", "\u0192", "\u201E", "\u2026", "\u2020", "\u2021",
    "\u02C6", "\u2030", "\u0160", "\u2039", "\u0152", "\u008D", "\u017D", "\u008F",
    "\u0090", "\u2018", "\u2019", "\u201C", "\u201D", "\u2022", "\u2013", "\u2014",
    "\u02DC", "\u2122", "\u0161", "\u203A", "\u0153", "\u009D", "\u017E", "\u0178",
  ];

  const decodeLatin1 = (bytes) => {
    const length = bytes.length;
    if (length === 0) return "";
    let out = "";
    let start = 0;
    for (let i = 0; i < length; i++) {
      const byte = bytes[i];
      if (byte >= 0x80 && byte <= 0x9f) {
        if (i > start) out += op_binding_latin1_slice(bytes.subarray(start, i));
        out += WINDOWS_1252_C1[byte - 0x80];
        start = i + 1;
      }
    }
    if (start === 0) return op_binding_latin1_slice(bytes);
    if (start < length) out += op_binding_latin1_slice(bytes.subarray(start, length));
    return out;
  };

  const concatBytes = (left, input) => {
    if (input === undefined) return left;
    const right = toBytes(input);
    if (left.length === 0) return right;
    const bytes = new Uint8Array(left.length + right.length);
    bytes.set(left, 0);
    bytes.set(right, left.length);
    return bytes;
  };

  class TextDecoder {
    #tail = EMPTY_BYTES;
    #bomSeen = false;

    constructor(encoding = "utf-8", options) {
      const label = String(encoding).trim().toLowerCase();
      if (label === "utf-8" || label === "utf8") {
        this.encoding = "utf-8";
      } else if (label === "utf-16le" || label === "utf16le" || label === "utf-16") {
        this.encoding = "utf-16le";
      } else if (
        label === "latin1" ||
        label === "ascii" ||
        label === "windows-1252" ||
        label === "iso-8859-1" ||
        label === "cp1252"
      ) {
        this.encoding = "windows-1252";
      } else {
        throw unsupported(encoding);
      }
      this.fatal = Boolean(options?.fatal);
      this.ignoreBOM = Boolean(options?.ignoreBOM);
    }

    decode(input, options) {
      const stream = Boolean(options?.stream);
      const bytes = concatBytes(this.#tail, input);
      let tail = 0;
      let out;
      try {
        if (this.encoding === "utf-8") {
          tail = stream ? utf8TailLength(bytes) : 0;
          const end = bytes.length - tail;
          if (end === 0) {
            out = "";
          } else {
            const slice = end === bytes.length ? bytes : bytes.subarray(0, end);
            out = op_binding_utf8_decode(slice, this.fatal);
            if (out === null) throw invalidEncoding(this.encoding);
          }
        } else if (this.encoding === "utf-16le") {
          tail = stream ? utf16TailLength(bytes) : 0;
          out = decodeUtf16le(bytes, bytes.length - tail, this.fatal);
        } else {
          out = decodeLatin1(bytes);
        }
      } catch (error) {
        this.#tail = EMPTY_BYTES;
        this.#bomSeen = false;
        throw error;
      }
      if (!this.#bomSeen && out.length !== 0) {
        this.#bomSeen = true;
        if (!this.ignoreBOM && out.charCodeAt(0) === 0xfeff) out = out.slice(1);
      }
      this.#tail = tail === 0 ? EMPTY_BYTES : bytes.slice(bytes.length - tail);
      if (!stream) this.#bomSeen = false;
      return out;
    }
  }

  class TextEncoder {
    constructor() {
      this.encoding = "utf-8";
    }

    encode(input = "") {
      const text = String(input);
      return text.length === 0 ? new Uint8Array(0) : op_binding_utf8_encode(text);
    }

    encodeInto(source, destination) {
      const text = String(source);
      if (destination instanceof Uint8Array) {
        const maxBytes = Math.min(destination.byteLength, text.length * 3);
        if (maxBytes === 0) return { read: 0, written: 0 };
        const view = maxBytes === destination.byteLength
          ? destination
          : destination.subarray(0, maxBytes);
        const [read, written] = op_binding_utf8_write_into(view, text);
        return { read, written };
      }
      const [read, written] = op_binding_utf8_write_into(destination, text);
      return { read, written };
    }
  }

  const getUtf8Decoder = () => new TextDecoder("utf-8");

  module.exports = { TextDecoder, TextEncoder, getUtf8Decoder };
})();
