(() => {
  const { Buffer } = require("node:buffer");
  const { codes } = require("node:thinpack/internal/errors");

  const binding = require("node:thinpack/internal/binding/fs");

  const isSharedBuffer = (buffer) =>
    typeof SharedArrayBuffer === "function" && buffer instanceof SharedArrayBuffer;

  const toPath = (value) => {
    if (typeof value === "string") return value;
    if (value instanceof Uint8Array) {
      return isSharedBuffer(value.buffer) ? value.slice() : value;
    }
    const view = new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    return isSharedBuffer(view.buffer) ? view.slice() : view;
  };

  class DirHandle {
    #names;
    #types;
    #index = 0;
    #closed = false;

    constructor([names, types]) {
      this.#names = names;
      this.#types = types;
    }

    read(encoding, bufferSize, req) {
      if (this.#closed) throw new codes.ERR_DIR_CLOSED();
      const result = [];
      const end = Math.min(this.#index + bufferSize, this.#names.length);
      while (this.#index < end) {
        const name = this.#names[this.#index];
        const type = this.#types[this.#index++];
        result.push(
          encoding === "buffer" ? Buffer.from(name) : name.toString(encoding || "utf8"),
          type,
        );
      }
      const value = result.length === 0 ? null : result;
      if (req === undefined) return value;
      queueMicrotask(() => req.oncomplete(null, value));
      return undefined;
    }

    close(req) {
      if (this.#closed) {
        const error = new codes.ERR_DIR_CLOSED();
        if (req === undefined) throw error;
        queueMicrotask(() => req.oncomplete(error));
        return;
      }
      this.#closed = true;
      this.#names = [];
      this.#types = [];
      if (req !== undefined) queueMicrotask(() => req.oncomplete(null));
    }
  }

  module.exports = {
    opendirSync(path) {
      return new DirHandle(binding.readdir(toPath(path), "buffer", true));
    },

    opendir(path, encoding, req) {
      if (req === undefined) return module.exports.opendirSync(path);
      binding.readdir(toPath(path), "buffer", true, binding.kUsePromises).then(
        (entries) => req.oncomplete(null, new DirHandle(entries)),
        (error) => req.oncomplete(error),
      );
      return undefined;
    },
  };
})();
