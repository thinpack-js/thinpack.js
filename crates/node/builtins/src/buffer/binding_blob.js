(() => {
  // Pure-JS counterpart of Node's src/node_blob.cc BlobFromFilePath and
  // src/dataqueue/queue.cc FdEntry: file parts are stat'd when the blob is
  // opened, then opened and read lazily in chunks, rejecting reads after the
  // file's size or modification time changes.
  const kFileChunkSize = 64 * 1024;

  const toBytes = (part) => {
    if (part instanceof Uint8Array) return part;
    if (ArrayBuffer.isView(part)) {
      return new Uint8Array(part.buffer, part.byteOffset, part.byteLength);
    }
    return new Uint8Array(part);
  };

  let fsModule;
  const lazyFs = () => {
    fsModule ??= require("node:fs");
    return fsModule;
  };

  const toPathString = (path) => {
    if (typeof path === "string") return path;
    const { Buffer } = require("node:buffer");
    return Buffer.from(path.buffer, path.byteOffset, path.byteLength).toString("utf8");
  };

  class FilePart {
    constructor(path, start, length, size, mtimeNs) {
      this.path = path;
      this.start = start;
      this.length = length;
      this.size = size;
      this.mtimeNs = mtimeNs;
    }

    slice(start, end) {
      return new FilePart(
        this.path,
        this.start + start,
        end - start,
        this.size,
        this.mtimeNs,
      );
    }
  }

  const partLength = (part) =>
    part instanceof FilePart ? part.length : part.byteLength;

  const isModified = (stats, part) =>
    stats.size !== part.size || stats.mtimeNs !== part.mtimeNs;

  const readFilePart = async (part, relativeOffset, length) => {
    const ops = globalThis.__thinpack.core.ops;
    const fs = lazyFs();
    const fd = await ops.op_fs_open_async(part.path, 0, 0);
    try {
      if (isModified(fs.fstatSync(fd, { bigint: true }), part)) {
        throw new Error("file modified");
      }
      const chunks = [];
      let read = 0;
      while (read < length) {
        const chunk = await ops.op_fs_read_async(
          fd,
          length - read,
          part.start + relativeOffset + read,
        );
        if (chunk.byteLength === 0) break;
        chunks.push(chunk);
        read += chunk.byteLength;
      }
      if (read !== length || isModified(fs.fstatSync(fd, { bigint: true }), part)) {
        throw new Error("file modified");
      }
      if (chunks.length === 1) return chunks[0];
      const output = new Uint8Array(read);
      let offset = 0;
      for (const chunk of chunks) {
        output.set(chunk, offset);
        offset += chunk.byteLength;
      }
      return output;
    } finally {
      try {
        ops.op_fs_close(fd);
      } catch {
        // Keep the original read error if closing the descriptor fails.
      }
    }
  };

  class BlobData {
    constructor(parts, length) {
      this.parts = parts;
      this.length = length;
    }

    getReader() {
      const parts = this.parts;
      let index = 0;
      let offset = 0;
      let wakeup;
      return {
        pull(callback) {
          while (index < parts.length) {
            const part = parts[index];
            const length = partLength(part);
            if (offset >= length) {
              index += 1;
              offset = 0;
              continue;
            }
            if (part instanceof FilePart) {
              const relativeOffset = offset;
              const chunkLength = Math.min(kFileChunkSize, length - offset);
              offset += chunkLength;
              readFilePart(part, relativeOffset, chunkLength).then(
                (buffer) => callback(1, buffer),
                () => callback(-1),
              );
              return 2;
            }
            const chunk = offset === 0 ? part : part.subarray(offset);
            index += 1;
            offset = 0;
            callback(1, chunk);
            return 1;
          }
          callback(0);
          return 0;
        },
        // Node's Blob::Reader::SetWakeup stores a callback (or clears it with
        // undefined) and Blob::Reader::NotifyPull invokes it only when a pull
        // was blocked on a non-idempotent source. File parts resolve their pull
        // asynchronously through the fs ops and report STATUS_BLOCK until the
        // data arrives; memory parts always answer synchronously.
        setWakeup(callback) {
          if (callback !== undefined && typeof callback !== "function") {
            throw new TypeError(
              "The \"wakeup\" argument must be of type function or undefined",
            );
          }
          wakeup = callback;
        },
      };
    }

    slice(start, end) {
      const parts = [];
      let offset = 0;
      for (const part of this.parts) {
        const length = partLength(part);
        const partEnd = offset + length;
        if (partEnd > start && offset < end) {
          const first = Math.max(start, offset) - offset;
          const last = Math.min(end, partEnd) - offset;
          parts.push(part.slice(first, last));
        }
        offset = partEnd;
        if (offset >= end) break;
      }
      return new BlobData(parts, Math.max(end - start, 0));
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
      joined.set(toBytes(buffer), offset);
      offset += buffer.byteLength;
    }
    return joined.buffer;
  };
  const createBlobFromFilePath = (path) => {
    const pathString = toPathString(path);
    const stats = lazyFs().statSync(path, { bigint: true });
    const length = Number(stats.size);
    const part = new FilePart(pathString, 0, length, stats.size, stats.mtimeNs);
    return [new BlobData([part], length), length];
  };
  const getDataObject = () => undefined;

  module.exports = {
    createBlob,
    createBlobFromFilePath,
    concat,
    getDataObject,
  };
})();
