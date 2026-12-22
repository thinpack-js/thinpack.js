(() => {
  const { normalizeEncoding } = require("node:thinpack/internal/util");
  const kMaxLength = 9007199254740991;
  const kStringMaxLength = 536870888;

  const ASCII = 0;
  const UTF8 = 1;
  const UCS2 = 3;
  const LATIN1 = 4;

  const LITTLE_ENDIAN = new Uint8Array(new Uint16Array([1]).buffer)[0] === 1;
  const UCS2_CHUNK = 4096;
  const EMPTY_BYTES = new Uint8Array(0);

  // Every op below reads bytes: a `Uint32Array` view of the same memory has to be
  // reduced to its byte representation first, the way Node's binding does.
  const toBytes = (input) => {
    if (input instanceof ArrayBuffer) return new Uint8Array(input);
    if (input instanceof Uint8Array) return input;
    return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
  };

  // Slice to the active byte window before crossing the op boundary so only the
  // active region is copied instead of the entire backing buffer.
  const sliceView = (bytes, start, end) => {
    const length = bytes.length;
    const from = start > 0 ? Math.min(start, length) : 0;
    const to = end === undefined || end >= length ? length : Math.max(from, end);
    if (from >= to) return EMPTY_BYTES;
    return from === 0 && to === length ? bytes : bytes.subarray(from, to);
  };

  const {
    op_binding_ascii_slice,
    op_binding_base64_decode,
    op_binding_base64_slice,
    op_binding_base64_write,
    op_binding_compare,
    op_binding_hex_decode,
    op_binding_hex_slice,
    op_binding_hex_write,
    op_binding_index_of,
    op_binding_index_of_byte,
    op_binding_is_ascii,
    op_binding_is_latin1,
    op_binding_is_utf8,
    op_binding_latin1_slice,
    op_binding_latin1_write,
    op_binding_string_length_utf8,
    op_binding_swap,
    op_binding_utf8_decode,
    op_binding_utf8_encode,
    op_binding_utf8_length,
    op_binding_utf8_write,
  } = globalThis.__thinpack.core.ops;

  const utf8Length = (string) => op_binding_utf8_length(string);

  const utf8WriteInto = (target, offset, maxBytes, string) => {
    const bytes = toBytes(target);
    const start = offset > 0 ? Math.min(offset, bytes.length) : 0;
    const room = maxBytes > 0 ? Math.min(maxBytes, bytes.length - start) : 0;
    const bound = Math.min(room, string.length * 3);
    if (bound === 0) return 0;
    const view = start === 0 && bound === bytes.length
      ? bytes
      : bytes.subarray(start, start + bound);
    return op_binding_utf8_write(view, string);
  };

  const utf8Encode = (string) =>
    string.length === 0 ? new Uint8Array(0) : op_binding_utf8_encode(string);

  const utf8Decode = (bytes, start, end) => {
    const view = sliceView(bytes, start, end);
    return view.length === 0 ? "" : op_binding_utf8_decode(view, false);
  };

  // `ucs2` writes stay here: they consume raw UTF-16 code units, and a JS string
  // may hold unpaired surrogates that the engine's Rust-facing conversions
  // replace with U+FFFD. The `latin1`/`ascii` write op truncates the units itself,
  // but on QuickJS it recovers them from the string's UTF-8 bytes, so only a
  // well-formed string, which round-trips exactly, may take it.
  const latin1WriteInto = (target, offset, maxBytes, string) => {
    const bytes = toBytes(target);
    const start = offset > 0 ? Math.min(offset, bytes.length) : 0;
    const room = maxBytes > 0 ? Math.min(maxBytes, bytes.length - start) : 0;
    const written = Math.min(room, string.length);
    if (written === 0) return 0;
    if (string.isWellFormed()) {
      const view = start === 0 && written === bytes.length
        ? bytes
        : bytes.subarray(start, start + written);
      return op_binding_latin1_write(view, string);
    }
    for (let index = 0; index < written; index += 1) {
      bytes[start + index] = string.charCodeAt(index) & 0xff;
    }
    return written;
  };

  const latin1Encode = (string) => {
    const bytes = new Uint8Array(string.length);
    latin1WriteInto(bytes, 0, bytes.length, string);
    return bytes;
  };

  const ucs2WriteInto = (target, offset, maxBytes, string) => {
    const characters = Math.min(maxBytes >>> 1, string.length);
    for (let index = 0; index < characters; index += 1) {
      const code = string.charCodeAt(index);
      target[offset + index * 2] = code & 0xff;
      target[offset + index * 2 + 1] = code >> 8;
    }
    return characters * 2;
  };

  const ucs2Encode = (string) => {
    const bytes = new Uint8Array(string.length * 2);
    ucs2WriteInto(bytes, 0, bytes.length, string);
    return bytes;
  };

  const hexDecode = (string, maxBytes) => {
    if (string.length < 2) return new Uint8Array(0);
    if (maxBytes !== undefined) {
      if (maxBytes <= 0) return new Uint8Array(0);
      if (string.length > maxBytes * 2) {
        string = string.slice(0, maxBytes * 2);
      }
    }
    return op_binding_hex_decode(string, maxBytes);
  };

  const hexSlice = (bytes, start, end) => {
    const view = sliceView(toBytes(bytes), start, end);
    return view.length === 0 ? "" : op_binding_hex_slice(view);
  };

  const base64Decode = (string, maxBytes) => {
    if (string.length === 0 || (maxBytes !== undefined && maxBytes <= 0)) {
      return new Uint8Array(0);
    }
    return op_binding_base64_decode(string, maxBytes);
  };

  const base64Encode = (bytes, start, end, url) => {
    const view = sliceView(toBytes(bytes), start, end);
    return view.length === 0 ? "" : op_binding_base64_slice(view, url);
  };

  const utf8Slice = (buffer, start, end) => utf8Decode(toBytes(buffer), start, end);

  const asciiSlice = (buffer, start, end) => {
    const view = sliceView(toBytes(buffer), start, end);
    return view.length === 0 ? "" : op_binding_ascii_slice(view);
  };

  const latin1Slice = (buffer, start, end) => {
    const view = sliceView(toBytes(buffer), start, end);
    return view.length === 0 ? "" : op_binding_latin1_slice(view);
  };

  const ucs2Slice = (buffer, start, end) => {
    const bytes = toBytes(buffer);
    // A `Uint16Array` view needs an even address, and units stay on the parity of
    // `start`, so an odd offset cannot be viewed at all.
    if (
      !LITTLE_ENDIAN ||
      start < 0 ||
      end > bytes.length ||
      end - start < 2 ||
      (bytes.byteOffset + start) % 2 !== 0
    ) {
      let result = "";
      for (let index = start; index + 1 < end; index += 2) {
        result += String.fromCharCode(bytes[index] | (bytes[index + 1] << 8));
      }
      return result;
    }
    const units = new Uint16Array(
      bytes.buffer,
      bytes.byteOffset + start,
      (end - start) >> 1,
    );
    const parts = [];
    for (let offset = 0; offset < units.length; offset += UCS2_CHUNK) {
      parts.push(
        String.fromCharCode.apply(null, units.subarray(offset, offset + UCS2_CHUNK)),
      );
    }
    return parts.length === 1 ? parts[0] : parts.join("");
  };

  const writeBase64 = (buffer, string, offset, length) => {
    const bytes = toBytes(buffer);
    const start = offset > 0 ? Math.min(offset, bytes.length) : 0;
    const room = length === undefined
      ? bytes.length - start
      : length > 0
        ? Math.min(length, bytes.length - start)
        : 0;
    if (room === 0 || string.length === 0) return 0;
    const view = start === 0 && room === bytes.length
      ? bytes
      : bytes.subarray(start, start + room);
    return op_binding_base64_write(view, string);
  };

  const hexWrite = (buffer, string, offset, length) => {
    const bytes = toBytes(buffer);
    const start = offset > 0 ? Math.min(offset, bytes.length) : 0;
    const room = length === undefined
      ? bytes.length - start
      : length > 0
        ? Math.min(length, bytes.length - start)
        : 0;
    if (room === 0 || string.length < 2) return 0;
    if (string.length > room * 2) {
      string = string.slice(0, room * 2);
    }
    const view = start === 0 && room === bytes.length
      ? bytes
      : bytes.subarray(start, start + room);
    return op_binding_hex_write(view, string);
  };

  const normalizeCompare = (value, leftLength, rightLength) => {
    if (value !== 0) return value > 0 ? 1 : -1;
    if (leftLength === rightLength) return 0;
    return leftLength > rightLength ? 1 : -1;
  };

  const compare = (left, right) => {
    const a = toBytes(left);
    const b = toBytes(right);
    if (!(a.buffer instanceof SharedArrayBuffer) && !(b.buffer instanceof SharedArrayBuffer)) {
      return op_binding_compare(a, b);
    }
    const len = Math.min(a.length, b.length);
    for (let i = 0; i < len; i += 1) {
      const x = a[i];
      const y = b[i];
      if (x !== y) return x < y ? -1 : 1;
    }
    return a.length === b.length ? 0 : a.length < b.length ? -1 : 1;
  };

  // The subarrays are views, so the scan itself is the native comparison.
  const compareOffset = (source, target, targetStart, sourceStart, targetEnd, sourceEnd) => {
    const length = Math.min(
      Math.min(sourceEnd - sourceStart, targetEnd - targetStart),
      source.length - sourceStart,
    );
    const value =
      length > 0
        ? compare(
            source.subarray(sourceStart, sourceStart + length),
            target.subarray(targetStart, targetStart + length),
          )
        : 0;
    return normalizeCompare(value, sourceEnd - sourceStart, targetEnd - targetStart);
  };

  const clampEnd = (end, length) => {
    if (end === undefined) return length;
    const numeric = Number(end);
    if (!Number.isFinite(numeric) || numeric <= 0) return 0;
    return Math.min(Math.trunc(numeric) || 0, length);
  };

  const truncateOffset = (offset, length, forward) => {
    const numeric = Number(offset);
    if (Number.isNaN(numeric)) return forward ? 0 : length;
    if (numeric === Infinity) return length;
    if (numeric === -Infinity) return -length - 1;
    return Math.trunc(numeric) || 0;
  };

  const indexOfOffset = (length, offset, needleLength, forward) => {
    if (offset < 0) {
      if (offset + length >= 0) return length + offset;
      return forward || needleLength === 0 ? 0 : -1;
    }
    if (offset + needleLength <= length) return offset;
    if (needleLength === 0) return length;
    return forward ? -1 : length - 1;
  };

  const indexOfUnits = (haystack, needle, offset, forward, end, unit) => {
    const haystackLength = unit === 2 ? haystack.length - (haystack.length % 2) : haystack.length;
    const needleLength = unit === 2 ? needle.length - (needle.length % 2) : needle.length;
    const rawEnd = clampEnd(end, haystackLength);
    const searchEnd = unit === 2 ? rawEnd - (rawEnd % 2) : rawEnd;
    const start = indexOfOffset(
      haystackLength,
      truncateOffset(offset, haystackLength, forward),
      needleLength,
      forward,
    );

    if (needleLength === 0) {
      return needle.length !== 0 ? -1 : Math.min(start, searchEnd);
    }
    if (haystackLength === 0 || start <= -1) return -1;
    if (unit === 2 && searchEnd < 2) return -1;

    let from = start;
    if (unit === 2) {
      from = forward ? from + (from % 2) : from - (from % 2);
    }
    if (from >= searchEnd) {
      if (forward || searchEnd === 0) return -1;
      from = searchEnd - unit;
    }
    if ((forward && needleLength + from > searchEnd) || needleLength > searchEnd) {
      return -1;
    }

    const last = searchEnd - needleLength;
    const needleSlice = needleLength === needle.length
      ? needle
      : needle.subarray(0, needleLength);
    if (forward) {
      const view = from === 0 && searchEnd === haystack.length
        ? haystack
        : haystack.subarray(from, searchEnd);
      const found = op_binding_index_of(view, needleSlice, 0, last - from, unit, true);
      return found === -1 ? -1 : from + found;
    }
    const searchFrom = Math.min(from, last);
    const viewEnd = searchFrom + needleLength;
    const view = viewEnd === haystack.length ? haystack : haystack.subarray(0, viewEnd);
    return op_binding_index_of(view, needleSlice, searchFrom, last, unit, false);
  };

  const indexOfBuffer = (haystack, needle, offset, encoding, forward, end) =>
    indexOfUnits(haystack, needle, offset, forward, end, encoding === UCS2 ? 2 : 1);

  const indexOfString = (haystack, string, offset, encoding, forward, end) => {
    const needle =
      encoding === ASCII || encoding === LATIN1
        ? latin1Encode(string)
        : encoding === UCS2
          ? ucs2Encode(string)
          : utf8Encode(string);
    return indexOfUnits(haystack, needle, offset, forward, end, encoding === UCS2 ? 2 : 1);
  };

  const indexOfNumber = (haystack, value, offset, forward, end) => {
    const start = indexOfOffset(
      haystack.length,
      truncateOffset(offset, haystack.length, forward),
      1,
      forward,
    );
    if (start <= -1 || haystack.length === 0) return -1;
    const searchEnd = clampEnd(end, haystack.length);
    const byte = value & 0xff;
    if (forward) {
      if (start >= searchEnd) return -1;
      const view = start === 0 && searchEnd === haystack.length
        ? haystack
        : haystack.subarray(start, searchEnd);
      const found = op_binding_index_of_byte(view, byte, 0, view.length, true);
      return found === -1 ? -1 : start + found;
    }
    const viewEnd = Math.min(start + 1, searchEnd);
    if (viewEnd === 0) return -1;
    const view = viewEnd === haystack.length ? haystack : haystack.subarray(0, viewEnd);
    return op_binding_index_of_byte(view, byte, viewEnd - 1, viewEnd, false);
  };

  const fill = (buffer, value, offset, end, encoding) => {
    const fillLength = end - offset;
    if (offset > end || fillLength + offset > buffer.byteLength) return -2;

    if (typeof value === "number") {
      buffer.fill(value & 0xff, offset, end);
      return undefined;
    }

    const pattern = ArrayBuffer.isView(value)
      ? new Uint8Array(value.buffer, value.byteOffset, value.byteLength)
      : fillPattern(String(value), encoding, fillLength);
    const written = Math.min(pattern.length, fillLength);
    if (written === 0) return -1;

    buffer.set(pattern.subarray(0, written), offset);
    let position = written;
    let span = written;
    while (position < fillLength) {
      const count = Math.min(span, fillLength - position);
      buffer.copyWithin(offset + position, offset, offset + count);
      position += count;
      span *= 2;
    }
    return undefined;
  };

  const copy = (source, target, targetStart, sourceStart, toCopy) => {
    const src = source instanceof Uint8Array ? source : toBytes(source);
    const dst = target instanceof Uint8Array ? target : toBytes(target);
    const length = Math.max(
      0,
      Math.min(toCopy, src.byteLength - sourceStart, dst.byteLength - targetStart),
    );
    dst.set(
      sourceStart === 0 && length === src.byteLength
        ? src
        : src.subarray(sourceStart, sourceStart + length),
      targetStart,
    );
    return length;
  };

  const fillPattern = (string, encoding, maxBytes) => {
    switch (normalizeEncoding(encoding)) {
      case "hex":
        return hexDecode(string, maxBytes);
      case "base64":
      case "base64url":
        return base64Decode(string, maxBytes);
      case "utf16le":
        return ucs2Encode(string);
      case "latin1":
      case "ascii":
        return latin1Encode(string);
      default:
        return utf8Encode(string);
    }
  };

  const isAscii = (input) => op_binding_is_ascii(toBytes(input));
  const isUtf8 = (input) => op_binding_is_utf8(toBytes(input));

  const swap = (bytes, size) => op_binding_swap(bytes, size);

  const atob = (string) => {
    const compact = string.replace(/[\t\n\f\r ]/g, "");
    const padding = compact.endsWith("==") ? 2 : compact.endsWith("=") ? 1 : 0;
    const payload = padding === 0 ? compact : compact.slice(0, -padding);
    if (/[^A-Za-z0-9+/]/.test(payload)) return -2;
    if (payload.length % 4 === 1) return -1;
    if (padding !== 0 && (payload.length === 0 || compact.length % 4 !== 0)) return -2;
    const decoded = base64Decode(payload);
    return latin1Slice(decoded, 0, decoded.length);
  };

  const btoa = (string) => {
    const bytes = new Uint8Array(string.length);
    for (let index = 0; index < string.length; index += 1) {
      const code = string.charCodeAt(index);
      if (code > 0xff) return -1;
      bytes[index] = code;
    }
    return base64Encode(bytes, 0, bytes.length, false);
  };

  module.exports = {
    arrayBufferAlignedOffset: () => 0,
    asciiSlice,
    // Node's ASCII write masks each code unit to its low 7 bits; it is not latin1.
    asciiWriteStatic: (buffer, string, offset, length) => {
      const written = Math.min(length, string.length);
      for (let index = 0; index < written; index += 1) {
        buffer[offset + index] = string.charCodeAt(index) & 0x7f;
      }
      return written;
    },
    atob,
    base64Slice: (buffer, start, end) =>
      base64Encode(toBytes(buffer), start, end, false),
    base64urlSlice: (buffer, start, end) =>
      base64Encode(toBytes(buffer), start, end, true),
    base64Write: writeBase64,
    base64urlWrite: writeBase64,
    btoa,
    byteLengthUtf8: (string) => utf8Length(string),
    compare,
    compareOffset,
    copy,
    copyArrayBuffer: (toBuffer, toIndex, fromBuffer, fromIndex, count) => {
      new Uint8Array(toBuffer, toIndex, count).set(
        new Uint8Array(fromBuffer, fromIndex, count),
      );
    },
    createUnsafeArrayBuffer: (size) => new ArrayBuffer(size),
    fill,
    hexSlice,
    hexWrite,
    indexOfBuffer,
    indexOfNumber,
    indexOfString,
    isAscii,
    isLatin1: (string) => op_binding_is_latin1(string),
    isUtf8,
    kMaxLength,
    kStringMaxLength,
    latin1Slice,
    latin1WriteStatic: (buffer, string, offset, length) =>
      latin1WriteInto(buffer, offset, length, string),
    setDetachKey: () => {},
    swap16: (buffer) => swap(buffer, 2),
    swap32: (buffer) => swap(buffer, 4),
    stringLengthUtf8: (buffer) => op_binding_string_length_utf8(toBytes(buffer)),
    swap64: (buffer) => swap(buffer, 8),
    ucs2Slice,
    ucs2Write: (buffer, string, offset, length) =>
      ucs2WriteInto(buffer, offset, length, string),
    utf8Encode,
    utf8Slice,
    utf8WriteStatic: (buffer, string, offset, length) =>
      utf8WriteInto(buffer, offset, length, string),
  };
})();
