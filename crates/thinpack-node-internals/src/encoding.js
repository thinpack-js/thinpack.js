(() => {
  // Node delegates single-byte encodings to its own tables and the remaining
  // WHATWG encodings to ICU. The generated tables and decoders below mirror
  // Node's byte mapping and malformed-input recovery for those encodings.
  const {
    labels: LABELS,
    singleByte: SINGLE_BYTE,
    cjk: CJK,
  } = require("node:thinpack/internal/encoding_tables");

  const hasOwn = Object.prototype.hasOwnProperty;
  const own = (object, key) => (hasOwn.call(object, key) ? object[key] : undefined);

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

  const invalidEncoding = (encoding) => {
    const error = new TypeError(
      "The encoded data was not valid for encoding " + encoding,
    );
    error.code = "ERR_ENCODING_INVALID_ENCODED_DATA";
    return error;
  };

  const isAsciiWhitespace = (code) =>
    code === 0x09 ||
    code === 0x0a ||
    code === 0x0c ||
    code === 0x0d ||
    code === 0x20;

  const asciiLower = (value) => {
    let lower = "";
    for (let index = 0; index < value.length; index++) {
      const code = value.charCodeAt(index);
      lower += String.fromCharCode(
        code >= 0x41 && code <= 0x5a ? code + 0x20 : code,
      );
    }
    return lower;
  };

  const normalizeLabel = (label) => {
    const lower = asciiLower(label);
    let start = 0;
    let end = lower.length;
    while (start < end && isAsciiWhitespace(lower.charCodeAt(start))) start++;
    while (end > start && isAsciiWhitespace(lower.charCodeAt(end - 1))) end--;
    return start === 0 && end === lower.length ? lower : lower.slice(start, end);
  };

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

  const utf16Unit = (bytes, index, bigEndian) =>
    bigEndian
      ? (bytes[index] << 8) | bytes[index + 1]
      : bytes[index] | (bytes[index + 1] << 8);
  const isHighSurrogate = (unit) => unit >= 0xd800 && unit <= 0xdbff;
  const isLowSurrogate = (unit) => unit >= 0xdc00 && unit <= 0xdfff;

  const utf16TailLength = (bytes, bigEndian) => {
    const remainder = bytes.length % 2;
    const end = bytes.length - remainder;
    return end >= 2 && isHighSurrogate(utf16Unit(bytes, end - 2, bigEndian))
      ? remainder + 2
      : remainder;
  };

  const decodeUtf16 = (bytes, end, bigEndian, fatal, encoding) => {
    let out = "";
    let index = 0;
    while (index + 1 < end) {
      const unit = utf16Unit(bytes, index, bigEndian);
      index += 2;
      if (isHighSurrogate(unit) && index + 1 < end) {
        const next = utf16Unit(bytes, index, bigEndian);
        if (isLowSurrogate(next)) {
          out += String.fromCharCode(unit, next);
          index += 2;
          continue;
        }
      }
      if (isHighSurrogate(unit) || isLowSurrogate(unit)) {
        if (fatal) throw invalidEncoding(encoding);
        out += "\uFFFD";
        if (isHighSurrogate(unit) && index + 1 === end) index++;
      } else {
        out += String.fromCharCode(unit);
      }
    }
    if (index < end) {
      if (fatal) throw invalidEncoding(encoding);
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

  const errorCharacter = (fatal, encoding) => {
    if (fatal) throw invalidEncoding(encoding);
    return "\uFFFD";
  };

  const codePointToString = (codePoint) => {
    if (codePoint <= 0xffff) return String.fromCharCode(codePoint);
    const offset = codePoint - 0x10000;
    return String.fromCharCode(
      0xd800 + (offset >> 10),
      0xdc00 + (offset & 0x3ff),
    );
  };

  const decodeSingleByte = (bytes, table, fatal, encoding) => {
    let out = "";
    for (let index = 0; index < bytes.length; index++) {
      const byte = bytes[index];
      if (byte < 0x80) {
        out += String.fromCharCode(byte);
        continue;
      }
      const codePoint = table.charCodeAt(byte - 0x80);
      if (codePoint === 0xfffd) {
        if (fatal) throw invalidEncoding(encoding);
        out += "\uFFFD";
      } else {
        out += String.fromCharCode(codePoint);
      }
    }
    return out;
  };

  const decodeXUserDefined = (bytes) => {
    let out = "";
    for (let index = 0; index < bytes.length; index++) {
      const byte = bytes[index];
      out += String.fromCharCode(byte < 0x80 ? byte : 0xf700 + byte);
    }
    return out;
  };

  const mergePending = (state, bytes) => {
    if (state.pending.length === 0) return bytes;
    const input = new Uint8Array(state.pending.length + bytes.length);
    input.set(state.pending, 0);
    input.set(bytes, state.pending.length);
    state.pending = EMPTY_BYTES;
    return input;
  };

  const JIS0208_PAIRS =
    CJK["iso-2022-jp"] === undefined
      ? CJK["euc-jp"].pairs
      : CJK["iso-2022-jp"].pairs;

  const createDecoderState = (encoding) => {
    if (encoding === "iso-2022-jp") {
      return { mode: 0, lead: 0, outputFlag: false, pending: EMPTY_BYTES };
    }
    return { pending: EMPTY_BYTES };
  };

  const decodeShiftJis = (bytes, state, stream, fatal, encoding) => {
    const { single, pairs } = CJK.shift_jis;
    const input = mergePending(state, bytes);
    let out = "";
    let index = 0;
    while (index < input.length) {
      const byte = input[index];
      if ((byte >= 0x81 && byte <= 0x9f) || (byte >= 0xe0 && byte <= 0xfc)) {
        if (index + 1 >= input.length) {
          if (stream) {
            state.pending = input.slice(index);
            return out;
          }
          out += errorCharacter(fatal, encoding);
          return out;
        }
        const trail = input[index + 1];
        if (trail < 0x40 || trail > 0xfc || trail === 0x7f) {
          out += errorCharacter(fatal, encoding);
          index += 1;
          continue;
        }
        const leadIndex = byte < 0xa0 ? byte - 0x81 : byte - 0xc1;
        const trailIndex = trail < 0x7f ? trail - 0x40 : trail - 0x41;
        const codePoint = pairs.charCodeAt(leadIndex * 188 + trailIndex);
        if (codePoint === 0xfffd) {
          out += errorCharacter(fatal, encoding);
        } else {
          out += String.fromCharCode(codePoint);
        }
        index += 2;
        continue;
      }
      const codePoint = single.charCodeAt(byte);
      if (codePoint === 0xfffd) {
        out += errorCharacter(fatal, encoding);
      } else {
        out += String.fromCharCode(codePoint);
      }
      index += 1;
    }
    state.pending = EMPTY_BYTES;
    return out;
  };

  const decodeBig5 = (bytes, state, stream, fatal, encoding) => {
    const { single, pairs } = CJK.big5;
    const input = mergePending(state, bytes);
    let out = "";
    let index = 0;
    while (index < input.length) {
      const byte = input[index];
      if (byte >= 0x81 && byte <= 0xfe) {
        if (index + 1 >= input.length) {
          if (stream) {
            state.pending = input.slice(index);
            return out;
          }
          out += errorCharacter(fatal, encoding);
          return out;
        }
        const trail = input[index + 1];
        if (trail <= 0x3f || trail === 0x7f || trail === 0xff) {
          out += errorCharacter(fatal, encoding);
          index += 1;
          continue;
        }
        let trailIndex;
        if (trail >= 0x40 && trail <= 0x7e) {
          trailIndex = trail - 0x40;
        } else if (trail >= 0xa1 && trail <= 0xfe) {
          trailIndex = 63 + trail - 0xa1;
        } else {
          out += errorCharacter(fatal, encoding);
          index += 2;
          continue;
        }
        const codePoint = pairs.charCodeAt((byte - 0x81) * 157 + trailIndex);
        if (codePoint === 0xfffd) {
          out += errorCharacter(fatal, encoding);
        } else {
          out += String.fromCharCode(codePoint);
        }
        index += 2;
        continue;
      }
      const codePoint = single.charCodeAt(byte);
      if (codePoint === 0xfffd) {
        out += errorCharacter(fatal, encoding);
      } else {
        out += String.fromCharCode(codePoint);
      }
      index += 1;
    }
    state.pending = EMPTY_BYTES;
    return out;
  };

  const decodeEucKr = (bytes, state, stream, fatal, encoding) => {
    const { single, pairs } = CJK["euc-kr"];
    const input = mergePending(state, bytes);
    let out = "";
    let index = 0;
    while (index < input.length) {
      const byte = input[index];
      if (byte >= 0xa1 && byte <= 0xfe) {
        if (index + 1 >= input.length) {
          if (stream) {
            state.pending = input.slice(index);
            return out;
          }
          out += errorCharacter(fatal, encoding);
          return out;
        }
        const trail = input[index + 1];
        if (trail < 0xa0) {
          out += errorCharacter(fatal, encoding);
          index += 1;
          continue;
        }
        if (trail >= 0xa1 && trail <= 0xfe) {
          const codePoint = pairs.charCodeAt((byte - 0xa1) * 94 + trail - 0xa1);
          if (codePoint === 0xfffd) {
            out += errorCharacter(fatal, encoding);
          } else {
            out += String.fromCharCode(codePoint);
          }
        } else {
          out += errorCharacter(fatal, encoding);
        }
        index += 2;
        continue;
      }
      const codePoint = single.charCodeAt(byte);
      if (codePoint === 0xfffd) {
        out += errorCharacter(fatal, encoding);
      } else {
        out += String.fromCharCode(codePoint);
      }
      index += 1;
    }
    state.pending = EMPTY_BYTES;
    return out;
  };

  const decodeEucJp = (bytes, state, stream, fatal, encoding) => {
    const { single, pairs, eightE, jis0212 } = CJK["euc-jp"];
    const input = mergePending(state, bytes);
    let out = "";
    let index = 0;
    while (index < input.length) {
      const byte = input[index];
      if (byte === 0x8f) {
        if (index + 1 >= input.length) {
          if (stream) {
            state.pending = input.slice(index);
            return out;
          }
          out += errorCharacter(fatal, encoding);
          return out;
        }
        const second = input[index + 1];
        if (second < 0xa0) {
          out += errorCharacter(fatal, encoding);
          index += 1;
          continue;
        }
        if (second === 0xa0 || second === 0xff) {
          out += errorCharacter(fatal, encoding);
          index += 2;
          continue;
        }
        if (index + 2 >= input.length) {
          if (stream) {
            state.pending = input.slice(index);
            return out;
          }
          out += errorCharacter(fatal, encoding);
          return out;
        }
        const third = input[index + 2];
        if (third < 0xa1 || third > 0xfe) {
          out += errorCharacter(fatal, encoding);
          index += 1;
          continue;
        }
        const codePoint = jis0212.charCodeAt((second - 0xa1) * 94 + third - 0xa1);
        if (codePoint === 0xfffd) {
          out += errorCharacter(fatal, encoding);
        } else {
          out += String.fromCharCode(codePoint);
        }
        index += 3;
        continue;
      }
      if (byte === 0x8e) {
        if (index + 1 >= input.length) {
          if (stream) {
            state.pending = input.slice(index);
            return out;
          }
          out += errorCharacter(fatal, encoding);
          return out;
        }
        const trail = input[index + 1];
        const codePoint = eightE.charCodeAt(trail);
        if (codePoint !== 0xfffd) {
          out += String.fromCharCode(codePoint);
          index += 2;
        } else if (trail < 0xa0 || (trail >= 0xe5 && trail <= 0xfe)) {
          out += errorCharacter(fatal, encoding);
          index += 1;
        } else {
          out += errorCharacter(fatal, encoding);
          index += 2;
        }
        continue;
      }
      if (byte >= 0xa1 && byte <= 0xfe) {
        if (index + 1 >= input.length) {
          if (stream) {
            state.pending = input.slice(index);
            return out;
          }
          out += errorCharacter(fatal, encoding);
          return out;
        }
        const trail = input[index + 1];
        if (trail < 0xa0) {
          out += errorCharacter(fatal, encoding);
          index += 1;
          continue;
        }
        if (trail >= 0xa1 && trail <= 0xfe) {
          const codePoint = pairs.charCodeAt((byte - 0xa1) * 94 + trail - 0xa1);
          if (codePoint === 0xfffd) {
            out += errorCharacter(fatal, encoding);
          } else {
            out += String.fromCharCode(codePoint);
          }
        } else {
          out += errorCharacter(fatal, encoding);
        }
        index += 2;
        continue;
      }
      const codePoint = single.charCodeAt(byte);
      if (codePoint === 0xfffd) {
        out += errorCharacter(fatal, encoding);
      } else {
        out += String.fromCharCode(codePoint);
      }
      index += 1;
    }
    state.pending = EMPTY_BYTES;
    return out;
  };

  const gb18030Range = (pointer) => {
    if (pointer <= 39419) {
      const ranges = CJK.gb18030.ranges;
      let low = 0;
      let high = ranges.pointers.length - 1;
      while (low < high) {
        const middle = (low + high + 1) >> 1;
        if (ranges.pointers[middle] <= pointer) low = middle;
        else high = middle - 1;
      }
      return ranges.offsets[low] + pointer - ranges.pointers[low];
    }
    if (pointer >= 189000 && pointer <= 1237575) {
      return 0x10000 + pointer - 189000;
    }
    return -1;
  };

  const decodeGb = (bytes, state, stream, fatal, encoding, tables) => {
    const { single, pairs } = tables;
    const input = mergePending(state, bytes);
    let out = "";
    let index = 0;
    while (index < input.length) {
      const lead = input[index];
      if (lead < 0x81 || lead > 0xfe) {
        const codePoint = single.charCodeAt(lead);
        if (codePoint === 0xfffd) {
          out += errorCharacter(fatal, encoding);
        } else {
          out += String.fromCharCode(codePoint);
        }
        index += 1;
        continue;
      }
      if (index + 1 >= input.length) {
        if (stream) {
          state.pending = input.slice(index);
          return out;
        }
        out += errorCharacter(fatal, encoding);
        return out;
      }
      const second = input[index + 1];
      if (second >= 0x30 && second <= 0x39) {
        if (index + 2 >= input.length) {
          if (stream) {
            state.pending = input.slice(index);
            return out;
          }
          out += errorCharacter(fatal, encoding);
          return out;
        }
        const third = input[index + 2];
        if (third < 0x81 || third > 0xfe) {
          out += errorCharacter(fatal, encoding);
          index += 1;
          continue;
        }
        if (index + 3 >= input.length) {
          if (stream) {
            state.pending = input.slice(index);
            return out;
          }
          out += errorCharacter(fatal, encoding);
          return out;
        }
        const fourth = input[index + 3];
        if (fourth < 0x30 || fourth > 0x39) {
          out += errorCharacter(fatal, encoding);
          index += 1;
          continue;
        }
        const pointer =
          ((lead - 0x81) * 10 * 126 * 10) +
          ((second - 0x30) * 126 * 10) +
          ((third - 0x81) * 10) +
          (fourth - 0x30);
        const codePoint = gb18030Range(pointer);
        if (codePoint < 0) {
          out += errorCharacter(fatal, encoding);
        } else {
          out += codePointToString(codePoint);
        }
        index += 4;
        continue;
      }
      if (
        (second >= 0x40 && second <= 0x7e) ||
        (second >= 0x80 && second <= 0xfe)
      ) {
        const trailIndex =
          second < 0x7f ? second - 0x40 : second - 0x41;
        const codePoint = pairs.charCodeAt((lead - 0x81) * 190 + trailIndex);
        if (codePoint === 0xfffd) {
          out += errorCharacter(fatal, encoding);
        } else {
          out += String.fromCharCode(codePoint);
        }
        index += 2;
        continue;
      }
      if (second === 0xff) {
        out += errorCharacter(fatal, encoding);
        index += 2;
        continue;
      }
      out += errorCharacter(fatal, encoding);
      index += 1;
    }
    state.pending = EMPTY_BYTES;
    return out;
  };

  const ISO_PAREN_ERROR_FINALS = [0x40, 0x41, 0x43, 0x44, 0x45, 0x46, 0x47, 0x4b, 0x52];
  const ISO_DOLLAR_ERROR_FINALS = [0x29, 0x2a, 0x2b, 0x41];
  const ISO_DOLLAR_PAREN_ERROR_FINALS = [
    0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x47, 0x48, 0x49, 0x4a, 0x4b, 0x4c, 0x4d,
  ];

  const decodeIso2022Jp = (bytes, state, stream, fatal, encoding) => {
    const input = mergePending(state, bytes);
    let out = "";
    let index = 0;
    while (index < input.length) {
      const byte = input[index];
      if (state.mode === 3) {
        if (state.lead === 0) {
          if (byte !== 0x1b) {
            state.outputFlag = false;
            index += 1;
            if (byte >= 0x21 && byte <= 0x7e) {
              state.lead = byte;
            } else {
              out += errorCharacter(fatal, encoding);
            }
            continue;
          }
        } else {
          if (byte === 0x1b) {
            state.outputFlag = false;
            state.lead = 0;
            out += errorCharacter(fatal, encoding);
          } else {
            state.outputFlag = false;
            const lead = state.lead;
            state.lead = 0;
            index += 1;
            if (byte >= 0x21 && byte <= 0x7e) {
              const codePoint = JIS0208_PAIRS.charCodeAt(
                (lead - 0x21) * 94 + byte - 0x21,
              );
              if (codePoint === 0xfffd) {
                out += errorCharacter(fatal, encoding);
              } else {
                out += String.fromCharCode(codePoint);
              }
            } else {
              out += errorCharacter(fatal, encoding);
            }
            continue;
          }
        }
      } else if (byte !== 0x1b) {
        state.outputFlag = false;
        index += 1;
        if (state.mode === 0) {
          if (byte <= 0x7f && byte !== 0x0e && byte !== 0x0f) {
            out += String.fromCharCode(byte);
          } else {
            out += errorCharacter(fatal, encoding);
          }
        } else if (state.mode === 1) {
          if (byte <= 0x7f && byte !== 0x0e && byte !== 0x0f) {
            const codePoint =
              byte === 0x5c ? 0x00a5 : byte === 0x7e ? 0x203e : byte;
            out += String.fromCharCode(codePoint);
          } else {
            out += errorCharacter(fatal, encoding);
          }
        } else if (byte >= 0x21 && byte <= 0x5f) {
          out += String.fromCharCode(0xff61 + byte - 0x21);
        } else {
          out += errorCharacter(fatal, encoding);
        }
        continue;
      }

      if (index + 1 >= input.length) {
        if (stream) {
          state.pending = input.slice(index);
          return out;
        }
        out += errorCharacter(fatal, encoding);
        state.mode = 0;
        state.lead = 0;
        state.outputFlag = false;
        state.pending = EMPTY_BYTES;
        return out;
      }
      const second = input[index + 1];
      if (second !== 0x24 && second !== 0x28) {
        out += errorCharacter(fatal, encoding);
        state.outputFlag = false;
        index += 1;
        continue;
      }
      if (
        second === 0x24 &&
        index + 2 < input.length &&
        input[index + 2] === 0x28
      ) {
        if (index + 3 >= input.length) {
          if (stream) {
            state.pending = input.slice(index);
            return out;
          }
          out += errorCharacter(fatal, encoding);
          state.mode = 0;
          state.lead = 0;
          state.outputFlag = false;
          state.pending = EMPTY_BYTES;
          return out;
        }
        const fourth = input[index + 3];
        out += errorCharacter(fatal, encoding);
        state.outputFlag = false;
        index += ISO_DOLLAR_PAREN_ERROR_FINALS.includes(fourth) ? 4 : 1;
        continue;
      }
      if (index + 2 >= input.length) {
        if (stream) {
          state.pending = input.slice(index);
          return out;
        }
        out += errorCharacter(fatal, encoding);
        state.mode = 0;
        state.lead = 0;
        state.outputFlag = false;
        state.pending = EMPTY_BYTES;
        return out;
      }
      const third = input[index + 2];
      let nextMode = -1;
      if (second === 0x28) {
        if (third === 0x42) nextMode = 0;
        else if (third === 0x4a || third === 0x48) nextMode = 1;
        else if (third === 0x49) nextMode = 2;
      } else if (third === 0x40 || third === 0x42) {
        nextMode = 3;
      }
      if (nextMode < 0) {
        const consumeAll =
          (second === 0x28 && ISO_PAREN_ERROR_FINALS.includes(third)) ||
          (second === 0x24 && ISO_DOLLAR_ERROR_FINALS.includes(third));
        out += errorCharacter(fatal, encoding);
        state.outputFlag = false;
        index += consumeAll ? 3 : 1;
        continue;
      }
      if (state.outputFlag) out += errorCharacter(fatal, encoding);
      state.mode = nextMode;
      state.lead = 0;
      state.outputFlag = true;
      index += 3;
    }
    if (state.lead !== 0) {
      if (stream) return out;
      out += errorCharacter(fatal, encoding);
      state.lead = 0;
    }
    if (!stream) {
      state.mode = 0;
      state.lead = 0;
      state.outputFlag = false;
    }
    state.pending = EMPTY_BYTES;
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
    #label;
    #singleByte = null;
    #state = null;

    constructor(encoding = "utf-8", options) {
      const value = String(encoding);
      const label = normalizeLabel(value);
      const canonical = own(LABELS, label);
      if (canonical === undefined) throw unsupported(value);

      this.encoding = canonical;
      this.fatal = Boolean(options?.fatal);
      this.ignoreBOM = Boolean(options?.ignoreBOM);
      this.#label = canonical;

      if (
        canonical === "utf-8" ||
        canonical === "utf-16le" ||
        canonical === "utf-16be" ||
        canonical === "windows-1252" ||
        canonical === "x-user-defined"
      ) {
        return;
      }
      const singleByte = own(SINGLE_BYTE, canonical);
      if (singleByte !== undefined) {
        this.#singleByte = singleByte;
        return;
      }
      this.#state = createDecoderState(canonical);
    }

    #reset() {
      this.#tail = EMPTY_BYTES;
      this.#bomSeen = false;
      if (this.#state !== null) {
        this.#state = createDecoderState(this.#label);
      }
    }

    #decodeLegacy(bytes, stream) {
      const encoding = this.#label;
      const fatal = this.fatal;
      if (encoding === "windows-1252") return decodeLatin1(bytes);
      if (encoding === "x-user-defined") return decodeXUserDefined(bytes);
      if (this.#singleByte !== null) {
        return decodeSingleByte(bytes, this.#singleByte, fatal, encoding);
      }
      const state = this.#state;
      if (encoding === "shift_jis") {
        return decodeShiftJis(bytes, state, stream, fatal, encoding);
      }
      if (encoding === "big5") {
        return decodeBig5(bytes, state, stream, fatal, encoding);
      }
      if (encoding === "euc-kr") {
        return decodeEucKr(bytes, state, stream, fatal, encoding);
      }
      if (encoding === "euc-jp") {
        return decodeEucJp(bytes, state, stream, fatal, encoding);
      }
      if (encoding === "gbk") {
        return decodeGb(bytes, state, stream, fatal, encoding, CJK.gbk);
      }
      if (encoding === "gb18030") {
        return decodeGb(bytes, state, stream, fatal, encoding, CJK.gb18030);
      }
      return decodeIso2022Jp(bytes, state, stream, fatal, encoding);
    }

    decode(input, options) {
      const stream = Boolean(options?.stream);
      const encoding = this.#label;
      let out;
      try {
        if (encoding === "utf-8") {
          const bytes = concatBytes(this.#tail, input);
          const tail = stream ? utf8TailLength(bytes) : 0;
          const end = bytes.length - tail;
          if (end === 0) {
            out = "";
          } else {
            const slice = end === bytes.length ? bytes : bytes.subarray(0, end);
            out = op_binding_utf8_decode(slice, this.fatal);
            if (out === null) throw invalidEncoding(encoding);
          }
          this.#tail = tail === 0 ? EMPTY_BYTES : bytes.slice(bytes.length - tail);
        } else if (encoding === "utf-16le" || encoding === "utf-16be") {
          const bytes = concatBytes(this.#tail, input);
          const bigEndian = encoding === "utf-16be";
          const tail = stream ? utf16TailLength(bytes, bigEndian) : 0;
          out = decodeUtf16(
            bytes,
            bytes.length - tail,
            bigEndian,
            this.fatal,
            encoding,
          );
          this.#tail = tail === 0 ? EMPTY_BYTES : bytes.slice(bytes.length - tail);
        } else {
          const bytes = input === undefined ? EMPTY_BYTES : toBytes(input);
          out = this.#decodeLegacy(bytes, stream);
        }
      } catch (error) {
        this.#reset();
        throw error;
      }

      const unicode = encoding === "utf-8" ||
        encoding === "utf-16le" ||
        encoding === "utf-16be";
      if (unicode && !this.#bomSeen && out.length !== 0) {
        this.#bomSeen = true;
        if (!this.ignoreBOM && out.charCodeAt(0) === 0xfeff) out = out.slice(1);
      }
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
