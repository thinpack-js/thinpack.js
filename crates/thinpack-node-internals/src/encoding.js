(() => {
  const {
    op_binding_utf8_encode,
    op_binding_utf8_write_into,
    op_legacy_decoder_close,
    op_legacy_decoder_decode,
    op_legacy_decoder_label,
    op_text_decoder_close,
    op_text_decoder_decode,
    op_text_decoder_label,
  } = globalThis.__thinpack.core.ops;

  const EMPTY_BYTES = new Uint8Array(0);

  const unsupported = (encoding, legacyMissing = false) => {
    const suffix = legacyMissing
      ? " Legacy encodings require the encoding capability; re-pack with --with encoding."
      : "";
    const error = new RangeError(
      "The encoding label provided ('" + encoding + "') is invalid." + suffix,
    );
    error.code = "ERR_ENCODING_NOT_SUPPORTED";
    return error;
  };

  const invalidEncoding = (encoding) => {
    const error = new TypeError(
      "The encoded data was not valid for encoding " + encoding,
    );
    error.code = "ERR_ENCODING_INVALID_ENCODED_DATA";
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

  class TextDecoder {
    #handle = null;
    #legacy = false;

    constructor(encoding = "utf-8", options) {
      const value = String(encoding);
      const canonical = op_text_decoder_label(value);
      if (canonical !== null) {
        this.#legacy = false;
        this.encoding = canonical;
      } else if (typeof op_legacy_decoder_label === "function") {
        const legacy = op_legacy_decoder_label(value);
        if (legacy === null) throw unsupported(value);
        this.#legacy = true;
        this.encoding = legacy;
      } else {
        throw unsupported(value, true);
      }

      this.fatal = Boolean(options?.fatal);
      this.ignoreBOM = Boolean(options?.ignoreBOM);
    }

    #reset() {
      if (this.#handle !== null) {
        const close = this.#legacy ? op_legacy_decoder_close : op_text_decoder_close;
        close(this.#handle);
        this.#handle = null;
      }
    }

    decode(input, options) {
      const stream = Boolean(options?.stream);
      let bytes;
      try {
        bytes = input === undefined ? EMPTY_BYTES : toBytes(input);
      } catch (error) {
        this.#reset();
        throw error;
      }
      if (this.#handle === null && !stream && bytes.length === 0) return "";
      const decodeOp = this.#legacy ? op_legacy_decoder_decode : op_text_decoder_decode;
      const result = decodeOp(
        this.encoding,
        this.#handle,
        bytes,
        this.fatal,
        this.ignoreBOM,
        stream,
      );
      if (result === null) {
        this.#handle = null;
        throw invalidEncoding(this.encoding);
      }
      const [nextHandle, out] = result;
      this.#handle = nextHandle;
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
