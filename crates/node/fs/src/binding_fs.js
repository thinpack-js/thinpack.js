(() => {
  const { ops } = globalThis.__thinpack.core;
  const { Buffer } = require("node:buffer");
  const { UVException, codes } = require("node:thinpack/internal/errors");
  const { setTimeout } = require("node:timers");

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
  const promise = (run) => Promise.resolve().then(run);

  const isSharedBuffer = (buffer) =>
    typeof SharedArrayBuffer === "function" && buffer instanceof SharedArrayBuffer;

  const toPath = (value) => {
    if (typeof value === "string") return value;
    if (value instanceof Uint8Array && !isSharedBuffer(value.buffer)) {
      return value.byteLength === 0 ? "" : ops.op_binding_utf8_decode(value, false);
    }
    const view = new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    return view.byteLength === 0
      ? ""
      : ops.op_binding_utf8_decode(isSharedBuffer(view.buffer) ? view.slice() : view, false);
  };

  const bytes = (buffer) =>
    new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);

  const position = (value) => (value === null || value === undefined ? -1 : value);

  const uvError = (error, syscall, path) =>
    error?.name === "FsError"
      ? new UVException({ errno: Number(error.message), syscall, path })
      : error;

  const call = (syscall, path, dest, run) => {
    try {
      return run();
    } catch (error) {
      if (error.name !== "FsError") throw error;
      throw new UVException({ errno: Number(error.message), syscall, path, dest });
    }
  };

  const callAsync = async (syscall, path, dest, run) => {
    try {
      return await run();
    } catch (error) {
      if (error.name !== "FsError") throw error;
      throw new UVException({ errno: Number(error.message), syscall, path, dest });
    }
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
    for (;;) {
      try {
        return call("rm", path, undefined, () =>
          ops.op_fs_rm(toPath(path), Boolean(recursive)));
      } catch (error) {
        if (error?.code === "ENOENT") return;
        if (!rmRetryable(error) || retries >= maxRetries) throw error;
        retries += 1;
        sleepSync(retries * retryDelay);
      }
    }
  };

  const rmAsyncWithRetries = async (path, maxRetries, recursive, retryDelay) => {
    let retries = 0;
    for (;;) {
      try {
        return await callAsync("rm", path, undefined, () =>
          ops.op_fs_rm_async(toPath(path), Boolean(recursive)));
      } catch (error) {
        if (error?.code === "ENOENT") return;
        if (!rmRetryable(error) || retries >= maxRetries) throw error;
        retries += 1;
        await sleep(retries * retryDelay);
      }
    }
  };

  const encodePath = (value, encoding) =>
    encoding === "buffer" ? Buffer.from(value) : value;

  const STAT_FIELD_COUNT = 18;
  const STAT_VALUES = new Float64Array(STAT_FIELD_COUNT);
  const STAT_VALUES_BIGINT = new BigInt64Array(STAT_FIELD_COUNT);

  const wrapStats = (bytes, bigint) =>
    bigint
      ? new BigInt64Array(bytes.buffer, bytes.byteOffset, STAT_FIELD_COUNT)
      : new Float64Array(bytes.buffer, bytes.byteOffset, STAT_FIELD_COUNT);

  const isNoEntry = (error) =>
    error.errno === ENOENT ||
    error.errno === ENOTDIR ||
    error.errno === WIN_ENOENT ||
    error.errno === WIN_ENOTDIR;

  const decodeDirectory = (result, encoding, withFileTypes) => {
    const fields = result === "" ? [] : result.split(kSep);
    if (!withFileTypes) return fields.map((name) => encodePath(name, encoding));
    const names = [];
    const types = [];
    for (let index = 0; index < fields.length; index += 2) {
      names.push(encodePath(fields[index], encoding));
      types.push(Number(fields[index + 1]));
    }
    return [names, types];
  };

  const readDirectory = (path, encoding, withFileTypes) =>
    decodeDirectory(call("scandir", path, undefined, () =>
      ops.op_fs_readdir(toPath(path), Boolean(withFileTypes))), encoding, withFileTypes);

  const readDirectoryAsync = async (path, encoding, withFileTypes) =>
    decodeDirectory(await callAsync("scandir", path, undefined, () =>
      ops.op_fs_readdir_async(toPath(path), Boolean(withFileTypes))), encoding, withFileTypes);

  const writeAll = async (fd, data) => {
    const buffer = bytes(data);
    let offset = 0;
    while (offset < buffer.length) {
      offset += await ops.op_fs_write_async(fd, buffer.subarray(offset), -1);
    }
  };
  class ReadFileJob {
    constructor(path, flags) {
      this.flags = flags;
    }

    run(path) {
      const request = typeof path === "number"
        ? ops.op_fs_read_fd_async(path)
        : ops.op_fs_read_file_async(toPath(path), this.flags);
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
        : ops.op_fs_write_file_async(toPath(path), this.flags, this.mode, this.data);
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
      return promise(() => ops.op_fs_close(this.fd));
    }

    closeSync() {
      ops.op_fs_close(this.fd);
    }

    ref() {}

    unref() {}
  }

  class FSReqCallback {}
  const mode = (req, run) => {
    if (req === kUsePromises) return promise(run);
    if (req !== undefined) {
      queueMicrotask(() => {
        try {
          req.oncomplete(null, run());
        } catch (error) {
          req.oncomplete(error);
        }
      });
      return undefined;
    }
    return run();
  };

  const request = (req, sync, run) => {
    if (req === undefined) return sync();
    const result = run();
    if (req === kUsePromises) return result;
    result.then(
      (value) => req.oncomplete(null, value),
      (error) => req.oncomplete(error),
    );
    return undefined;
  };

  const runOp = (req, name, syscall, path, dest, ...args) =>
    request(req, () => call(syscall, path, dest, () => ops[name](...args)),
      () => callAsync(syscall, path, dest, () => ops[name + "_async"](...args)));

  const read = async (fd, view, position) => {
    const output = await ops.op_fs_read_async(fd, view.length, position);
    view.set(output);
    return output.length;
  };

  const stat = (req, name, path, bigint, throwIfNoEntry) => {
    const useBigInt = Boolean(bigint);
    const handleError = (error) => {
      if (throwIfNoEntry === false && isNoEntry(error)) return undefined;
      throw error;
    };
    if (req === undefined) {
      const out = useBigInt ? STAT_VALUES_BIGINT : STAT_VALUES;
      try {
        ops["op_fs_" + name](toPath(path), useBigInt, out);
        return out;
      } catch (error) {
        return handleError(
          error.name === "FsError"
            ? new UVException({ errno: Number(error.message), syscall: name, path })
            : error,
        );
      }
    }
    const result = callAsync(name, path, undefined, () =>
      ops["op_fs_" + name + "_async"](toPath(path), useBigInt))
      .then((output) => wrapStats(output, useBigInt), handleError);
    if (req === kUsePromises) return result;
    result.then(
      (value) => req.oncomplete(null, value),
      (error) => req.oncomplete(error),
    );
    return undefined;
  };

  function* walkDirectory(path, withFileTypes) {
    const names = [];
    const types = [];
    const counts = [];
    const dirs = [];
    const queue = [[toPath(path), ""]];
    for (let index = 0; index < queue.length; index += 1) {
      const [directory, prefix] = queue[index];
      const [entries, entryTypes] = yield directory;
      let count = 0;
      for (let entry = 0; entry < entries.length; entry += 1) {
        const name = entries[entry];
        const relative = prefix === ""
          ? name
          : typeof name === "string"
            ? prefix + "/" + name
            : Buffer.concat([Buffer.from(prefix + "/"), name]);
        names.push(withFileTypes ? name : relative);
        types.push(entryTypes[entry]);
        count += 1;
        if (entryTypes[entry] === 2) {
          const child = typeof name === "string"
            ? directory + "/" + name
            : Buffer.concat([Buffer.from(directory + "/"), name]);
          queue.push([child, relative]);
        }
      }
      counts.push(count);
      dirs.push(prefix);
    }

    dirs[0] = "";
    return withFileTypes ? { 0: names, 1: types, 2: counts, 3: dirs } : names;
  }

  module.exports = {
    kUsePromises,
    FileHandle,
    ReadFileJob,
    WriteFileJob,
    FSReqCallback,

    access(path, mode_, req) {
      return mode(req, () =>
        call("access", path, undefined, () => ops.op_fs_access(toPath(path), mode_)));
    },

    existsSync(path) {
      return ops.op_fs_exists(toPath(path));
    },

    open(path, flags, mode_, req) {
      return runOp(req, "op_fs_open", "open", path, undefined, toPath(path), flags, mode_);
    },

    openFileHandle(path, flags, mode_, req) {
      if (req !== kUsePromises) {
        throw notImplemented("fs.open (asynchronous callback)");
      }
      return module.exports.open(path, flags, mode_, req).then((fd) => new FileHandle(fd));
    },

    close(fd, req) {
      return mode(req, () => call("close", undefined, undefined, () => ops.op_fs_close(fd)));
    },

    read(fd, buffer, offset, length, position_, req) {
      const view = bytes(buffer).subarray(offset, offset + length);
      return request(req,
        () => call("read", undefined, undefined, () => ops.op_fs_read(fd, view, position(position_))),
        () => callAsync("read", undefined, undefined, () => read(fd, view, position(position_))));
    },

    readFileUtf8(pathOrFd, flags) {
      if (typeof pathOrFd === "number") {
        return call("read", undefined, undefined, () => ops.op_fs_read_all_utf8(pathOrFd));
      }
      try {
        return ops.op_fs_read_file_utf8(toPath(pathOrFd), flags);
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
      return runOp(req, "op_fs_write", "write", undefined, undefined,
        fd, bytes(buffer).subarray(offset, offset + length), position(position_));
    },

    writeBuffer(fd, buffer, offset, length, position_, req) {
      return module.exports.write(fd, buffer, offset, length, position_, req);
    },

    writeString(fd, value, position_, encoding, req) {
      const data = Buffer.from(value, Buffer.isEncoding(encoding) ? encoding : "utf8");
      return runOp(req, "op_fs_write", "write", undefined, undefined, fd, data, position(position_));
    },

    writeFileUtf8(pathOrFd, data, flags, mode_) {
      const write = (fd) =>
        call("write", undefined, undefined, () => ops.op_fs_write_all_utf8(fd, data));
      if (typeof pathOrFd === "number") {
        return write(pathOrFd);
      }
      const fd = call("open", pathOrFd, undefined, () =>
        ops.op_fs_open(toPath(pathOrFd), flags, mode_));
      try {
        write(fd);
      } finally {
        try {
          ops.op_fs_close(fd);
        } catch {
        }
      }
    },

    fsync(fd, req) {
      return runOp(req, "op_fs_fsync", "fsync", undefined, undefined, fd);
    },

    fdatasync(fd, req) {
      return runOp(req, "op_fs_fdatasync", "fdatasync", undefined, undefined, fd);
    },

    ftruncate(fd, length, req) {
      return mode(req, () =>
        call("ftruncate", undefined, undefined, () => ops.op_fs_ftruncate(fd, length)));
    },

    fstat(fd, bigint, req) {
      const useBigInt = Boolean(bigint);
      if (req === undefined) {
        const out = useBigInt ? STAT_VALUES_BIGINT : STAT_VALUES;
        try {
          ops.op_fs_fstat(fd, useBigInt, out);
          return out;
        } catch (error) {
          if (error.name !== "FsError") throw error;
          throw new UVException({ errno: Number(error.message), syscall: "fstat" });
        }
      }
      const result = callAsync("fstat", undefined, undefined, () =>
        ops.op_fs_fstat_async(fd, useBigInt))
        .then((output) => wrapStats(output, useBigInt));
      if (req === kUsePromises) return result;
      result.then(
        (value) => req.oncomplete(null, value),
        (error) => req.oncomplete(error),
      );
      return undefined;
    },

    stat(path, bigint, req, throwIfNoEntry) {
      return stat(req, "stat", path, bigint, throwIfNoEntry);
    },

    lstat(path, bigint, req, throwIfNoEntry) {
      return stat(req, "lstat", path, bigint, throwIfNoEntry);
    },

    readdir(path, encoding, withFileTypes, req) {
      return request(req, () => readDirectory(path, encoding, withFileTypes),
        () => readDirectoryAsync(path, encoding, withFileTypes));
    },

    mkdir(path, mode_, recursive, req) {
      const decode = (created) => created === "" ? undefined : created;
      return request(req,
        () => decode(call("mkdir", path, undefined, () =>
          ops.op_fs_mkdir(toPath(path), mode_, Boolean(recursive)))),
        () => callAsync("mkdir", path, undefined, () =>
          ops.op_fs_mkdir_async(toPath(path), mode_, Boolean(recursive))).then(decode));
    },

    rmdir(path, req) {
      return mode(req, () => call("rmdir", path, undefined, () => ops.op_fs_rmdir(toPath(path))));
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
      return mode(req, () => call("unlink", path, undefined, () => ops.op_fs_unlink(toPath(path))));
    },

    rename(oldPath, newPath, req) {
      return mode(req, () =>
        call("rename", oldPath, newPath, () =>
          ops.op_fs_rename(toPath(oldPath), toPath(newPath))));
    },

    copyFile(source, destination, mode_, req) {
      return runOp(req, "op_fs_copy_file", "copyfile", source, destination,
        toPath(source), toPath(destination), mode_ ?? 0);
    },

    chmod(path, mode_, req) {
      return mode(req, () =>
        call("chmod", path, undefined, () => ops.op_fs_chmod(toPath(path), mode_)));
    },

    utimes(path, atime, mtime, req) {
      return mode(req, () =>
        call("utime", path, undefined, () => ops.op_fs_utimes(toPath(path), atime, mtime)));
    },

    readlink(path, encoding, req) {
      return mode(req, () =>
        encodePath(
          call("readlink", path, undefined, () => ops.op_fs_readlink(toPath(path))),
          encoding,
        ));
    },

    symlink(target, path, flags, req) {
      return mode(req, () =>
        call("symlink", target, path, () =>
          ops.op_fs_symlink(toPath(target), toPath(path))));
    },

    mkdtemp(prefix, encoding, req) {
      return mode(req, () =>
        encodePath(
          call("mkdtemp", prefix, undefined, () => ops.op_fs_mkdtemp(toPath(prefix))),
          encoding,
        ));
    },

    realpath(path, encoding, req) {
      const decode = (value) => encodePath(value, encoding);
      return request(req,
        () => decode(call("realpath", path, undefined, () => ops.op_fs_realpath(toPath(path)))),
        () => callAsync("realpath", path, undefined, () => ops.op_fs_realpath_async(toPath(path)))
          .then(decode));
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
        left !== undefined && right.dev === left.dev && right.ino === left.ino;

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
      const { lstatSync } = require("node:fs");
      try {
        return lstatSync(path).isDirectory() ? 1 : 0;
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
      return mode(req, () => {
        const fields = call("statfs", path, undefined, () => ops.op_fs_statfs(toPath(path)))
          .split(kSep);
        return fields.map((value) => (bigint ? BigInt(value) : Number(value)));
      });
    },

    readdirRecursive(path, encoding, withFileTypes, req) {
      return request(req, () => {
        const walk = walkDirectory(path, withFileTypes);
        let next = walk.next();
        while (!next.done) next = walk.next(readDirectory(next.value, encoding, true));
        return next.value;
      }, async () => {
        const walk = walkDirectory(path, withFileTypes);
        let next = walk.next();
        while (!next.done) next = walk.next(await readDirectoryAsync(next.value, encoding, true));
        return next.value;
      });
    },

    readBuffers(fd, buffers, position, req) {
      return request(req, () => {
        let total = 0;
        for (const buffer of buffers) {
          const view = bytes(buffer);
          const offset = position === null || position === undefined ? -1 : position + total;
          const read = call("read", undefined, undefined, () => ops.op_fs_read(fd, view, offset));
          total += read;
          if (read < view.length) break;
        }
        return total;
      }, async () => {
        let total = 0;
        for (const buffer of buffers) {
          const view = bytes(buffer);
          const offset = position === null || position === undefined ? -1 : position + total;
          const count = await callAsync("read", undefined, undefined, () => read(fd, view, offset));
          total += count;
          if (count < view.length) break;
        }
        return total;
      });
    },

    writeBuffers(fd, buffers, position, req) {
      return request(req, () => {
        let total = 0;
        for (const buffer of buffers) {
          const view = bytes(buffer);
          const offset = position === null || position === undefined ? -1 : position + total;
          total += call("write", undefined, undefined, () => ops.op_fs_write(fd, view, offset));
        }
        return total;
      }, async () => {
        let total = 0;
        for (const buffer of buffers) {
          const view = bytes(buffer);
          const offset = position === null || position === undefined ? -1 : position + total;
          const count = await callAsync("write", undefined, undefined, () => ops.op_fs_write_async(fd, view, offset));
          total += count;
          if (count < view.length) break;
        }
        return total;
      });
    },

    link(existingPath, newPath, req) {
      return mode(req, () =>
        call("link", existingPath, undefined, () =>
          ops.op_fs_link(toPath(existingPath), toPath(newPath))));
    },

    chown(path, uid, gid, req) {
      return mode(req, () =>
        call("chown", path, undefined, () => ops.op_fs_chown(toPath(path), uid, gid)));
    },

    lchown(path, uid, gid, req) {
      return mode(req, () =>
        call("lchown", path, undefined, () => ops.op_fs_lchown(toPath(path), uid, gid)));
    },

    fchmod(fd, mode_, req) {
      return mode(req, () =>
        call("fchmod", undefined, undefined, () => ops.op_fs_fchmod(fd, mode_)));
    },

    fchown(fd, uid, gid, req) {
      return mode(req, () =>
        call("fchown", undefined, undefined, () => ops.op_fs_fchown(fd, uid, gid)));
    },

    futimes(fd, atime, mtime, req) {
      return mode(req, () =>
        call("futimes", undefined, undefined, () => ops.op_fs_futimes(fd, atime, mtime)));
    },

    lutimes(path, atime, mtime, req) {
      return mode(req, () =>
        call("lutimes", path, undefined, () => ops.op_fs_lutimes(toPath(path), atime, mtime)));
    },
  };
})();
