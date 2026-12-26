(() => {
  const core = globalThis.__thinpack.core;
  const { ops } = core;
  const { Buffer } = require("node:buffer");
  const { Transform } = require("node:stream");
  const LazyTransform = require("node:thinpack/internal/streams/lazy_transform");
  const { codes, opError, opErrorParts } = require("node:thinpack/internal/errors");
  const {
    validateBoolean,
    validateInt32,
    validateObject,
    validateString,
    validateUint32,
  } = require("node:thinpack/internal/validators");

  const {
    KeyObject,
    createPrivateKey,
    createPublicKey,
    createSecretKey,
    diffieHellman,
    generateKeyPair,
    generateKeyPairSync,
    keyDer,
    prepareSecretKey,
  } = require("node:thinpack/internal/crypto/keypair");

  const notImplemented = (name) => new codes.ERR_NOT_IMPLEMENTED(`crypto.${name}`);

  const domException = (message, name) => {
    const Ctor = globalThis.__thinpack_dom_exception ?? globalThis.DOMException;
    if (typeof Ctor === "function") return new Ctor(message, name);
    const error = new Error(message);
    error.name = name;
    return error;
  };
  const subtleNotSupported = (message) => domException(message, "NotSupportedError");
  const subtleDataError = (message) => domException(message, "DataError");
  const subtleInvalidAccess = (message) => domException(message, "InvalidAccessError");
  const subtleSyntaxError = (message) => domException(message, "SyntaxError");
  const subtleOperationError = (message) => domException(message, "OperationError");

  const ED25519_SPKI_PREFIX = Uint8Array.from([
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
  ]);
  const X25519_SPKI_PREFIX = Uint8Array.from([
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x03, 0x21, 0x00,
  ]);

  const subtleOpError = (error, defaultDomName = "OperationError") => {
    const [code, detail] = opErrorParts(error);
    if (detail === undefined) return error;
    if (code === "ERR_CRYPTO_INVALID_DIGEST" || code === "ERR_CRYPTO_UNSUPPORTED_OPERATION") {
      return subtleNotSupported(detail);
    }
    if (
      code === "ERR_CRYPTO_INVALID_KEY" ||
      code === "ERR_CRYPTO_INVALID_JWK" ||
      code === "ERR_CRYPTO_JWK_UNSUPPORTED_CURVE"
    ) {
      return subtleDataError(detail);
    }
    return domException(detail, defaultDomName);
  };

  class CryptoKey {
    constructor(properties) {
      Object.assign(this, properties);
    }
  }

  const hashNameOf = (algorithm) => {
    if (typeof algorithm === "string") return algorithm;
    const hash = algorithm?.hash;
    return typeof hash === "string" ? hash : hash?.name ?? "SHA-256";
  };

  const hmacHash = (key, algorithm) => normalizeAlgorithm(
    key.algorithm.hash?.name ?? (typeof algorithm === "string" ? "SHA-256" : hashNameOf(algorithm)),
  );

  const derLength = (length) => {
    if (length < 0x80) return [length];
    const bytes = [];
    for (let remaining = length; remaining > 0; remaining >>= 8) {
      bytes.unshift(remaining & 0xff);
    }
    return [0x80 | bytes.length, ...bytes];
  };

  const derInteger = (bytes) => {
    let start = 0;
    while (start < bytes.length - 1 && bytes[start] === 0) start += 1;
    let value = Buffer.from(bytes.subarray(start));
    if (value[0] & 0x80) value = Buffer.concat([Buffer.from([0]), value]);
    return Buffer.concat([Buffer.from([0x02, ...derLength(value.length)]), value]);
  };
  const readDerElement = (der, offset) => {
    let length = der[offset + 1];
    let header = 2;
    if (length & 0x80) {
      const count = length & 0x7f;
      length = 0;
      for (let index = 0; index < count; index += 1) {
        length = (length << 8) | der[offset + 2 + index];
      }
      header += count;
    }
    return { tag: der[offset], start: offset + header, end: offset + header + length };
  };
  const spkiToRing = (der) => {
    const outer = readDerElement(der, 0);
    const algorithm = readDerElement(der, outer.start);
    const bits = readDerElement(der, algorithm.end);
    return der.subarray(bits.start + 1, bits.end);
  };

  const verifyAlgorithm = (algorithm, key) => {
    const name = typeof algorithm === "string" ? algorithm : algorithm?.name;
    const digest = normalizeAlgorithm(hashNameOf(algorithm));
    if (key._kind === "rsa" && name !== "ECDSA") {
      return `${name === "RSA-PSS" ? "rsa-pss" : "rsa"}-${digest}`;
    }
    if (key._kind === "ec") {
      return `ecdsa-p256-${digest}`;
    }
    if (key._kind === "ec384") {
      return `ecdsa-p384-${digest}`;
    }
    return undefined;
  };

  const isSharedBuffer = (buffer) =>
    typeof SharedArrayBuffer === "function" && buffer instanceof SharedArrayBuffer;

  const toNativeBytes = (view) => {
    if (view instanceof Uint8Array && !isSharedBuffer(view.buffer)) {
      return view;
    }
    const bytes = new Uint8Array(view.buffer, view.byteOffset, view.byteLength);
    return isSharedBuffer(bytes.buffer) ? bytes.slice() : bytes;
  };

  const toBytes = (data) => {
    if (ArrayBuffer.isView(data)) {
      return toNativeBytes(data);
    }
    const bytes = new Uint8Array(data);
    return isSharedBuffer(bytes.buffer) ? bytes.slice() : bytes;
  };

  const normalizeAlgorithm = (name) => {
    if (name === undefined) return undefined;
    return String(name).replace(/-/g, "").toLowerCase();
  };

  const decode = (data, inputEncoding) => {
    if (typeof data === "string") {
      return Buffer.from(data, inputEncoding || "utf8");
    }
    if (ArrayBuffer.isView(data)) {
      return toNativeBytes(data);
    }
    return isSharedBuffer(data) ? new Uint8Array(data).slice() : Buffer.from(data);
  };

  const wrapBytes = (bytes) => Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const asArrayBuffer = ({ buffer, byteOffset, byteLength }) =>
    byteOffset === 0 && byteLength === buffer.byteLength
      ? buffer
      : buffer.slice(byteOffset, byteOffset + byteLength);

  const output = (bytes, encoding) => {
    const buffer = Buffer.isBuffer(bytes) ? bytes : wrapBytes(bytes);
    return encoding === undefined || encoding === "buffer" ? buffer : buffer.toString(encoding);
  };

  const encodeDigest = (bytes, encoding) => {
    if (encoding === "hex") return bytes.byteLength === 0 ? "" : ops.op_binding_hex_slice(bytes);
    if (encoding === "base64") {
      return bytes.byteLength === 0 ? "" : ops.op_binding_base64_slice(bytes, false);
    }
    if (encoding === "base64url") {
      return bytes.byteLength === 0 ? "" : ops.op_binding_base64_slice(bytes, true);
    }
    if (encoding === "utf8" || encoding === "utf-8") {
      return bytes.byteLength === 0 ? "" : ops.op_binding_utf8_decode(bytes, false);
    }
    if (encoding === "ascii") return bytes.byteLength === 0 ? "" : ops.op_binding_ascii_slice(bytes);
    if (encoding === "latin1" || encoding === "binary") {
      return bytes.byteLength === 0 ? "" : ops.op_binding_latin1_slice(bytes);
    }
    return undefined;
  };

  // Node falls back to a Buffer for unrecognized digest encodings.
  const digestOutput = (bytes, encoding) => {
    if (!encoding) {
      return Buffer.isBuffer(bytes) ? bytes : wrapBytes(bytes);
    }
    const name = typeof encoding === "string" ? encoding : String(encoding);
    const fast = encodeDigest(bytes, name);
    if (fast !== undefined) return fast;
    const lower = name.toLowerCase();
    if (lower === "buffer") {
      return Buffer.isBuffer(bytes) ? bytes : wrapBytes(bytes);
    }
    const lowered = encodeDigest(bytes, lower);
    if (lowered !== undefined) return lowered;
    if (Buffer.isEncoding(lower)) {
      return Buffer.prototype.toString.call(bytes, lower);
    }
    return Buffer.isBuffer(bytes) ? bytes : wrapBytes(bytes);
  };

  const hashFailure = (code, message) => {
    const error = new Error(message);
    error.code = code;
    return error;
  };
  const hashFinalized = () => hashFailure("ERR_CRYPTO_HASH_FINALIZED", "Digest already called");
  const hashUpdateFailed = () => hashFailure("ERR_CRYPTO_HASH_UPDATE_FAILED", "Hash update failed");

  // An unknown input encoding decodes as UTF-8, and only array-buffer views
  // are accepted as bytes. Non-shared Uint8Arrays pass straight to the native
  // digest, which consumes them synchronously without retaining them.
  const hashInput = (data, inputEncoding) => {
    if (typeof data === "string") {
      const encoding = Buffer.isEncoding(inputEncoding) ? inputEncoding : "utf8";
      return Buffer.from(data, encoding);
    }
    if (ArrayBuffer.isView(data)) {
      return toNativeBytes(data);
    }
    throw new codes.ERR_INVALID_ARG_TYPE(
      "data",
      ["string", "Buffer", "TypedArray", "DataView"],
      data,
    );
  };

  const hashCopyState = Symbol();
  const hashFinalizer = new FinalizationRegistry((id) => {
    ops.op_crypto_hash_drop(id);
  });

  const callOp = (operation, ...args) => {
    try {
      return operation(...args);
    } catch (error) {
      throw opFailure(error);
    }
  };

  class Hash extends LazyTransform {
    #stateId = null;
    #digest = null;
    #digested = false;
    #consumed = false;
    #outputLength;
    #lengthError = null;

    constructor(algorithm, options, copySource, sourceState) {
      super(options);
      if (typeof algorithm !== "string") {
        throw new codes.ERR_INVALID_ARG_TYPE("algorithm", "string", algorithm);
      }
      if (options !== undefined && options !== null && typeof options === "object") {
        if (options.outputLength !== undefined) {
          validateUint32(options.outputLength, "options.outputLength");
          this.#outputLength = options.outputLength + 0;
        }
      }
      if (copySource === hashCopyState) {
        if (options?.outputLength === undefined) this.#outputLength = sourceState.#outputLength;
        if (sourceState.#stateId !== null) {
          this.#attachState(callOp(ops.op_crypto_hash_copy, sourceState.#stateId));
        } else {
          this.#lengthError = sourceState.#lengthError;
        }
      } else {
        this.#attachState(callOp(ops.op_crypto_hash_create, algorithm));
      }
    }

    update(data, inputEncoding) {
      if (this.#digested) throw hashFinalized();
      this.#update(hashInput(data, inputEncoding));
      return this;
    }

    digest(encoding) {
      if (this.#digested) throw hashFinalized();
      const digest = this.#computeDigest();
      this.#digested = true;
      return digestOutput(digest, encoding);
    }

    copy(options) {
      if (this.#digested || this.#consumed || this.#digest !== null) throw hashFinalized();
      return new Hash("", options, hashCopyState, this);
    }

    _transform(chunk, encoding, callback) {
      try {
        this.#update(hashInput(chunk, encoding));
        callback();
      } catch (error) {
        callback(error);
      }
    }

    _flush(callback) {
      try {
        this.push(this.#computeDigest());
        callback();
      } catch (error) {
        callback(error);
      }
    }

    #attachState(id) {
      this.#stateId = id;
      hashFinalizer.register(this, id, this);
    }

    #takeState() {
      const id = this.#stateId;
      this.#stateId = null;
      hashFinalizer.unregister(this);
      return id;
    }

    #update(bytes) {
      if (this.#consumed || this.#digest !== null) throw hashUpdateFailed();
      if (this.#stateId !== null) {
        callOp(ops.op_crypto_hash_update, this.#stateId, bytes);
      }
    }

    #computeDigest() {
      if (this.#digest === null) {
        if (this.#lengthError !== null) throw this.#lengthError;
        this.#consumed = true;
        const bytes = callOp(ops.op_crypto_hash_digest, this.#takeState());
        if (this.#outputLength !== undefined && this.#outputLength !== bytes.byteLength) {
          const error = hashFailure(
            "ERR_OSSL_EVP_NOT_XOF_OR_INVALID_LENGTH",
            "error:030000B2:digital envelope routines::not XOF or invalid length",
          );
          this.#lengthError = error;
          throw error;
        }
        this.#digest = wrapBytes(bytes);
      }
      return this.#digest;
    }
  }

  class Hmac extends LazyTransform {
    #stateId = null;
    #finalized = false;

    constructor(algorithm, key, options) {
      super(options);
      if (typeof algorithm !== "string") {
        throw new codes.ERR_INVALID_ARG_TYPE("hmac", "string", algorithm);
      }
      const encoding = options?.encoding;
      if (encoding !== undefined && encoding !== null && typeof encoding !== "string") {
        throw new codes.ERR_INVALID_ARG_TYPE("options.encoding", "string", encoding);
      }
      const keyBytes = prepareSecretKey(key, encoding ?? undefined, false, false);
      this.#attachState(callOp(ops.op_crypto_hmac_create, algorithm, keyBytes));
    }

    update(data, inputEncoding) {
      if (this.#finalized) throw hashFinalized();
      this.#update(hashInput(data, inputEncoding));
      return this;
    }

    digest(encoding) {
      // A finalized HMAC yields an empty result and never throws, unlike Hash.
      if (this.#finalized) {
        return encoding && encoding !== "buffer" ? "" : Buffer.alloc(0);
      }
      const digest = this.#computeDigest();
      this.#finalized = true;
      return digestOutput(digest, encoding);
    }

    _transform(chunk, encoding, callback) {
      try {
        this.#update(hashInput(chunk, encoding));
        callback();
      } catch (error) {
        callback(error);
      }
    }

    _flush(callback) {
      if (this.#finalized) {
        this.push(Buffer.alloc(0));
        callback();
        return;
      }
      try {
        this.push(this.#computeDigest());
        this.#finalized = true;
        callback();
      } catch (error) {
        callback(error);
      }
    }

    #attachState(id) {
      this.#stateId = id;
      hashFinalizer.register(this, id, this);
    }

    #takeState() {
      const id = this.#stateId;
      this.#stateId = null;
      hashFinalizer.unregister(this);
      return id;
    }

    #update(bytes) {
      if (this.#finalized) throw hashUpdateFailed();
      if (this.#stateId !== null) {
        callOp(ops.op_crypto_hash_update, this.#stateId, bytes);
      }
    }

    #computeDigest() {
      const bytes = callOp(ops.op_crypto_hash_digest, this.#takeState());
      return wrapBytes(bytes);
    }
  }

  const createHash = (algorithm, options) => new Hash(algorithm, options);

  // Node's one-shot hash. undici's WebSocket authenticates the handshake with it.
  const hash = (algorithm, data, options) => {
    if (typeof algorithm !== "string") {
      throw new codes.ERR_INVALID_ARG_TYPE("algorithm", "string", algorithm);
    }
    const input = hashInput(data);
    let outputEncoding = "hex";
    let outputLength;
    if (options !== undefined && typeof options !== "string") {
      validateObject(options, "options");
      if (options.outputLength !== undefined) {
        validateUint32(options.outputLength, "options.outputLength");
        outputLength = options.outputLength + 0;
      }
      if (options.outputEncoding !== undefined) {
        if (typeof options.outputEncoding !== "string") {
          throw new codes.ERR_INVALID_ARG_TYPE(
            "options.outputEncoding",
            "string",
            options.outputEncoding,
          );
        }
        outputEncoding = options.outputEncoding;
      }
    } else if (options !== undefined) {
      outputEncoding = options;
    }
    const bytes = callOp(ops.op_crypto_hash, algorithm, input);
    if (outputLength !== undefined && outputLength !== bytes.byteLength) {
      throw hashFailure(
        "ERR_OSSL_EVP_NOT_XOF_OR_INVALID_LENGTH",
        "error:030000B2:digital envelope routines::not XOF or invalid length",
      );
    }
    return digestOutput(bytes, outputEncoding);
  };
  const createHmac = (algorithm, key, options) => new Hmac(algorithm, key, options);
  const getHashes = () => [
    "RSA-SHA224",
    "blake2b-512",
    "blake2b512",
    "blake2s-256",
    "blake2s256",
    "md5",
    "sha1",
    "sha224",
    "sha256",
    "sha384",
    "sha512",
  ];

  const randomBytes = (size, callback) => {
    if (typeof callback === "function") {
      ops.op_crypto_random_async(size).then(
        (bytes) => callback(null, wrapBytes(bytes)),
        (error) => callback(opFailure(error)),
      );
      return undefined;
    }
    return wrapBytes(callOp(ops.op_crypto_random, size));
  };

  const randomTarget = (buffer, offset = 0, size) => {
    // Preserve live aliasing so randomFill/randomFillSync never mutate a copy.
    const view = buffer instanceof Uint8Array
      ? buffer
      : ArrayBuffer.isView(buffer)
        ? new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength)
        : new Uint8Array(buffer);
    const stride = buffer.BYTES_PER_ELEMENT ?? 1;
    const start = offset * stride;
    const length = size === undefined ? view.byteLength - start : size * stride;
    if (!(start >= 0 && length >= 0 && start + length <= view.byteLength)) {
      throw new RangeError("Random fill exceeds the buffer bounds");
    }
    return view.subarray(start, start + length);
  };

  const randomFillSync = (buffer, offset, size) => {
    const target = randomTarget(buffer, offset, size);
    if (isSharedBuffer(target.buffer)) {
      const scratch = new Uint8Array(target.byteLength);
      callOp(ops.op_crypto_random_fill, scratch);
      target.set(scratch);
    } else {
      callOp(ops.op_crypto_random_fill, target);
    }
    return buffer;
  };

  const EMPTY_BYTES = new Uint8Array(0);
  const randomUUID = () => callOp(ops.op_crypto_random_uuid);

  const timingSafeEqual = (left, right) => {
    if (left.byteLength !== right.byteLength) {
      throw new codes.ERR_CRYPTO_TIMING_SAFE_EQUAL_LENGTH();
    }
    return ops.op_crypto_timing_safe_equal(left, right);
  };

  const cipherSpec = (algorithm) => {
    const match = /^aes-(128|192|256)-(gcm|cbc|ctr)$/.exec(String(algorithm).toLowerCase());
    if (match === null) {
      const error = new Error(`Unknown cipher: ${algorithm}`);
      error.code = "ERR_CRYPTO_UNKNOWN_CIPHER";
      throw error;
    }
    return { bits: Number(match[1]), mode: match[2] };
  };

  const cipherFailure = (code, message) => {
    const error = new Error(message);
    error.code = code;
    return error;
  };

  const checkCipherParams = (spec, key, iv) => {
    if (key.length !== spec.bits / 8) {
      throw cipherFailure("ERR_CRYPTO_INVALID_KEYLEN",
        `Invalid key length. Received ${key.length}, expected ${spec.bits / 8}`);
    }
    const expectedIv = spec.mode === "gcm" ? 12 : 16;
    if (iv.length !== expectedIv) {
      throw cipherFailure("ERR_CRYPTO_INVALID_IVLEN",
        `Invalid initialization vector length. Received ${iv.length}, expected ${expectedIv}`);
    }
  };

  const CIPHERS = [];
  for (const bits of [128, 192, 256]) {
    for (const mode of ["gcm", "cbc", "ctr"]) CIPHERS.push(`aes-${bits}-${mode}`);
  }

  const invalidCipherState = (operation) => cipherFailure(
    "ERR_CRYPTO_INVALID_STATE",
    operation === undefined ? "Invalid state" : `Invalid state for operation ${operation}`,
  );

  const cipherFinalizer = new FinalizationRegistry((id) => {
    ops.op_crypto_cipher_destroy(id);
  });

  // Mirrors Node.js lib/internal/crypto/cipher.js `CipherBase` update/final/setAAD/
  // setAutoPadding semantics over a shared native streaming state machine.
  class CipherBase extends Transform {
    #spec;
    #stateId;
    #finalized = false;
    #autoPadding = true;

    constructor(algorithm, key, iv, options, isEncrypt) {
      super();
      this.#spec = cipherSpec(algorithm);
      const keyBytes = prepareSecretKey(key);
      const ivBytes = decode(iv);
      checkCipherParams(this.#spec, keyBytes, ivBytes);
      if (options?.authTagLength !== undefined && options.authTagLength !== 16) {
        const api = isEncrypt ? "createCipheriv" : "createDecipheriv";
        throw notImplemented(`${api} with authTagLength != 16`);
      }
      try {
        this.#stateId = ops.op_crypto_cipher_create(
          `aes-${this.#spec.bits}-${this.#spec.mode}`,
          keyBytes,
          ivBytes,
          isEncrypt ? 1 : 0,
        );
      } catch (error) {
        throw opFailure(error);
      }
      cipherFinalizer.register(this, this.#stateId, this);
    }

    _mode() {
      return this.#spec.mode;
    }

    _isFinalized() {
      return this.#finalized;
    }

    _stateId() {
      return this.#stateId;
    }

    _transform(chunk, encoding, callback) {
      try {
        const result = this.update(chunk, encoding);
        if (result.length > 0) this.push(result);
        callback();
      } catch (error) {
        callback(error);
      }
    }

    _flush(callback) {
      try {
        const result = this.final();
        if (result.length > 0) this.push(result);
        callback();
      } catch (error) {
        callback(error);
      }
    }

    _destroy(error, callback) {
      this.#finalized = true;
      if (this.#stateId !== null) {
        const id = this.#stateId;
        this.#stateId = null;
        cipherFinalizer.unregister(this);
        ops.op_crypto_cipher_destroy(id);
      }
      callback(error);
    }

    update(data, inputEncoding, outputEncoding) {
      if (this.#finalized) {
        throw new Error("Trying to add data in unsupported state");
      }
      let result;
      try {
        result = wrapBytes(ops.op_crypto_cipher_update(
          this.#stateId,
          decode(data, inputEncoding),
          this.#autoPadding ? 1 : 0,
        ));
      } catch (error) {
        throw opFailure(error);
      }
      return output(result, outputEncoding);
    }

    setAAD(data) {
      if (this.#finalized) throw invalidCipherState("setAAD");
      try {
        ops.op_crypto_cipher_set_aad(this.#stateId, decode(data));
      } catch (error) {
        throw opFailure(error);
      }
      return this;
    }

    setAutoPadding(value = true) {
      if (this.#finalized) throw invalidCipherState("setAutoPadding");
      this.#autoPadding = Boolean(value);
      return this;
    }

    _finishRaw() {
      if (this.#finalized) throw invalidCipherState();
      this.#finalized = true;
      const id = this.#stateId;
      this.#stateId = null;
      cipherFinalizer.unregister(this);
      try {
        return wrapBytes(ops.op_crypto_cipher_final(id, this.#autoPadding ? 1 : 0));
      } catch (error) {
        throw opFailure(error);
      }
    }
  }

  class Cipheriv extends CipherBase {
    #tag = null;

    constructor(algorithm, key, iv, options = {}) {
      super(algorithm, key, iv, options, true);
    }

    final(outputEncoding) {
      const result = this._finishRaw();
      let ciphertext = result;
      if (this._mode() === "gcm") {
        this.#tag = result.subarray(result.length - 16);
        ciphertext = result.subarray(0, result.length - 16);
      }
      return output(ciphertext, outputEncoding);
    }

    getAuthTag() {
      if (this._mode() !== "gcm" || !this._isFinalized() || this.#tag === null) {
        throw invalidCipherState("getAuthTag");
      }
      return Buffer.from(this.#tag);
    }
  }

  class Decipheriv extends CipherBase {
    #tagSet = false;

    constructor(algorithm, key, iv, options = {}) {
      super(algorithm, key, iv, options, false);
    }

    setAuthTag(tag) {
      if (this._isFinalized()) throw invalidCipherState("setAuthTag");
      try {
        ops.op_crypto_cipher_set_tag(this._stateId(), decode(tag));
      } catch (error) {
        throw opFailure(error);
      }
      this.#tagSet = true;
      return this;
    }

    final(outputEncoding) {
      if (this._isFinalized()) throw invalidCipherState();
      if (this._mode() === "gcm" && !this.#tagSet) {
        throw cipherFailure("ERR_CRYPTO_INVALID_AUTH_TAG", "Auth tag is required");
      }
      return output(this._finishRaw(), outputEncoding);
    }
  }

  const toVerifyKey = (key) => {
    const der = keyDer(key);
    if (der[0] !== 0x30) return der;
    const outer = readDerElement(der, 0);
    const first = readDerElement(der, outer.start);
    return first.tag === 0x30 ? spkiToRing(der) : der;
  };

  const ecdsaRawToDer = (raw) => {
    const half = raw.length / 2;
    const r = derInteger(raw.subarray(0, half));
    const s = derInteger(raw.subarray(half));
    const body = Buffer.concat([r, s]);
    return Buffer.concat([Buffer.from([0x30, ...derLength(body.length)]), body]);
  };

  const ecdsaDerToRaw = (der, size) => {
    const sequence = readDerElement(der, 0);
    const r = readDerElement(der, sequence.start);
    const s = readDerElement(der, r.end);
    const pad = (value, start, end) => {
      let begin = start;
      while (begin < end - 1 && der[begin] === 0) begin += 1;
      const bytes = der.subarray(begin, end);
      if (bytes.length > size) return null;
      return Buffer.concat([Buffer.alloc(size - bytes.length), bytes]);
    };
    const left = pad(der, r.start, r.end);
    const right = pad(der, s.start, s.end);
    return left === null || right === null ? null : Buffer.concat([left, right]);
  };

  const opFailure = (error) => {
    const [code, detail] = opErrorParts(error);
    if (detail === undefined) return error;
    const ErrorCtor = code === "ERR_CRYPTO_INVALID_DIGEST" || code === "ERR_INVALID_ARG_VALUE"
      ? TypeError
      : code === "ERR_OUT_OF_RANGE"
        ? RangeError
        : Error;
    const failure = new ErrorCtor(detail);
    failure.code = code;
    return failure;
  };

  const keyTypeError = (actual, expected) => {
    const error = new TypeError(`Invalid key object type ${actual}, expected ${expected}.`);
    error.code = "ERR_CRYPTO_INVALID_KEY_OBJECT_TYPE";
    return error;
  };

  const signDigest = (algorithm) => {
    if (typeof algorithm !== "string") {
      throw new codes.ERR_INVALID_ARG_TYPE("algorithm", "string", algorithm);
    }
    const name = algorithm.toLowerCase();
    const bare = /^sha-?(1|224|256|384|512)$/.exec(name);
    const prefixed = bare === null ? /^rsa-sha(1|224|256|384|512)$/.exec(name) : null;
    const bits = bare?.[1] ?? prefixed?.[1];
    if (bits === undefined) {
      const error = new TypeError(`Invalid digest: ${algorithm}`);
      error.code = "ERR_CRYPTO_INVALID_DIGEST";
      throw error;
    }
    return `sha${bits}`;
  };

  const signOptions = (key) => {
    if (key === null || typeof key !== "object") {
      return { padding: undefined, saltLength: undefined };
    }
    const { padding, saltLength } = key;
    if (padding !== undefined) validateInt32(padding, "key.padding");
    if (saltLength !== undefined) validateInt32(saltLength, "key.saltLength");
    return { padding, saltLength };
  };

  const unsupportedOperation = () => {
    const error = new Error("Unsupported crypto operation");
    error.code = "ERR_CRYPTO_UNSUPPORTED_OPERATION";
    return error;
  };

  const keyObjectSource = (key) => {
    if (key instanceof KeyObject) return key;
    if (key !== null && typeof key === "object" && key.key instanceof KeyObject) {
      return key.key;
    }
    return null;
  };

  const signKeyInfo = (key) => {
    const options = signOptions(key);
    const source = keyObjectSource(key);
    const keyObject = source ?? createPrivateKey(key);
    if (keyObject.type !== "private") throw keyTypeError(keyObject.type, "private");
    return {
      der: keyDer(keyObject),
      type: keyObject.asymmetricKeyType,
      namedCurve: keyObject.asymmetricKeyDetails?.namedCurve,
      hashAlgorithm: keyObject.asymmetricKeyDetails?.hashAlgorithm,
      padding: options.padding,
      saltLength: options.saltLength,
    };
  };

  const verifyKeyInfo = (key) => {
    const options = signOptions(key);
    const source = keyObjectSource(key);
    let keyObject;
    let type;
    let namedCurve;
    let hashAlgorithm;
    if (source === null) {
      keyObject = createPublicKey(key);
    } else if (source.type === "private") {
      type = source.asymmetricKeyType;
      namedCurve = source.asymmetricKeyDetails?.namedCurve;
      hashAlgorithm = source.asymmetricKeyDetails?.hashAlgorithm;
      keyObject = createPublicKey(source);
    } else if (source.type === "public") {
      keyObject = source;
    } else {
      throw keyTypeError(source.type, "public or private");
    }
    const keyType = type ?? keyObject.asymmetricKeyType;
    const isPss = keyType === "rsa-pss" || (keyType === "rsa" && options.padding === 6);
    return {
      der: isPss ? keyDer(keyObject) : toVerifyKey(keyObject),
      type: keyType,
      namedCurve: namedCurve ?? keyObject.asymmetricKeyDetails?.namedCurve,
      hashAlgorithm: hashAlgorithm ?? keyObject.asymmetricKeyDetails?.hashAlgorithm,
      padding: options.padding,
      saltLength: options.saltLength,
    };
  };

  const signingOperation = (digest, info) => {
    if (info.type === "ed25519") {
      if (digest === null) return "ed25519";
      throw unsupportedOperation();
    }
    if (info.type === "rsa-pss") {
      return `rsa-pss-${digest ?? info.hashAlgorithm ?? "sha256"}`;
    }
    const hash = digest ?? "sha256";
    if (info.type === "rsa") {
      if (info.padding === 6) return `rsa-pss-${hash}`;
      if (info.padding !== undefined && info.padding !== 1) {
        const error = new Error("illegal or unsupported padding mode");
        error.code = "ERR_OSSL_ILLEGAL_OR_UNSUPPORTED_PADDING_MODE";
        throw error;
      }
      return `rsa-${hash}`;
    }
    if (info.type === "ec") {
      if (info.namedCurve === "prime256v1") return `ecdsa-p256-${hash}`;
      if (info.namedCurve === "secp384r1") return `ecdsa-p384-${hash}`;
    }
    throw unsupportedOperation();
  };

  const signData = (digest, data, key) => {
    const info = signKeyInfo(key);
    const algorithm = signingOperation(digest, info);
    try {
      const signature = wrapBytes(
        ops.op_crypto_sign(algorithm, info.der, data, info.padding, info.saltLength),
      );
      return algorithm.startsWith("ecdsa") ? ecdsaRawToDer(signature) : signature;
    } catch (error) {
      throw opFailure(error);
    }
  };

  const verifyData = (digest, data, key, bytes) => {
    const info = verifyKeyInfo(key);
    const algorithm = signingOperation(digest, info);
    const candidates = [bytes];
    if (algorithm.startsWith("ecdsa") && bytes[0] === 0x30) {
      const size = info.namedCurve === "secp384r1" ? 48 : 32;
      const raw = ecdsaDerToRaw(bytes, size);
      if (raw !== null) candidates.push(raw);
    }
    for (const candidate of candidates) {
      try {
        if (
          ops.op_crypto_verify(algorithm, info.der, candidate, data, info.padding, info.saltLength)
        ) {
          return true;
        }
      } catch (error) {
        throw opFailure(error);
      }
    }
    return false;
  };

  class Sign {
    #digest;
    #stateId = null;
    #finalized = false;

    constructor(algorithm) {
      this.#digest = signDigest(algorithm);
    }

    update(data, inputEncoding) {
      if (this.#finalized) throw invalidCipherState("update");
      if (this.#stateId === null) {
        this.#stateId = callOp(ops.op_crypto_sign_create, this.#digest);
        hashFinalizer.register(this, this.#stateId, this);
      }
      callOp(ops.op_crypto_hash_update, this.#stateId, decode(data, inputEncoding));
      return this;
    }

    sign(key, outputEncoding) {
      if (this.#finalized) throw invalidCipherState("sign");
      if (this.#stateId === null) {
        this.#finalized = true;
        return output(signData(this.#digest, EMPTY_BYTES, key), outputEncoding);
      }
      const info = signKeyInfo(key);
      const algorithm = signingOperation(this.#digest, info);
      this.#finalized = true;
      const id = this.#stateId;
      this.#stateId = null;
      hashFinalizer.unregister(this);
      let signature;
      try {
        signature = wrapBytes(
          ops.op_crypto_sign_digest(algorithm, info.der, id, info.padding, info.saltLength),
        );
      } catch (error) {
        throw opFailure(error);
      }
      return output(signature, outputEncoding);
    }
  }

  class Verify {
    #digest;
    #stateId = null;
    #finalized = false;

    constructor(algorithm) {
      this.#digest = signDigest(algorithm);
    }

    update(data, inputEncoding) {
      if (this.#finalized) throw invalidCipherState("update");
      if (this.#stateId === null) {
        this.#stateId = callOp(ops.op_crypto_sign_create, this.#digest);
        hashFinalizer.register(this, this.#stateId, this);
      }
      callOp(ops.op_crypto_hash_update, this.#stateId, decode(data, inputEncoding));
      return this;
    }

    verify(key, signature, signatureEncoding) {
      if (this.#finalized) throw invalidCipherState("verify");
      const bytes = typeof signature === "string" && signatureEncoding !== undefined
        ? Buffer.from(signature, signatureEncoding)
        : decode(signature, signatureEncoding);
      if (this.#stateId === null) {
        this.#finalized = true;
        return verifyData(this.#digest, EMPTY_BYTES, key, bytes);
      }
      const info = verifyKeyInfo(key);
      const algorithm = signingOperation(this.#digest, info);
      this.#finalized = true;
      const id = this.#stateId;
      this.#stateId = null;
      hashFinalizer.unregister(this);
      try {
        return ops.op_crypto_verify_digest(
          algorithm, info.der, bytes, id, info.padding, info.saltLength,
        );
      } catch (error) {
        throw opFailure(error);
      }
    }
  }

  const sign = (algorithm, data, key) => {
    if (algorithm != null && typeof algorithm !== "string") {
      throw new codes.ERR_INVALID_ARG_TYPE("algorithm", "string", algorithm);
    }
    const digest = algorithm == null ? null : signDigest(algorithm);
    return signData(digest, decode(data), key);
  };

  const verify = (algorithm, data, key, signature) => {
    if (algorithm != null && typeof algorithm !== "string") {
      throw new codes.ERR_INVALID_ARG_TYPE("algorithm", "string", algorithm);
    }
    const digest = algorithm == null ? null : signDigest(algorithm);
    return verifyData(digest, decode(data), key, decode(signature));
  };

  const RSA_PKCS1_PADDING = 1;
  const RSA_NO_PADDING = 3;
  const RSA_PKCS1_OAEP_PADDING = 4;

  const rsaInput = (value, name, encoding) => {
    if (typeof value === "string") {
      return Buffer.from(value, encoding === "buffer" ? "utf8" : encoding);
    }
    if (ArrayBuffer.isView(value)) {
      return Buffer.from(value.buffer, value.byteOffset, value.byteLength);
    }
    if (value instanceof ArrayBuffer) return Buffer.from(value);
    throw new codes.ERR_INVALID_ARG_TYPE(
      name,
      ["string", "ArrayBuffer", "Buffer", "TypedArray", "DataView"],
      value,
    );
  };

  const rsaKey = (key, kind) => {
    const source = keyObjectSource(key);
    let keyObject = source;
    if (keyObject === null) {
      keyObject = kind === "private" ? createPrivateKey(key) : createPublicKey(key);
    }
    if (kind === "private") {
      if (keyObject.type !== "private") throw keyTypeError(keyObject.type, "private");
      return keyObject;
    }
    if (keyObject.type === "private") keyObject = createPublicKey(keyObject);
    else if (keyObject.type !== "public") throw keyTypeError(keyObject.type, "private or public");
    return keyObject;
  };

  const rsaCipher = (operation, defaultPadding, keyKind, key, buffer) => {
    const keyObject = rsaKey(key, keyKind);
    const options = key !== null && (typeof key === "object" || typeof key === "function")
      ? key
      : undefined;
    const padding = (options?.padding || defaultPadding) >>> 0;
    const { oaepHash, mgf1Hash, oaepLabel, encoding } = options ?? {};
    if (oaepHash !== undefined) validateString(oaepHash, "key.oaepHash");
    if (mgf1Hash !== undefined) validateString(mgf1Hash, "key.mgf1Hash");
    const label = oaepLabel === undefined
      ? Buffer.alloc(0)
      : rsaInput(oaepLabel, "key.oaepLabel", encoding);
    const data = rsaInput(buffer, "buffer", encoding);
    try {
      const result = ops.op_crypto_rsa_cipher(
        operation,
        keyDer(keyObject),
        data,
        padding,
        oaepHash,
        mgf1Hash,
        label,
      );
      return wrapBytes(result);
    } catch (error) {
      throw opFailure(error);
    }
  };

  const privateEncrypt = (key, buffer) =>
    rsaCipher("private-encrypt", RSA_PKCS1_PADDING, "private", key, buffer);
  const publicDecrypt = (key, buffer) =>
    rsaCipher("public-decrypt", RSA_PKCS1_PADDING, "public", key, buffer);
  const publicEncrypt = (key, buffer) =>
    rsaCipher("public-encrypt", RSA_PKCS1_OAEP_PADDING, "public", key, buffer);
  const privateDecrypt = (key, buffer) =>
    rsaCipher("private-decrypt", RSA_PKCS1_OAEP_PADDING, "private", key, buffer);

  const pbkdf2Sync = (password, salt, iterations, keylen, digest) => {
    const bytes = callOp(
      ops.op_crypto_pbkdf2,
      String(digest),
      decode(password),
      decode(salt),
      iterations,
      keylen,
    );
    return wrapBytes(bytes);
  };

  // The async KDF forms keep their callback contract: synchronous argument
  // errors are delivered via microtask, while async op promises settle via
  // `.then()` without an extra microtask hop.
  const kdfAsync = (start, callback) => {
    let task;
    try {
      task = start();
    } catch (error) {
      queueMicrotask(() => callback(opFailure(error)));
      return;
    }
    task.then(
      (bytes) => callback(null, wrapBytes(bytes)),
      (error) => callback(opFailure(error)),
    );
  };

  const pbkdf2 = (password, salt, iterations, keylen, digest, callback) => {
    if (typeof digest === "function") {
      callback = digest;
      digest = "sha1";
    }
    kdfAsync(() => ops.op_crypto_pbkdf2_async(
      String(digest), decode(password), decode(salt), iterations, keylen,
    ), callback);
  };

  const scryptParams = (options = {}) => {
    const N = options.N ?? 16384;
    const r = options.r ?? 8;
    const p = options.p ?? 1;
    const logN = Math.log2(N);
    if (!Number.isInteger(logN) || logN < 1) {
      throw cipherFailure("ERR_CRYPTO_INVALID_SCRYPT_PARAMS", "Invalid scrypt N");
    }
    return [logN, r, p];
  };

  const scryptSync = (password, salt, keylen, options = {}) => {
    const [logN, r, p] = scryptParams(options);
    const bytes = callOp(
      ops.op_crypto_scrypt,
      decode(password),
      decode(salt),
      logN,
      r,
      p,
      keylen,
    );
    return wrapBytes(bytes);
  };

  const scrypt = (password, salt, keylen, options, callback) => {
    if (typeof options === "function") {
      callback = options;
      options = {};
    }
    kdfAsync(() => {
      const [logN, r, p] = scryptParams(options);
      return ops.op_crypto_scrypt_async(
        decode(password), decode(salt), logN, r, p, keylen,
      );
    }, callback);
  };

  const hkdfSync = (digest, ikm, salt, info, keylen) => {
    const bytes = callOp(
      ops.op_crypto_hkdf,
      String(digest),
      prepareSecretKey(ikm, undefined, false, false),
      decode(salt),
      decode(info),
      keylen,
    );
    return wrapBytes(bytes);
  };

  const hkdf = (digest, ikm, salt, info, keylen, callback) => {
    kdfAsync(() => ops.op_crypto_hkdf_async(
      String(digest),
      prepareSecretKey(ikm, undefined, false, false),
      decode(salt),
      decode(info),
      keylen,
    ), callback);
  };

  const randomFill = (buffer, offset, size, callback) => {
    if (typeof offset === "function") {
      callback = offset;
      offset = 0;
      size = undefined;
    } else if (typeof size === "function") {
      callback = size;
      size = undefined;
    }
    const fill = async () => {
      const target = randomTarget(buffer, offset, size);
      target.set(await ops.op_crypto_random_async(target.byteLength));
      return buffer;
    };
    fill().then((result) => callback(null, result), (error) => callback(opFailure(error)));
  };

  const randomIntSync = (min, max) => {
    if (max === undefined) {
      max = min;
      min = 0;
    }
    if (!Number.isSafeInteger(min) || !Number.isSafeInteger(max) || min >= max) {
      throw cipherFailure("ERR_OUT_OF_RANGE", "randomInt range is invalid");
    }
    const range = max - min;
    if (range > 2 ** 48) {
      throw cipherFailure("ERR_OUT_OF_RANGE", "randomInt range is too large");
    }
    const limit = Math.floor(2 ** 48 / range) * range;
    for (;;) {
      const bytes = randomFillSync(Buffer.alloc(6));
      let value = 0;
      for (const byte of bytes) value = value * 256 + byte;
      if (value < limit) return min + (value % range);
    }
  };

  const randomInt = (min, max, callback) => {
    if (typeof max === "function") {
      callback = max;
      max = min;
      min = 0;
    }
    if (typeof callback === "function") {
      queueMicrotask(() => {
        try {
          callback(null, randomIntSync(min, max));
        } catch (error) {
          callback(error);
        }
      });
      return undefined;
    }
    return randomIntSync(min, max);
  };

  const x509State = new WeakMap();

  const callX509Op = (operation, ...args) => {
    try {
      return operation(...args);
    } catch (error) {
      throw opError(error);
    }
  };

  const x509StateOf = (certificate) => {
    const state = x509State.get(certificate);
    if (state === undefined) {
      throw new codes.ERR_INVALID_THIS("X509Certificate");
    }
    return state;
  };

  const x509InvalidName = () => {
    const error = new TypeError("Invalid name");
    error.code = "ERR_INVALID_ARG_VALUE";
    return error;
  };

  const x509NormalizeName = (value, name) => {
    validateString(value, name);
    let normalized = value;
    if (normalized.length > 1 && normalized.endsWith("\u0000")) {
      normalized = normalized.slice(0, -1);
    }
    if (normalized.includes("\u0000")) {
      throw x509InvalidName();
    }
    return normalized;
  };

  const x509Flags = (options = {}) => {
    validateObject(options, "options");
    const subject = options.subject === undefined ? "default" : options.subject;
    validateString(subject, "options.subject");
    const wildcards = options.wildcards === undefined ? true : options.wildcards;
    validateBoolean(wildcards, "options.wildcards");
    const partialWildcards = options.partialWildcards === undefined
      ? true
      : options.partialWildcards;
    validateBoolean(partialWildcards, "options.partialWildcards");
    const multiLabelWildcards = options.multiLabelWildcards === undefined
      ? false
      : options.multiLabelWildcards;
    validateBoolean(multiLabelWildcards, "options.multiLabelWildcards");
    const singleLabelSubdomains = options.singleLabelSubdomains === undefined
      ? false
      : options.singleLabelSubdomains;
    validateBoolean(singleLabelSubdomains, "options.singleLabelSubdomains");
    if (subject !== "default" && subject !== "always" && subject !== "never") {
      throw new codes.ERR_INVALID_ARG_VALUE("options.subject", subject);
    }
    return {
      subject,
      // Must match CheckFlags bit values in thinpack-node-x509.
      options: (wildcards ? 0 : 1) |
        (partialWildcards ? 0 : 2) |
        (multiLabelWildcards ? 4 : 0) |
        (singleLabelSubdomains ? 8 : 0),
    };
  };

  const x509ToNameObject = (name) => {
    const object = Object.create(null);
    if (name) {
      for (const key of Object.keys(name)) object[key] = name[key];
    }
    return object;
  };

  const x509LegacyObject = (info) => {
    let infoAccess;
    if (info.infoAccess) {
      infoAccess = Object.create(null);
      for (const [key, values] of info.infoAccess) infoAccess[key] = values;
    }
    return {
      subject: x509ToNameObject(info.subject),
      issuer: x509ToNameObject(info.issuer),
      subjectaltname: info.subjectaltname ?? undefined,
      infoAccess,
      ca: Boolean(info.ca),
      modulus: info.modulus ?? undefined,
      exponent: info.exponent ?? undefined,
      pubkey: info.pubkey ? Buffer.from(info.pubkey) : undefined,
      bits: info.bits ?? undefined,
      valid_from: info.valid_from,
      valid_to: info.valid_to,
      fingerprint: info.fingerprint,
      fingerprint256: info.fingerprint256,
      fingerprint512: info.fingerprint512,
      ext_key_usage: info.ext_key_usage?.length ? info.ext_key_usage : undefined,
      serialNumber: info.serialNumber,
      raw: Buffer.from(info.raw),
      asn1Curve: info.asn1Curve ?? undefined,
      nistCurve: info.nistCurve ?? undefined,
    };
  };

  class X509Certificate {
    constructor(buffer) {
      if (typeof buffer === "string") {
        buffer = Buffer.from(buffer);
      } else if (!ArrayBuffer.isView(buffer)) {
        throw new codes.ERR_INVALID_ARG_TYPE(
          "buffer",
          ["string", "Buffer", "TypedArray", "DataView"],
          buffer,
        );
      }
      const input = Buffer.from(
        buffer.buffer,
        buffer.byteOffset,
        buffer.byteLength,
      );
      const info = callX509Op(ops.op_crypto_x509_certificate, input);
      x509State.set(this, {
        info,
        der: wrapBytes(info.raw),
        spki: wrapBytes(info.spki),
        pem: undefined,
        publicKey: undefined,
      });
    }

    get subject() { return x509StateOf(this).info.subjectText; }
    get subjectAltName() { return x509StateOf(this).info.subjectAltName ?? undefined; }
    get issuer() { return x509StateOf(this).info.issuerText; }
    get issuerCertificate() {
      x509StateOf(this);
      return undefined;
    }

    get infoAccess() { return x509StateOf(this).info.infoAccessText ?? undefined; }
    get validFrom() { return x509StateOf(this).info.valid_from; }
    get validTo() { return x509StateOf(this).info.valid_to; }
    get validFromDate() { return new Date(x509StateOf(this).info.validFromUnix * 1000); }
    get validToDate() { return new Date(x509StateOf(this).info.validToUnix * 1000); }
    get fingerprint() { return x509StateOf(this).info.fingerprint; }
    get fingerprint256() { return x509StateOf(this).info.fingerprint256; }
    get fingerprint512() { return x509StateOf(this).info.fingerprint512; }
    get keyUsage() { return x509StateOf(this).info.keyUsage ?? undefined; }
    get serialNumber() { return x509StateOf(this).info.serialNumber; }
    get signatureAlgorithm() { return x509StateOf(this).info.signatureAlgorithm ?? undefined; }
    get signatureAlgorithmOid() { return x509StateOf(this).info.signatureAlgorithmOid; }
    get ca() { return x509StateOf(this).info.ca; }
    get raw() { return x509StateOf(this).der; }

    get publicKey() {
      const state = x509StateOf(this);
      if (state.publicKey === undefined) {
        state.publicKey = createPublicKey({
          key: state.spki,
          format: "der",
          type: "spki",
        });
      }
      return state.publicKey;
    }

    toString() {
      const state = x509StateOf(this);
      if (state.pem === undefined) {
        const body = state.der.toString("base64").match(/.{1,64}/g).join("\n");
        state.pem = `-----BEGIN CERTIFICATE-----\n${body}\n-----END CERTIFICATE-----\n`;
      }
      return state.pem;
    }

    toJSON() {
      return this.toString();
    }

    checkHost(name, options) {
      const state = x509StateOf(this);
      const normalized = x509NormalizeName(name, "name");
      const flags = x509Flags(options);
      return callX509Op(ops.op_crypto_x509_check_host, state.der, normalized, flags)
        ?? undefined;
    }

    checkEmail(email, options) {
      const state = x509StateOf(this);
      const normalized = x509NormalizeName(email, "email");
      const flags = x509Flags(options);
      return callX509Op(ops.op_crypto_x509_check_email, state.der, normalized, flags)
        ? email
        : undefined;
    }

    checkIP(ip, options) {
      const state = x509StateOf(this);
      validateString(ip, "ip");
      x509Flags(options);
      const status = callX509Op(ops.op_crypto_x509_check_ip, state.der, ip);
      if (status === 2) throw x509InvalidName();
      return status === 1 ? ip : undefined;
    }

    checkIssued(otherCert) {
      const state = x509StateOf(this);
      const otherState = otherCert !== null && typeof otherCert === "object"
        ? x509State.get(otherCert)
        : undefined;
      if (otherState === undefined) {
        throw new codes.ERR_INVALID_ARG_TYPE("otherCert", "X509Certificate", otherCert);
      }
      return callX509Op(ops.op_crypto_x509_check_issued, state.der, otherState.der);
    }

    checkPrivateKey(pkey) {
      const state = x509StateOf(this);
      if (!(pkey instanceof KeyObject)) {
        throw new codes.ERR_INVALID_ARG_TYPE("pkey", "KeyObject", pkey);
      }
      if (pkey.type !== "private") {
        throw new codes.ERR_INVALID_ARG_VALUE("pkey", pkey);
      }
      const publicDer = Buffer.from(keyDer(createPublicKey(pkey)));
      return publicDer.equals(state.spki);
    }

    verify(pkey) {
      const state = x509StateOf(this);
      if (!(pkey instanceof KeyObject)) {
        throw new codes.ERR_INVALID_ARG_TYPE("pkey", "KeyObject", pkey);
      }
      if (pkey.type !== "public") {
        throw new codes.ERR_INVALID_ARG_VALUE("pkey", pkey);
      }
      return callX509Op(ops.op_crypto_x509_verify, state.der, keyDer(pkey));
    }

    toLegacyObject() {
      return x509LegacyObject(x509StateOf(this).info);
    }
  }

  const getRandomBytesAlias = (key) => ({
    enumerable: false,
    configurable: true,
    get() {
      let value = randomBytes;
      if (require("node:thinpack/internal/options").getOptionValue("--pending-deprecation")) {
        value = require("node:thinpack/internal/util").deprecate(
          randomBytes,
          `crypto.${key} is deprecated.`,
          "DEP0115",
        );
      }
      Object.defineProperty(this, key, {
        __proto__: null,
        enumerable: false,
        configurable: true,
        writable: true,
        value,
      });
      return value;
    },
    set(value) {
      Object.defineProperty(this, key, {
        __proto__: null,
        enumerable: true,
        configurable: true,
        writable: true,
        value,
      });
    },
  });

  const subtleAlgorithmName = (algorithm) =>
    typeof algorithm === "string" ? algorithm : algorithm?.name;

  const normalizeKeyUsages = (usages, allowed) => {
    const list = [];
    const seen = new Set();
    for (const usage of usages ?? []) {
      if (!allowed.includes(usage)) {
        throw subtleSyntaxError(`Unsupported key usage '${usage}'`);
      }
      if (!seen.has(usage)) {
        seen.add(usage);
        list.push(usage);
      }
    }
    return list;
  };

  const checkJwkUsages = (jwk, usages, extractable) => {
    if (jwk.ext === false && extractable) {
      throw subtleDataError("JWK ext is false while extractable is true");
    }
    if (Array.isArray(jwk.key_ops)) {
      for (const usage of usages) {
        if (!jwk.key_ops.includes(usage)) {
          throw subtleDataError(`Key usage '${usage}' is not allowed by JWK key_ops`);
        }
      }
    }
  };

  const wrapRawOkpSpki = (prefix, rawBytes) => {
    if (rawBytes.byteLength !== 32) {
      throw subtleDataError(`Invalid raw key length: expected 32, got ${rawBytes.byteLength}`);
    }
    const spki = new Uint8Array(prefix.length + 32);
    spki.set(prefix, 0);
    spki.set(rawBytes, prefix.length);
    return spki;
  };

  const deriveX25519Bits = async (algorithm, baseKey, length) => {
    if (baseKey?.type !== "private" || baseKey._kind !== "x25519") {
      throw subtleInvalidAccess("X25519 derivation requires an X25519 private key");
    }
    const peer = algorithm?.public;
    if (peer?.type !== "public" || peer._kind !== "x25519") {
      throw subtleInvalidAccess("X25519 derivation requires an X25519 public key");
    }
    let shared;
    try {
      shared = await ops.op_crypto_diffie_hellman_async(baseKey._pkcs8, peer._spki);
    } catch (error) {
      throw subtleOpError(error, "OperationError");
    }
    if (length === null || length === undefined) {
      return asArrayBuffer(shared);
    }
    if (typeof length !== "number" || !Number.isInteger(length) || length < 0 || length > 256) {
      throw subtleOperationError(`Invalid X25519 derived bit length: ${length}`);
    }
    if (length === 0) return new ArrayBuffer(0);
    const byteLength = Math.ceil(length / 8);
    const result = shared.slice(0, byteLength);
    const remainder = length % 8;
    if (remainder !== 0) {
      result[byteLength - 1] &= 0xff << (8 - remainder);
    }
    return asArrayBuffer(result);
  };

  const subtle = {
    async digest(algorithm, data) {
      const name = subtleAlgorithmName(algorithm);
      try {
        const bytes = await ops.op_crypto_hash_async(normalizeAlgorithm(name), toBytes(data));
        return asArrayBuffer(bytes);
      } catch (error) {
        throw subtleOpError(error, "NotSupportedError");
      }
    },

    async importKey(format, keyData, algorithm, extractable, usages) {
      const rawName = subtleAlgorithmName(algorithm);
      const normalized = normalizeAlgorithm(rawName);
      const isEd25519 = normalized === "ed25519";
      const isX25519 = normalized === "x25519";

      if (format === "raw") {
        const key = toBytes(keyData).slice();
        if (isEd25519 || isX25519) {
          const allowed = isEd25519 ? ["verify"] : [];
          const validUsages = normalizeKeyUsages(usages, allowed);
          const spki = wrapRawOkpSpki(isEd25519 ? ED25519_SPKI_PREFIX : X25519_SPKI_PREFIX, key);
          try {
            await ops.op_crypto_import_key_async("public", "spki", spki);
          } catch (error) {
            throw subtleOpError(error, "DataError");
          }
          return new CryptoKey({
            type: "public",
            extractable: Boolean(extractable),
            algorithm: { name: isEd25519 ? "Ed25519" : "X25519" },
            usages: validUsages,
            _kind: isEd25519 ? "ed25519" : "x25519",
            _key: key,
            _spki: spki,
          });
        }
        const isAes = normalized === "aesgcm" || normalized === "aescbc";
        if (isAes && key.length !== 16 && key.length !== 24 && key.length !== 32) {
          throw subtleDataError(`Invalid AES key length: ${key.length}`);
        }
        const algorithm_ = { name: rawName };
        if (isAes) algorithm_.length = key.length * 8;
        if (normalized === "hmac" && algorithm?.hash !== undefined) {
          algorithm_.hash = { name: hashNameOf(algorithm) };
        }
        return new CryptoKey({
          type: "secret",
          extractable: Boolean(extractable),
          algorithm: algorithm_,
          usages: Array.from(usages ?? []),
          _kind: isAes ? "aes" : undefined,
          _key: key,
        });
      }

      const hashName = hashNameOf(algorithm);
      if (format === "spki") {
        const spki = toBytes(keyData).slice();
        let parsed;
        try {
          parsed = await ops.op_crypto_import_key_async("public", "spki", spki);
        } catch (error) {
          throw subtleOpError(error, "DataError");
        }
        const ringKey = spkiToRing(spki);
        if (isEd25519 || isX25519) {
          const expectedKind = isEd25519 ? "ed25519" : "x25519";
          if (parsed.kind !== expectedKind) {
            throw subtleDataError(`Expected ${isEd25519 ? "Ed25519" : "X25519"} SPKI key`);
          }
          const validUsages = normalizeKeyUsages(usages, isEd25519 ? ["verify"] : []);
          return new CryptoKey({
            type: "public",
            extractable: Boolean(extractable),
            algorithm: { name: isEd25519 ? "Ed25519" : "X25519" },
            usages: validUsages,
            _kind: expectedKind,
            _key: ringKey,
            _spki: spki,
          });
        }
        const isEc = rawName === "ECDSA" || rawName === "ECDSA_P384";
        const curve = isEc && (algorithm?.namedCurve === "P-384" || rawName === "ECDSA_P384")
          ? "P-384"
          : "P-256";
        const kind = isEc ? (curve === "P-384" ? "ec384" : "ec") : "rsa";
        const algorithm_ = { name: isEc ? "ECDSA" : rawName, hash: { name: hashName } };
        if (isEc) algorithm_.namedCurve = curve;
        else algorithm_.modulusLength = parsed.modulusLength;
        return new CryptoKey({
          type: "public",
          extractable: Boolean(extractable),
          algorithm: algorithm_,
          usages: Array.from(usages ?? []),
          _kind: kind,
          _key: ringKey,
          _spki: spki,
        });
      }

      if (format === "pkcs8") {
        let parsed;
        try {
          parsed = await ops.op_crypto_import_key_async("private", "pkcs8", toBytes(keyData));
        } catch (error) {
          throw subtleOpError(error, "DataError");
        }
        const der = wrapBytes(parsed.der);
        if (isEd25519 || isX25519) {
          const expectedKind = isEd25519 ? "ed25519" : "x25519";
          if (parsed.kind !== expectedKind) {
            throw subtleDataError(`Expected ${isEd25519 ? "Ed25519" : "X25519"} PKCS#8 key`);
          }
          const allowed = isEd25519 ? ["sign"] : ["deriveKey", "deriveBits"];
          const validUsages = normalizeKeyUsages(usages, allowed);
          if (validUsages.length === 0) {
            throw subtleSyntaxError("Usages cannot be empty when importing a private key");
          }
          return new CryptoKey({
            type: "private",
            extractable: Boolean(extractable),
            algorithm: { name: isEd25519 ? "Ed25519" : "X25519" },
            usages: validUsages,
            _kind: expectedKind,
            _pkcs8: der,
            _key: der,
          });
        }
        const isEc = rawName === "ECDSA" || rawName === "ECDSA_P384";
        const curve = isEc && (algorithm?.namedCurve === "P-384" || rawName === "ECDSA_P384")
          ? "P-384"
          : "P-256";
        const kind = isEc ? (curve === "P-384" ? "ec384" : "ec") : "rsa";
        const algorithm_ = { name: isEc ? "ECDSA" : rawName, hash: { name: hashName } };
        if (isEc) algorithm_.namedCurve = curve;
        return new CryptoKey({
          type: "private",
          extractable: Boolean(extractable),
          algorithm: algorithm_,
          usages: Array.from(usages ?? []),
          _kind: kind,
          _pkcs8: der,
          _key: der,
        });
      }

      if (format === "jwk") {
        if (keyData === null || typeof keyData !== "object") {
          throw subtleDataError("JWK keyData must be an object");
        }
        const jwk = { ...keyData };
        const isPrivate = jwk.d !== undefined;
        if (isEd25519 || isX25519) {
          const expectedCurve = isEd25519 ? "Ed25519" : "X25519";
          if (jwk.kty !== "OKP" || jwk.crv !== expectedCurve) {
            throw subtleDataError(`Expected OKP JWK with crv '${expectedCurve}'`);
          }
          const allowed = isPrivate
            ? (isEd25519 ? ["sign"] : ["deriveKey", "deriveBits"])
            : (isEd25519 ? ["verify"] : []);
          const validUsages = normalizeKeyUsages(usages, allowed);
          if (isPrivate && validUsages.length === 0) {
            throw subtleSyntaxError("Usages cannot be empty when importing a private key");
          }
          checkJwkUsages(jwk, validUsages, Boolean(extractable));
          let imported;
          try {
            imported = await ops.op_crypto_import_jwk_async(isPrivate ? "private" : "public", jwk);
          } catch (error) {
            throw subtleOpError(error, "DataError");
          }
          const der = wrapBytes(imported.der);
          const kind = isEd25519 ? "ed25519" : "x25519";
          if (isPrivate) {
            return new CryptoKey({
              type: "private",
              extractable: Boolean(extractable),
              algorithm: { name: expectedCurve },
              usages: validUsages,
              _kind: kind,
              _pkcs8: der,
              _key: der,
            });
          }
          return new CryptoKey({
            type: "public",
            extractable: Boolean(extractable),
            algorithm: { name: expectedCurve },
            usages: validUsages,
            _kind: kind,
            _key: spkiToRing(der),
            _spki: der,
          });
        }

        const isEc = jwk.kty === "EC" && (jwk.crv === "P-256" || jwk.crv === "P-384");
        if (jwk.kty !== "RSA" && !isEc) {
          throw subtleNotSupported(`subtle.importKey does not support JWK kty '${jwk.kty ?? ""}'`);
        }
        let imported;
        try {
          imported = await ops.op_crypto_import_jwk_async(isPrivate ? "private" : "public", jwk);
        } catch (error) {
          throw subtleOpError(error, "DataError");
        }
        const der = wrapBytes(imported.der);
        const kind = isEc ? (jwk.crv === "P-384" ? "ec384" : "ec") : "rsa";
        const algorithm_ = {
          name: isEc ? "ECDSA" : (rawName === "RSA-PSS" ? "RSA-PSS" : "RSASSA-PKCS1-v1_5"),
          hash: { name: hashName },
        };
        if (isEc) algorithm_.namedCurve = kind === "ec384" ? "P-384" : "P-256";
        else algorithm_.modulusLength = imported.modulusLength;
        if (isPrivate) {
          return new CryptoKey({
            type: "private",
            extractable: Boolean(extractable),
            algorithm: algorithm_,
            usages: Array.from(usages ?? []),
            _kind: kind,
            _pkcs8: der,
            _key: der,
            _jwk: jwk,
          });
        }
        return new CryptoKey({
          type: "public",
          extractable: Boolean(extractable),
          algorithm: algorithm_,
          usages: Array.from(usages ?? []),
          _kind: kind,
          _key: spkiToRing(der),
          _spki: der,
          _jwk: jwk,
        });
      }

      throw subtleNotSupported(`subtle.importKey does not support format '${format}'`);
    },

    async generateKey(algorithm, extractable, usages) {
      const name = subtleAlgorithmName(algorithm);
      const normalized = normalizeAlgorithm(name);
      if (normalized === "ed25519" || normalized === "x25519") {
        const isEd = normalized === "ed25519";
        const algoName = isEd ? "Ed25519" : "X25519";
        const allowed = isEd ? ["sign", "verify"] : ["deriveKey", "deriveBits"];
        const validUsages = normalizeKeyUsages(usages, allowed);
        const publicUsages = isEd ? validUsages.filter((u) => u === "verify") : [];
        const privateUsages = isEd
          ? validUsages.filter((u) => u === "sign")
          : validUsages.filter((u) => u === "deriveKey" || u === "deriveBits");
        if (privateUsages.length === 0) {
          throw subtleSyntaxError("Usages cannot be empty when creating a key");
        }
        let pair;
        try {
          pair = await ops.op_crypto_generate_key_pair_async({ type: normalized });
        } catch (error) {
          throw subtleOpError(error, "OperationError");
        }
        const spki = wrapBytes(pair.publicKey.der);
        const pkcs8 = wrapBytes(pair.privateKey.der);
        return {
          publicKey: new CryptoKey({
            type: "public",
            extractable: true,
            algorithm: { name: algoName },
            usages: publicUsages,
            _kind: normalized,
            _key: spkiToRing(spki),
            _spki: spki,
          }),
          privateKey: new CryptoKey({
            type: "private",
            extractable: Boolean(extractable),
            algorithm: { name: algoName },
            usages: privateUsages,
            _kind: normalized,
            _pkcs8: pkcs8,
            _key: pkcs8,
          }),
        };
      }
      if (normalized === "aesgcm" || normalized === "aescbc") {
        const length = algorithm?.length ?? 256;
        if (![128, 192, 256].includes(length)) {
          throw subtleOperationError(`Invalid AES key length: ${length}`);
        }
        return new CryptoKey({
          type: "secret",
          extractable: Boolean(extractable),
          algorithm: { name, length },
          usages: Array.from(usages ?? []),
          _kind: "aes",
          _key: wrapBytes(await ops.op_crypto_random_async(length / 8)),
        });
      }
      if (normalized === "hmac") {
        const length = algorithm?.length ?? 256;
        const key = wrapBytes(await ops.op_crypto_random_async(Math.ceil(length / 8)));
        return new CryptoKey({
          type: "secret",
          extractable: Boolean(extractable),
          algorithm: {
            name: "HMAC",
            length,
            hash: { name: typeof algorithm === "string" ? "SHA-256" : hashNameOf(algorithm) },
          },
          usages: Array.from(usages ?? []),
          _key: key,
        });
      }
      throw subtleNotSupported(`Unrecognized algorithm name: ${name}`);
    },

    async exportKey(format, key) {
      if (!key?.extractable) {
        throw subtleInvalidAccess("key is not extractable");
      }
      if (format === "raw") {
        if (key.type === "secret") {
          return key._key.buffer.slice(key._key.byteOffset, key._key.byteOffset + key._key.byteLength);
        }
        if (key.type === "public" && (key._kind === "ed25519" || key._kind === "x25519")) {
          return key._key.buffer.slice(key._key.byteOffset, key._key.byteOffset + key._key.byteLength);
        }
        throw subtleInvalidAccess(`Cannot export ${key.type} key in raw format`);
      }
      if (format === "pkcs8") {
        if (key.type !== "private" || !key._pkcs8) {
          throw subtleInvalidAccess("Cannot export key in pkcs8 format");
        }
        return key._pkcs8.buffer.slice(key._pkcs8.byteOffset, key._pkcs8.byteOffset + key._pkcs8.byteLength);
      }
      if (format === "spki") {
        if (key.type !== "public" || !key._spki) {
          throw subtleInvalidAccess("Cannot export key in spki format");
        }
        return key._spki.buffer.slice(key._spki.byteOffset, key._spki.byteOffset + key._spki.byteLength);
      }
      if (format === "jwk") {
        const der = key.type === "private" ? key._pkcs8 : key._spki;
        if (der) {
          let exported;
          try {
            exported = ops.op_crypto_export_jwk(key.type, der);
          } catch (error) {
            throw subtleOpError(error, "OperationError");
          }
          const jwk = {
            key_ops: [...key.usages],
            ext: true,
            ...(key._kind === "ed25519" ? { alg: "Ed25519" } : {}),
            ...exported,
          };
          return jwk;
        }
        if (key._jwk) return { ...key._jwk };
        throw subtleNotSupported(`subtle.exportKey does not support jwk for ${key.type} key`);
      }
      throw subtleNotSupported(`subtle.exportKey does not support format '${format}'`);
    },

    async sign(algorithm, key, data) {
      const name = subtleAlgorithmName(algorithm);
      const normalized = normalizeAlgorithm(name);
      if (key.type === "private") {
        if (key._kind === "ed25519") {
          if (normalized !== "ed25519") {
            throw subtleInvalidAccess(`Key algorithm 'Ed25519' does not match '${name}'`);
          }
          if (!key.usages.includes("sign")) {
            throw subtleInvalidAccess("Key does not allow 'sign' usage");
          }
          try {
            const signature = await ops.op_crypto_sign_async("ed25519", key._pkcs8, toBytes(data));
            return asArrayBuffer(signature);
          } catch (error) {
            throw subtleOpError(error, "OperationError");
          }
        }
        const digest = normalizeAlgorithm(hashNameOf(algorithm));
        let op;
        if (key._kind === "rsa") op = `rsa-${digest}`;
        else if (key._kind === "ec384") op = `ecdsa-p384-${digest}`;
        else if (key._kind === "ec") op = `ecdsa-p256-${digest}`;
        else throw subtleInvalidAccess(`Cannot sign with ${key.algorithm?.name ?? "unknown"} key`);
        try {
          const signature = await ops.op_crypto_sign_async(op, key._pkcs8, toBytes(data));
          return asArrayBuffer(signature);
        } catch (error) {
          throw subtleOpError(error, "OperationError");
        }
      }
      if (key.type === "public") {
        throw subtleInvalidAccess(`Cannot sign with a public key (${name})`);
      }
      if (normalized !== "hmac") {
        throw subtleNotSupported(`subtle.sign does not support algorithm '${name}'`);
      }
      try {
        const signature = await ops.op_crypto_hmac_async(
          hmacHash(key, algorithm),
          key._key,
          toBytes(data),
        );
        return asArrayBuffer(signature);
      } catch (error) {
        throw subtleOpError(error, "OperationError");
      }
    },

    async verify(algorithm, key, signature, data) {
      const name = subtleAlgorithmName(algorithm);
      const normalized = normalizeAlgorithm(name);
      if (key.type === "public") {
        if (key._kind === "ed25519") {
          if (normalized !== "ed25519") {
            throw subtleInvalidAccess(`Key algorithm 'Ed25519' does not match '${name}'`);
          }
          if (!key.usages.includes("verify")) {
            throw subtleInvalidAccess("Key does not allow 'verify' usage");
          }
          try {
            return await ops.op_crypto_verify_async(
              "ed25519",
              key._key,
              toBytes(signature),
              toBytes(data),
            );
          } catch (error) {
            throw subtleOpError(error, "OperationError");
          }
        }
        const op = verifyAlgorithm(algorithm, key);
        if (op === undefined) {
          throw subtleNotSupported(`subtle.verify does not support algorithm '${name}'`);
        }
        try {
          return await ops.op_crypto_verify_async(
            op,
            key._key,
            toBytes(signature),
            toBytes(data),
          );
        } catch (error) {
          throw subtleOpError(error, "OperationError");
        }
      }
      if (key.type === "private") {
        throw subtleInvalidAccess(`Cannot verify with a private key (${name})`);
      }
      if (normalized !== "hmac") {
        throw subtleNotSupported(`subtle.verify does not support algorithm '${name}'`);
      }
      const candidate = toBytes(signature).slice();
      let expected;
      try {
        expected = await ops.op_crypto_hmac_async(
          hmacHash(key, algorithm),
          key._key,
          toBytes(data),
        );
      } catch (error) {
        throw subtleOpError(error, "OperationError");
      }
      return candidate.byteLength === expected.byteLength && timingSafeEqual(expected, candidate);
    },

    async deriveBits(algorithm, baseKey, length) {
      const name = subtleAlgorithmName(algorithm);
      const normalized = normalizeAlgorithm(name);
      if (normalized === "x25519") {
        if (!baseKey?.usages?.includes("deriveBits")) {
          throw subtleInvalidAccess("Key does not allow 'deriveBits' usage");
        }
        return deriveX25519Bits(algorithm, baseKey, length);
      }
      throw subtleNotSupported(`subtle.deriveBits does not support algorithm '${name}'`);
    },

    async deriveKey(algorithm, baseKey, derivedKeyType, extractable, keyUsages) {
      const name = subtleAlgorithmName(algorithm);
      const normalized = normalizeAlgorithm(name);
      if (normalized !== "x25519") {
        throw subtleNotSupported(`subtle.deriveKey does not support algorithm '${name}'`);
      }
      if (!baseKey?.usages?.includes("deriveKey")) {
        throw subtleInvalidAccess("Key does not allow 'deriveKey' usage");
      }
      const targetName = normalizeAlgorithm(subtleAlgorithmName(derivedKeyType));
      let bitLength;
      if (targetName === "aesgcm" || targetName === "aescbc") {
        bitLength = derivedKeyType?.length;
        if (![128, 192, 256].includes(bitLength)) {
          throw subtleOperationError(`Invalid derived AES key length: ${bitLength}`);
        }
      } else if (targetName === "hmac") {
        bitLength = derivedKeyType?.length ?? 256;
      } else {
        throw subtleNotSupported(
          `subtle.deriveKey does not support derived algorithm '${subtleAlgorithmName(derivedKeyType)}'`,
        );
      }
      const bits = await deriveX25519Bits(algorithm, baseKey, bitLength);
      return subtle.importKey("raw", bits, derivedKeyType, extractable, keyUsages);
    },

    async encrypt(algorithm, key, data) {
      const name = normalizeAlgorithm(subtleAlgorithmName(algorithm));
      if (key._kind !== "aes") {
        throw subtleNotSupported(`subtle.encrypt does not support algorithm '${subtleAlgorithmName(algorithm)}'`);
      }
      const bits = key._key.length * 8;
      const iv = toBytes(algorithm.iv);
      try {
        if (name === "aesgcm") {
          if ((algorithm.tagLength ?? 128) !== 128) {
            throw subtleNotSupported("subtle.encrypt does not support AES-GCM tagLength != 128");
          }
          const aad = algorithm.additionalData ? toBytes(algorithm.additionalData) : EMPTY_BYTES;
          const out = await ops.op_crypto_cipher_async(
            `aes-${bits}-gcm`, key._key, iv, aad, toBytes(data), 1, 0,
          );
          return asArrayBuffer(out);
        }
        if (name === "aescbc") {
          const out = await ops.op_crypto_cipher_async(
            `aes-${bits}-cbc`, key._key, iv, EMPTY_BYTES, toBytes(data), 1, 1,
          );
          return asArrayBuffer(out);
        }
      } catch (error) {
        throw subtleOpError(error, "OperationError");
      }
      throw subtleNotSupported(`subtle.encrypt does not support algorithm '${subtleAlgorithmName(algorithm)}'`);
    },

    async decrypt(algorithm, key, data) {
      const name = normalizeAlgorithm(subtleAlgorithmName(algorithm));
      if (key._kind !== "aes") {
        throw subtleNotSupported(`subtle.decrypt does not support algorithm '${subtleAlgorithmName(algorithm)}'`);
      }
      const bits = key._key.length * 8;
      const iv = toBytes(algorithm.iv);
      try {
        if (name === "aesgcm") {
          if ((algorithm.tagLength ?? 128) !== 128) {
            throw subtleNotSupported("subtle.decrypt does not support AES-GCM tagLength != 128");
          }
          const aad = algorithm.additionalData ? toBytes(algorithm.additionalData) : EMPTY_BYTES;
          const out = await ops.op_crypto_cipher_async(
            `aes-${bits}-gcm`, key._key, iv, aad, toBytes(data), 0, 0,
          );
          return asArrayBuffer(out);
        }
        if (name === "aescbc") {
          const out = await ops.op_crypto_cipher_async(
            `aes-${bits}-cbc`, key._key, iv, EMPTY_BYTES, toBytes(data), 0, 1,
          );
          return asArrayBuffer(out);
        }
      } catch (error) {
        throw subtleOpError(error, "OperationError");
      }
      throw subtleNotSupported(`subtle.decrypt does not support algorithm '${subtleAlgorithmName(algorithm)}'`);
    },
  };

  const webcrypto = {
    CryptoKey,
    randomUUID,
    getRandomValues(array) {
      randomFillSync(new Uint8Array(array.buffer, array.byteOffset, array.byteLength));
      return array;
    },
    subtle,
  };

  module.exports = {
    CryptoKey,
    Hash,
    Hmac,
    createHash,
    createHmac,
    hash,
    getHashes,
    randomBytes,
    randomFill,
    KeyObject,
    X509Certificate,
    createPrivateKey,
    createPublicKey,
    createSecretKey,
    diffieHellman,
    generateKeyPair,
    generateKeyPairSync,
    getRandomValues: webcrypto.getRandomValues,
    randomFillSync,
    randomInt,
    hkdf,
    hkdfSync,
    randomUUID,
    timingSafeEqual,
    getCurves: () => ["prime256v1", "secp384r1", "secp521r1", "secp256k1"],
    getCiphers: () => CIPHERS.slice(),
    createCipheriv: (algorithm, key, iv, options) => new Cipheriv(algorithm, key, iv, options),
    createDecipheriv: (algorithm, key, iv, options) => new Decipheriv(algorithm, key, iv, options),
    Sign,
    Verify,
    createSign: (algorithm) => new Sign(algorithm),
    createVerify: (algorithm) => new Verify(algorithm),
    sign,
    verify,
    privateEncrypt,
    publicDecrypt,
    publicEncrypt,
    privateDecrypt,
    pbkdf2,
    pbkdf2Sync,
    scrypt,
    scryptSync,
    constants: {
      RSA_PKCS1_PADDING,
      RSA_SSLV23_PADDING: 2,
      RSA_NO_PADDING,
      RSA_PKCS1_OAEP_PADDING,
      RSA_X931_PADDING: 5,
      RSA_PKCS1_PSS_PADDING: 6,
      RSA_PSS_SALTLEN_DIGEST: -1,
      RSA_PSS_SALTLEN_MAX_SIGN: -2,
      RSA_PSS_SALTLEN_AUTO: -2,
    },
    subtle,
    webcrypto,
    getCrypto: () => {
      throw notImplemented("getCrypto");
    },
  };

  Object.defineProperty(
    module.exports,
    "pseudoRandomBytes",
    getRandomBytesAlias("pseudoRandomBytes"),
  );
})();
