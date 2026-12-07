(() => {
  const kSep = "\0";

  const toBytes = (part) => {
    if (part instanceof Uint8Array) return part;
    if (ArrayBuffer.isView(part)) {
      return new Uint8Array(part.buffer, part.byteOffset, part.byteLength);
    }
    return new Uint8Array(part);
  };

  class BlobData {
    constructor(parts, length) {
      this.parts = parts;
      this.length = length;
    }

    getReader() {
      const parts = this.parts;
      let index = 0;
      return {
        pull(callback) {
          if (index >= parts.length) {
            callback(0);
            return;
          }
          callback(1, parts[index]);
          index += 1;
        },
        // Node's reader is C++ and can answer STATUS_BLOCK until bytes arrive, so blob.js
        // registers a callback for that case. These parts are already in memory and `pull`
        // always answers synchronously, so the callback is accepted and never invoked.
        setWakeup() {},
      };
    }

    slice(start, end) {
      const sliced = new Uint8Array(end - start);
      let offset = 0;
      for (const part of this.parts) {
        if (offset >= end) break;
        const partEnd = offset + part.length;
        if (partEnd > start) {
          const first = Math.max(start, offset);
          const last = Math.min(end, partEnd);
          sliced.set(part.subarray(first - offset, last - offset), first - start);
        }
        offset = partEnd;
      }
      return new BlobData([sliced], sliced.length);
    }
  }

  const flatten = (source) => {
    if (source instanceof BlobData) {
      return source.parts;
    }
    return [toBytes(source)];
  };

  const createBlob = (sources, length) => {
    const parts = [];
    for (const source of sources) {
      for (const part of flatten(source)) {
        parts.push(part);
      }
    }
    return new BlobData(parts, length);
  };
  const concat = (buffers) => {
    let total = 0;
    for (const buffer of buffers) total += buffer.byteLength;
    const joined = new Uint8Array(total);
    let offset = 0;
    for (const buffer of buffers) {
      joined.set(new Uint8Array(buffer.buffer ?? buffer, buffer.byteOffset ?? 0, buffer.byteLength ?? buffer.length), offset);
      offset += buffer.byteLength;
    }
    return joined.buffer;
  };
  const createBlobFromFilePath = () => undefined;
  const getDataObject = () => undefined;

  module.exports = {
    createBlob,
    createBlobFromFilePath,
    concat,
    getDataObject,
  };
})();
