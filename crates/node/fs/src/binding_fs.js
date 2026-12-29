(() => {
  const { ops } = globalThis.__thinpack.core;
  const { Buffer } = require("node:buffer");
  const { UVException, codes } = require("node:thinpack/internal/errors");
  const { setTimeout } = require("node:timers");

  const {
    op_binding_utf8_decode,
    op_fs_access,
    op_fs_access_async,
    op_fs_chmod,
    op_fs_chmod_async,
    op_fs_chown,
    op_fs_chown_async,
    op_fs_close,
    op_fs_close_async,
    op_fs_copy_file,
    op_fs_copy_file_async,
    op_fs_exists,
    op_fs_is_virtual_path,
    op_fs_fchmod,
    op_fs_fchmod_async,
    op_fs_fchown,
    op_fs_fchown_async,
    op_fs_fdatasync,
    op_fs_fdatasync_async,
    op_fs_fstat,
    op_fs_fstat_async,
    op_fs_fsync,
    op_fs_fsync_async,
    op_fs_ftruncate,
    op_fs_ftruncate_async,
    op_fs_futimes,
    op_fs_futimes_async,
    op_fs_lchown,
    op_fs_lchown_async,
    op_fs_link,
    op_fs_link_async,
    op_fs_lstat,
    op_fs_lstat_async,
    op_fs_lutimes,
    op_fs_lutimes_async,
    op_fs_mkdir,
    op_fs_mkdir_async,
    op_fs_mkdtemp,
    op_fs_mkdtemp_async,
    op_fs_open,
    op_fs_open_async,
    op_fs_read,
    op_fs_read_all_utf8,
    op_fs_read_async,
    op_fs_read_fd_async,
    op_fs_read_file_async,
    op_fs_read_file_utf8,
    op_fs_readdir,
    op_fs_readdir_async,
    op_fs_readlink,
    op_fs_readlink_async,
    op_fs_readv,
    op_fs_realpath,
    op_fs_realpath_async,
    op_fs_rename,
    op_fs_rename_async,
    op_fs_rmdir,
    op_fs_rmdir_async,
    op_fs_stat,
    op_fs_stat_async,
    op_fs_statfs,
    op_fs_statfs_async,
    op_fs_symlink,
    op_fs_symlink_async,
    op_fs_unlink,
    op_fs_unlink_async,
    op_fs_utimes,
    op_fs_utimes_async,
    op_fs_write,
    op_fs_write_all_utf8,
    op_fs_write_async,
    op_fs_write_file_async,
    op_fs_writev,
    op_fs_writev_async,
  } = ops;

  const kSep = "\0";
  const ENOENT = -2;
  const ENOTDIR = -20;
  const WIN_ENOENT = -4058;
  const WIN_ENOTDIR = -4052;

  const notImplemented = (api) => new codes.ERR_NOT_IMPLEMENTED(api);
  const kUsePromises = Symbol("kUsePromises");
  // Node's rm retries (src/node_file.cc RmSync and lib/internal/fs/rimraf.js)
  // loop on these transient failures with an escalating retryDelay.
  const rmRetryCodes = new Set(["EBUSY", "EMFILE", "ENFILE", "ENOTEMPTY", "EPERM"]);
  let rmWaitArray = null;
  class FsError extends Error {
    constructor(message) {
      super(message);
      this.name = "FsError";
    }
  }
  globalThis.__thinpack.core.registerErrorClass("FsError", FsError);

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

  const bytes = (buffer) => {
    const view = buffer instanceof Uint8Array
      ? buffer
      : new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
    return isSharedBuffer(view.buffer) ? view.slice() : view;
  };

  const sliceBuffer = (buffer, offset, length) => {
    if (buffer instanceof Uint8Array) {
      return offset === 0 && length === buffer.byteLength
        ? buffer
        : buffer.subarray(offset, offset + length);
    }
    return new Uint8Array(buffer.buffer, buffer.byteOffset + offset, length);
  };

  const position = (value) => (value === null || value === undefined ? -1 : value);

  const uvError = (error, syscall, path, dest) =>
    error?.name === "FsError"
      ? new UVException({ errno: Number(error.message), syscall, path, dest })
      : error;

  const finishAsync = (req, promise, syscall, path, dest) => {
    const settled = promise.catch((error) => {
      throw uvError(error, syscall, path, dest);
    });
    if (req === kUsePromises) return settled;
    settled.then(
      (value) => req.oncomplete(null, value),
      (error) => req.oncomplete(error),
    );
    return undefined;
  };

  const finishTransformed = (req, promise, syscall, path, dest, transform) => {
    const settled = promise.then(transform, (error) => {
      throw uvError(error, syscall, path, dest);
    });
    if (req === kUsePromises) return settled;
    settled.then(
      (value) => req.oncomplete(null, value),
      (error) => req.oncomplete(error),
    );
    return undefined;
  };

  const sleepSync = (ms) => {
    if (ms <= 0) return;
    rmWaitArray ??= new Int32Array(new SharedArrayBuffer(4));
    Atomics.wait(rmWaitArray, 0, 0, ms);
  };

  const sleep = (ms) =>
    ms > 0 ? new Promise((resolve) => setTimeout(resolve, ms)) : Promise.resolve();

  const rmRetryable = (error) => rmRetryCodes.has(error?.code);

  const rmSyncWithRetries = (path, maxRetries, recursive, retryDelay) => {
    let retries = 0;
    const target = toPath(path);
    const rec = Boolean(recursive);
    for (;;) {
      try {
        return ops.op_fs_rm(target, rec);
      } catch (error) {
        const mapped = uvError(error, "rm", path);
        if (mapped?.code === "ENOENT") return;
        if (!rmRetryable(mapped) || retries >= maxRetries) throw mapped;
        retries += 1;
        sleepSync(retries * retryDelay);
      }
    }
  };

  const rmAsyncWithRetries = async (path, maxRetries, recursive, retryDelay) => {
    let retries = 0;
    const target = toPath(path);
    const rec = Boolean(recursive);
    for (;;) {
      try {
        return await ops.op_fs_rm_async(target, rec);
      } catch (error) {
        const mapped = uvError(error, "rm", path);
        if (mapped?.code === "ENOENT") return;
        if (!rmRetryable(mapped) || retries >= maxRetries) throw mapped;
        retries += 1;
        await sleep(retries * retryDelay);
      }
    }
  };

  const encodePath = (rawBytes, encoding) => {
    if (encoding === "buffer") return Buffer.from(rawBytes);
    if (!encoding || encoding === "utf8" || encoding === "utf-8") {
      return rawBytes.byteLength === 0 ? "" : op_binding_utf8_decode(rawBytes, false);
    }
    return Buffer.from(rawBytes).toString(encoding);
  };

  const decodeStatfs = (raw, bigint) => {
    const fields = raw.split(kSep);
    return fields.map((value) => (bigint ? BigInt(value) : Number(value)));
  };

  const STAT_FIELD_COUNT = 18;
  const STAT_VALUES = new Float64Array(STAT_FIELD_COUNT);
  const STAT_VALUES_BIGINT = new BigInt64Array(STAT_FIELD_COUNT);

  const wrapStats = (raw, bigint) =>
    bigint
      ? new BigInt64Array(raw.buffer, raw.byteOffset, STAT_FIELD_COUNT)
      : new Float64Array(raw.buffer, raw.byteOffset, STAT_FIELD_COUNT);

  const isNoEntry = (error) =>
    error.errno === ENOENT ||
    error.errno === ENOTDIR ||
    error.errno === WIN_ENOENT ||
    error.errno === WIN_ENOTDIR;

  const decodeDirectory = (rawBytes, encoding, withFileTypes) => {
    const names = [];
    const types = withFileTypes ? [] : null;
    let offset = 0;
    const length = rawBytes.byteLength;
    while (offset < length) {
      const nul = rawBytes.indexOf(0, offset);
      const end = nul === -1 ? length : nul;
      names.push(encodePath(rawBytes.subarray(offset, end), encoding));
      if (withFileTypes) {
        types.push(rawBytes[end + 1]);
        offset = end + 2;
      } else {
        offset = end + 1;
      }
    }
    return withFileTypes ? [names, types] : names;
  };

  const readDirectory = (path, encoding, withFileTypes) => {
    try {
      return decodeDirectory(
        op_fs_readdir(toPath(path), Boolean(withFileTypes)),
        encoding,
        withFileTypes,
      );
    } catch (error) {
      throw uvError(error, "scandir", path);
    }
  };

  const readDirectoryAsync = async (path, encoding, withFileTypes) => {
    try {
      return decodeDirectory(
        await op_fs_readdir_async(toPath(path), Boolean(withFileTypes)),
        encoding,
        withFileTypes,
      );
    } catch (error) {
      throw uvError(error, "scandir", path);
    }
  };

  const writeAll = async (fd, data) => {
    const buffer = bytes(data);
    let offset = 0;
    while (offset < buffer.length) {
      const slice = offset === 0 ? buffer : buffer.subarray(offset);
      offset += await op_fs_write_async(fd, slice, -1);
    }
  };

  class ReadFileJob {
    constructor(path, flags) {
      this.flags = flags;
    }

    run(path) {
      const request = typeof path === "number"
        ? op_fs_read_fd_async(path)
        : op_fs_read_file_async(toPath(path), this.flags);
      request.then(
        (buffer) => this.ondone(
          null,
          Buffer.from(buffer.buffer, buffer.byteOffset, buffer.byteLength),
          -1,
        ),
        (error) => this.ondone(uvError(error, "read", path)),
      );
      return undefined;
    }
  }

  class WriteFileJob {
    constructor(path, flags, mode, data) {
      this.flags = flags;
      this.mode = mode;
      this.data = data;
    }

    run(path) {
      const request = typeof path === "number"
        ? writeAll(path, this.data)
        : op_fs_write_file_async(toPath(path), this.flags, this.mode, bytes(this.data));
      request.then(
        () => this.ondone(null),
        (error) => this.ondone(uvError(error, "write", path)),
      );
      return undefined;
    }
  }

  class FileHandle {
    constructor(fd) {
      this.fd = fd;
    }

    getAsyncId() {
      return -1;
    }

    close() {
      return op_fs_close_async(this.fd).catch((error) => {
        throw uvError(error, "close");
      });
    }

    closeSync() {
      try {
        op_fs_close(this.fd);
      } catch (error) {
        throw uvError(error, "close");
      }
    }

    ref() {}

    unref() {}
  }

  class FSReqCallback {}

  const readInto = async (fd, view, pos) => {
    const output = await op_fs_read_async(fd, view.length, pos);
    view.set(output);
    return output.length;
  };

  const readBuffersAsync = async (fd, buffers, pos) => {
    if (buffers.length === 0) return 0;
    let total = 0;
    for (let index = 0; index < buffers.length; index += 1) {
      total += buffers[index].byteLength;
    }
    const output = await op_fs_read_async(fd, total, pos);
    const length = output.length;
    let offset = 0;
    for (let index = 0; index < buffers.length && offset < length; index += 1) {
      const view = bytes(buffers[index]);
      const take = Math.min(view.length, length - offset);
      if (take > 0) {
        view.set(
          offset === 0 && take === length
            ? output
            : output.subarray(offset, offset + take),
        );
        offset += take;
      }
    }
    return length;
  };

  const statImpl = (req, syscall, syncOp, asyncOp, path, bigint, throwIfNoEntry) => {
    const useBigInt = Boolean(bigint);
    if (req === undefined) {
      const out = useBigInt ? STAT_VALUES_BIGINT : STAT_VALUES;
      try {
        syncOp(toPath(path), useBigInt, out);
        return out;
      } catch (error) {
        const mapped = uvError(error, syscall, path);
        if (throwIfNoEntry === false && isNoEntry(mapped)) return undefined;
        throw mapped;
      }
    }
    const result = asyncOp(toPath(path), useBigInt).then(
      (output) => wrapStats(output, useBigInt),
      (error) => {
        const mapped = uvError(error, syscall, path);
        if (throwIfNoEntry === false && isNoEntry(mapped)) return undefined;
        throw mapped;
      },
    );
    if (req === kUsePromises) return result;
    result.then(
      (value) => req.oncomplete(null, value),
      (error) => req.oncomplete(error),
    );
    return undefined;
  };

  const kSlashBuf = Buffer.from("/");

  const joinPath = (base, segment) => {
    if (typeof base === "string" && typeof segment === "string") {
      return base + "/" + segment;
    }
    const left = typeof base === "string" ? Buffer.from(base) : base;
    const right = typeof segment === "string" ? Buffer.from(segment) : segment;
    return Buffer.concat([left, kSlashBuf, right]);
  };

  function* walkDirectory(path, encoding, withFileTypes) {
    const names = [];
    const types = [];
    const counts = [];
    const dirs = [];
    const queue = [[toPath(path), null]];
    for (let index = 0; index < queue.length; index += 1) {
      const [directory, prefix] = queue[index];
      const [entries, entryTypes] = yield directory;
      let count = 0;
      for (let entry = 0; entry < entries.length; entry += 1) {
        const rawName = entries[entry];
        const rawRelative = prefix === null
          ? rawName
          : Buffer.concat([prefix, kSlashBuf, rawName]);
        names.push(encodePath(withFileTypes ? rawName : rawRelative, encoding));
        types.push(entryTypes[entry]);
        count += 1;
        if (entryTypes[entry] === 2) {
          const child = joinPath(directory, rawName);
          queue.push([child, rawRelative]);
        }
      }
      counts.push(count);
      dirs.push(prefix === null ? "" : encodePath(prefix, encoding));
    }

    return withFileTypes ? { 0: names, 1: types, 2: counts, 3: dirs } : names;
  }

  module.exports = {
    kUsePromises,
    FileHandle,
    ReadFileJob,
    WriteFileJob,
    FSReqCallback,

    access(path, mode_, req) {
      const target = toPath(path);
      if (req === undefined) {
        try {
          return op_fs_access(target, mode_);
        } catch (error) {
          throw uvError(error, "access", path);
        }
      }
      return finishAsync(req, op_fs_access_async(target, mode_), "access", path);
    },

    existsSync(path) {
      return op_fs_exists(toPath(path));
    },

    isVirtualPath(path) {
      return op_fs_is_virtual_path(toPath(path));
    },

    open(path, flags, mode_, req) {
      const target = toPath(path);
      if (req === undefined) {
        try {
          return op_fs_open(target, flags, mode_);
        } catch (error) {
          throw uvError(error, "open", path);
        }
      }
      return finishAsync(req, op_fs_open_async(target, flags, mode_), "open", path);
    },

    openFileHandle(path, flags, mode_, req) {
      if (req !== kUsePromises) {
        throw notImplemented("fs.open (asynchronous callback)");
      }
      return module.exports.open(path, flags, mode_, req).then((fd) => new FileHandle(fd));
    },

    close(fd, req) {
      if (req === undefined) {
        try {
          return op_fs_close(fd);
        } catch (error) {
          throw uvError(error, "close");
        }
      }
      return finishAsync(req, op_fs_close_async(fd), "close");
    },

    read(fd, buffer, offset, length, position_, req) {
      const view = sliceBuffer(buffer, offset, length);
      const pos = position(position_);
      if (req === undefined) {
        try {
          return op_fs_read(fd, view, pos);
        } catch (error) {
          throw uvError(error, "read");
        }
      }
      return finishAsync(req, readInto(fd, view, pos), "read");
    },

    readFileUtf8(pathOrFd, flags) {
      if (typeof pathOrFd === "number") {
        try {
          return op_fs_read_all_utf8(pathOrFd);
        } catch (error) {
          throw uvError(error, "read");
        }
      }
      try {
        return op_fs_read_file_utf8(toPath(pathOrFd), flags);
      } catch (error) {
        if (error.name !== "FsError" && error.name !== "FsReadError") throw error;
        const syscall = error.name === "FsReadError" ? "read" : "open";
        throw new UVException({
          errno: Number(error.message),
          syscall,
          path: syscall === "open" ? pathOrFd : undefined,
        });
      }
    },

    write(fd, buffer, offset, length, position_, req) {
      const view = sliceBuffer(buffer, offset, length);
      const pos = position(position_);
      if (req === undefined) {
        try {
          return op_fs_write(fd, view, pos);
        } catch (error) {
          throw uvError(error, "write");
        }
      }
      return finishAsync(req, op_fs_write_async(fd, view, pos), "write");
    },

    writeBuffer(fd, buffer, offset, length, position_, req) {
      return module.exports.write(fd, buffer, offset, length, position_, req);
    },

    writeString(fd, value, position_, encoding, req) {
      const data = Buffer.from(value, Buffer.isEncoding(encoding) ? encoding : "utf8");
      const pos = position(position_);
      if (req === undefined) {
        try {
          return op_fs_write(fd, data, pos);
        } catch (error) {
          throw uvError(error, "write");
        }
      }
      return finishAsync(req, op_fs_write_async(fd, data, pos), "write");
    },

    writeFileUtf8(pathOrFd, data, flags, mode_) {
      if (typeof pathOrFd === "number") {
        try {
          return op_fs_write_all_utf8(pathOrFd, data);
        } catch (error) {
          throw uvError(error, "write");
        }
      }
      let fd;
      try {
        fd = op_fs_open(toPath(pathOrFd), flags, mode_);
      } catch (error) {
        throw uvError(error, "open", pathOrFd);
      }
      try {
        try {
          op_fs_write_all_utf8(fd, data);
        } catch (error) {
          throw uvError(error, "write");
        }
      } finally {
        try {
          op_fs_close(fd);
        } catch {
        }
      }
    },

    fsync(fd, req) {
      if (req === undefined) {
        try {
          return op_fs_fsync(fd);
        } catch (error) {
          throw uvError(error, "fsync");
        }
      }
      return finishAsync(req, op_fs_fsync_async(fd), "fsync");
    },

    fdatasync(fd, req) {
      if (req === undefined) {
        try {
          return op_fs_fdatasync(fd);
        } catch (error) {
          throw uvError(error, "fdatasync");
        }
      }
      return finishAsync(req, op_fs_fdatasync_async(fd), "fdatasync");
    },

    ftruncate(fd, length, req) {
      if (req === undefined) {
        try {
          return op_fs_ftruncate(fd, length);
        } catch (error) {
          throw uvError(error, "ftruncate");
        }
      }
      return finishAsync(req, op_fs_ftruncate_async(fd, length), "ftruncate");
    },

    fstat(fd, bigint, req) {
      const useBigInt = Boolean(bigint);
      if (req === undefined) {
        const out = useBigInt ? STAT_VALUES_BIGINT : STAT_VALUES;
        try {
          op_fs_fstat(fd, useBigInt, out);
          return out;
        } catch (error) {
          throw uvError(error, "fstat");
        }
      }
      return finishTransformed(
        req,
        op_fs_fstat_async(fd, useBigInt),
        "fstat",
        undefined,
        undefined,
        (output) => wrapStats(output, useBigInt),
      );
    },

    stat(path, bigint, req, throwIfNoEntry) {
      return statImpl(req, "stat", op_fs_stat, op_fs_stat_async, path, bigint, throwIfNoEntry);
    },

    lstat(path, bigint, req, throwIfNoEntry) {
      return statImpl(req, "lstat", op_fs_lstat, op_fs_lstat_async, path, bigint, throwIfNoEntry);
    },

    readdir(path, encoding, withFileTypes, req) {
      if (req === undefined) return readDirectory(path, encoding, withFileTypes);
      const result = readDirectoryAsync(path, encoding, withFileTypes);
      if (req === kUsePromises) return result;
      result.then(
        (value) => req.oncomplete(null, value),
        (error) => req.oncomplete(error),
      );
      return undefined;
    },

    mkdir(path, mode_, recursive, req) {
      const target = toPath(path);
      const rec = Boolean(recursive);
      const formatCreated = (created) => {
        if (created === "") return undefined;
        return process.platform === "win32"
          ? require("node:path").toNamespacedPath(created)
          : created;
      };
      if (req === undefined) {
        try {
          return formatCreated(op_fs_mkdir(target, mode_, rec));
        } catch (error) {
          throw uvError(error, "mkdir", path);
        }
      }
      return finishTransformed(
        req,
        op_fs_mkdir_async(target, mode_, rec),
        "mkdir",
        path,
        undefined,
        formatCreated,
      );
    },

    rmdir(path, req) {
      const target = toPath(path);
      if (req === undefined) {
        try {
          return op_fs_rmdir(target);
        } catch (error) {
          throw uvError(error, "rmdir", path);
        }
      }
      return finishAsync(req, op_fs_rmdir_async(target), "rmdir", path);
    },

    rm(path, maxRetries, recursive, retryDelay, req) {
      if (req === undefined) {
        return rmSyncWithRetries(path, maxRetries ?? 0, recursive, retryDelay ?? 100);
      }
      const result = rmAsyncWithRetries(
        path, maxRetries ?? 0, recursive, retryDelay ?? 100);
      if (req === kUsePromises) return result;
      result.then(() => req.oncomplete(null), req.oncomplete);
      return undefined;
    },

    rmSync(path, maxRetries, recursive, retryDelay) {
      return rmSyncWithRetries(
        path, maxRetries ?? 0, recursive, retryDelay ?? 100);
    },

    unlink(path, req) {
      const target = toPath(path);
      if (req === undefined) {
        try {
          return op_fs_unlink(target);
        } catch (error) {
          throw uvError(error, "unlink", path);
        }
      }
      return finishAsync(req, op_fs_unlink_async(target), "unlink", path);
    },

    rename(oldPath, newPath, req) {
      const src = toPath(oldPath);
      const dst = toPath(newPath);
      if (req === undefined) {
        try {
          return op_fs_rename(src, dst);
        } catch (error) {
          throw uvError(error, "rename", oldPath, newPath);
        }
      }
      return finishAsync(req, op_fs_rename_async(src, dst), "rename", oldPath, newPath);
    },

    copyFile(source, destination, mode_, req) {
      const src = toPath(source);
      const dst = toPath(destination);
      const flags = mode_ ?? 0;
      if (req === undefined) {
        try {
          return op_fs_copy_file(src, dst, flags);
        } catch (error) {
          throw uvError(error, "copyfile", source, destination);
        }
      }
      return finishAsync(
        req,
        op_fs_copy_file_async(src, dst, flags),
        "copyfile",
        source,
        destination,
      );
    },

    chmod(path, mode_, req) {
      const target = toPath(path);
      if (req === undefined) {
        try {
          return op_fs_chmod(target, mode_);
        } catch (error) {
          throw uvError(error, "chmod", path);
        }
      }
      return finishAsync(req, op_fs_chmod_async(target, mode_), "chmod", path);
    },

    utimes(path, atime, mtime, req) {
      const target = toPath(path);
      if (req === undefined) {
        try {
          return op_fs_utimes(target, atime, mtime);
        } catch (error) {
          throw uvError(error, "utime", path);
        }
      }
      return finishAsync(req, op_fs_utimes_async(target, atime, mtime), "utime", path);
    },

    readlink(path, encoding, req) {
      const target = toPath(path);
      if (req === undefined) {
        try {
          return encodePath(op_fs_readlink(target), encoding);
        } catch (error) {
          throw uvError(error, "readlink", path);
        }
      }
      return finishTransformed(
        req,
        op_fs_readlink_async(target),
        "readlink",
        path,
        undefined,
        (value) => encodePath(value, encoding),
      );
    },

    symlink(target, path, flags, req) {
      const src = toPath(target);
      const dst = toPath(path);
      const typeFlags = flags | 0;
      if (req === undefined) {
        try {
          return op_fs_symlink(src, dst, typeFlags);
        } catch (error) {
          throw uvError(error, "symlink", target, path);
        }
      }
      return finishAsync(
        req,
        op_fs_symlink_async(src, dst, typeFlags),
        "symlink",
        target,
        path,
      );
    },

    mkdtemp(prefix, encoding, req) {
      const target = toPath(prefix);
      if (req === undefined) {
        try {
          return encodePath(op_fs_mkdtemp(target), encoding);
        } catch (error) {
          throw uvError(error, "mkdtemp", prefix);
        }
      }
      return finishTransformed(
        req,
        op_fs_mkdtemp_async(target),
        "mkdtemp",
        prefix,
        undefined,
        (value) => encodePath(value, encoding),
      );
    },

    realpath(path, encoding, req) {
      const target = toPath(path);
      if (req === undefined) {
        try {
          return encodePath(op_fs_realpath(target), encoding);
        } catch (error) {
          throw uvError(error, "realpath", path);
        }
      }
      return finishTransformed(
        req,
        op_fs_realpath_async(target),
        "realpath",
        path,
        undefined,
        (value) => encodePath(value, encoding),
      );
    },

    cpSyncCheckPaths(src, dest, dereference, recursive) {
      const fs = require("node:fs");
      const path = require("node:path");
      const srcStat = dereference ? fs.statSync(src) : fs.lstatSync(src);
      let destStat;
      try {
        destStat = dereference ? fs.statSync(dest) : fs.lstatSync(dest);
      } catch (error) {
        if (error.code !== "ENOENT") throw error;
      }

      const srcPath = path.resolve(src);
      const destPath = path.resolve(dest);
      const srcIsDir = srcStat.isDirectory() || (dereference && srcStat.isSymbolicLink());
      const sameFile = (left, right) =>
        left !== undefined &&
        Boolean(left.dev && left.ino && right.dev === left.dev && right.ino === left.ino);

      if (destStat !== undefined) {
        if (sameFile(srcStat, destStat)) {
          throw new codes.ERR_FS_CP_EINVAL(`src and dest cannot be the same ${destPath}`);
        }
        if (srcIsDir && !destStat.isDirectory()) {
          throw new codes.ERR_FS_CP_DIR_TO_NON_DIR(
            `Cannot overwrite non-directory ${destPath} with directory ${srcPath}`);
        }
        if (!srcIsDir && destStat.isDirectory()) {
          throw new codes.ERR_FS_CP_NON_DIR_TO_DIR(
            `Cannot overwrite directory ${destPath} with non-directory ${srcPath}`);
        }
      }

      if (srcIsDir && destPath.startsWith(srcPath + path.sep)) {
        throw new codes.ERR_FS_CP_EINVAL(
          `Cannot copy ${srcPath}${path.sep} to a subdirectory of self ${destPath}`);
      }

      if (srcIsDir && !recursive) {
        throw new codes.ERR_FS_EISDIR(
          `Recursive option not enabled, cannot copy a directory: ${srcPath}${path.sep}`);
      }

      if (srcStat.isSocket()) {
        throw new codes.ERR_FS_CP_SOCKET(`Cannot copy a socket file: ${destPath}`);
      }
      if (srcStat.isFIFO()) {
        throw new codes.ERR_FS_CP_FIFO_PIPE(`Cannot copy a FIFO pipe: ${destPath}`);
      }
      if (!srcStat.isFile() && !srcStat.isDirectory() && !srcStat.isSymbolicLink() &&
          !srcStat.isCharacterDevice() && !srcStat.isBlockDevice()) {
        throw new codes.ERR_FS_CP_UNKNOWN(`Cannot copy an unknown file type: ${destPath}`);
      }

      const parent = path.dirname(destPath);
      if (!fs.existsSync(parent)) fs.mkdirSync(parent, { recursive: true });
    },

    cpSyncCopyDir(src, dest, force, dereference, errorOnExist, verbatimSymlinks,
                  preserveTimestamps) {
      require("node:fs").cpSync(src, dest, {
        recursive: true,
        force,
        dereference,
        errorOnExist,
        verbatimSymlinks,
        preserveTimestamps,
        filter: () => true,
      });
    },

    cpSyncOverrideFile(src, dest, mode, preserveTimestamps) {
      const fs = require("node:fs");
      fs.copyFileSync(src, dest);
      if (preserveTimestamps) {
        const stat = fs.statSync(src);
        fs.utimesSync(dest, stat.atime, stat.mtime);
      }
      if (mode !== 0) fs.chmodSync(dest, mode);
    },

    internalModuleStat(path) {
      const { statSync } = require("node:fs");
      try {
        return statSync(path).isDirectory() ? 1 : 0;
      } catch (error) {
        // `UVException.errno` is already the signed libuv value, matching
        // Node's negative return convention.
        return error.errno;
      }
    },

    CpDirJob: class CpDirJob {
      constructor(src, dest, force, dereference, errorOnExist, verbatimSymlinks,
                  preserveTimestamps, mode) {
        this.options = {
          src,
          dest,
          recursive: true,
          force,
          dereference,
          errorOnExist,
          verbatimSymlinks,
          preserveTimestamps,
          mode,
        };
      }

      run() {
        // The copy runs to completion inside this microtask, so `fs.cp` on a
        // directory blocks the event loop; an async directory-copy op is not
        // implemented.
        queueMicrotask(() => {
          try {
            require("node:fs").cpSync(this.options.src, this.options.dest, this.options);
            this.ondone(null);
          } catch (error) {
            this.ondone(error);
          }
        });
      }
    },

    handleToFd() {
      throw notImplemented("fs.createReadStream with a Windows handle");
    },

    statfs(path, bigint, req) {
      const target = toPath(path);
      if (req === undefined) {
        try {
          return decodeStatfs(op_fs_statfs(target), bigint);
        } catch (error) {
          throw uvError(error, "statfs", path);
        }
      }
      return finishTransformed(
        req,
        op_fs_statfs_async(target),
        "statfs",
        path,
        undefined,
        (raw) => decodeStatfs(raw, bigint),
      );
    },

    readdirRecursive(path, encoding, withFileTypes, req) {
      if (req === undefined) {
        const walk = walkDirectory(path, encoding, withFileTypes);
        let next = walk.next();
        while (!next.done) next = walk.next(readDirectory(next.value, "buffer", true));
        return next.value;
      }
      const result = (async () => {
        const walk = walkDirectory(path, encoding, withFileTypes);
        let next = walk.next();
        while (!next.done) next = walk.next(await readDirectoryAsync(next.value, "buffer", true));
        return next.value;
      })();
      if (req === kUsePromises) return result;
      result.then(
        (value) => req.oncomplete(null, value),
        (error) => req.oncomplete(error),
      );
      return undefined;
    },

    readBuffers(fd, buffers, pos, req) {
      const offset = position(pos);
      if (req === undefined) {
        try {
          return op_fs_readv(fd, buffers, offset);
        } catch (error) {
          throw uvError(error, "read");
        }
      }
      return finishAsync(req, readBuffersAsync(fd, buffers, offset), "read");
    },

    writeBuffers(fd, buffers, pos, req) {
      const offset = position(pos);
      if (req === undefined) {
        try {
          return op_fs_writev(fd, buffers, offset);
        } catch (error) {
          throw uvError(error, "write");
        }
      }
      return finishAsync(req, op_fs_writev_async(fd, buffers, offset), "write");
    },

    link(existingPath, newPath, req) {
      const src = toPath(existingPath);
      const dst = toPath(newPath);
      if (req === undefined) {
        try {
          return op_fs_link(src, dst);
        } catch (error) {
          throw uvError(error, "link", existingPath);
        }
      }
      return finishAsync(req, op_fs_link_async(src, dst), "link", existingPath);
    },

    chown(path, uid, gid, req) {
      const target = toPath(path);
      if (req === undefined) {
        try {
          return op_fs_chown(target, uid, gid);
        } catch (error) {
          throw uvError(error, "chown", path);
        }
      }
      return finishAsync(req, op_fs_chown_async(target, uid, gid), "chown", path);
    },

    lchown(path, uid, gid, req) {
      const target = toPath(path);
      if (req === undefined) {
        try {
          return op_fs_lchown(target, uid, gid);
        } catch (error) {
          throw uvError(error, "lchown", path);
        }
      }
      return finishAsync(req, op_fs_lchown_async(target, uid, gid), "lchown", path);
    },

    fchmod(fd, mode_, req) {
      if (req === undefined) {
        try {
          return op_fs_fchmod(fd, mode_);
        } catch (error) {
          throw uvError(error, "fchmod");
        }
      }
      return finishAsync(req, op_fs_fchmod_async(fd, mode_), "fchmod");
    },

    fchown(fd, uid, gid, req) {
      if (req === undefined) {
        try {
          return op_fs_fchown(fd, uid, gid);
        } catch (error) {
          throw uvError(error, "fchown");
        }
      }
      return finishAsync(req, op_fs_fchown_async(fd, uid, gid), "fchown");
    },

    futimes(fd, atime, mtime, req) {
      if (req === undefined) {
        try {
          return op_fs_futimes(fd, atime, mtime);
        } catch (error) {
          throw uvError(error, "futimes");
        }
      }
      return finishAsync(req, op_fs_futimes_async(fd, atime, mtime), "futimes");
    },

    lutimes(path, atime, mtime, req) {
      const target = toPath(path);
      if (req === undefined) {
        try {
          return op_fs_lutimes(target, atime, mtime);
        } catch (error) {
          throw uvError(error, "lutimes", path);
        }
      }
      return finishAsync(req, op_fs_lutimes_async(target, atime, mtime), "lutimes", path);
    },
  };
})();
