(() => {
  // The url capability can be omitted from a packed runtime, in which case only
  // the file-URL helpers below remain available.
  let url;
  const loadUrl = () => {
    if (url !== undefined) return url;
    if (globalThis.__thinpack_url !== undefined) {
      return url = globalThis.__thinpack_url;
    }
    try {
      return url = require("node:thinpack/internal/url_impl");
    } catch (error) {
      if (error?.code !== "ERR_UNKNOWN_BUILTIN_MODULE") throw error;
      return url = {};
    }
  };
  const {
    codes: {
      ERR_INVALID_ARG_TYPE,
      ERR_INVALID_FILE_URL_HOST,
      ERR_INVALID_FILE_URL_PATH,
      ERR_INVALID_URL_SCHEME,
    },
  } = require("node:thinpack/internal/errors");

  const isURL = (self) =>
    Boolean(self?.href && self.protocol && self.auth === undefined && self.path === undefined);

  // Payload paths are POSIX paths rooted at `thinpack_vfs::ROOT` on every
  // platform; a drive-less file URL under that root names the virtual file
  // system, not a host path.
  const VIRTUAL_ROOT = globalThis.__thinpack.core.ops.op_thinpack_virtual_root();
  const isVirtualFileURL = (fileURL) =>
    fileURL.hostname === "" &&
    (fileURL.pathname === VIRTUAL_ROOT ||
      fileURL.pathname.startsWith(`${VIRTUAL_ROOT}/`));

  const getPathFromURLPosix = (fileURL) => {
    if (fileURL.hostname !== "") {
      throw new ERR_INVALID_FILE_URL_HOST(process.platform);
    }
    const pathname = fileURL.pathname;
    for (let index = 0; index < pathname.length; index += 1) {
      if (pathname[index] === "%") {
        const third = pathname.codePointAt(index + 2) | 0x20;
        if (pathname[index + 1] === "2" && third === 102) {
          throw new ERR_INVALID_FILE_URL_PATH(
            "must not include encoded / characters",
            fileURL,
          );
        }
      }
    }
    return pathname.includes("%") ? decodeURIComponent(pathname) : pathname;
  };
  const getPathFromURLWin32 = (fileURL) => {
    const hostname = fileURL.hostname;
    let pathname = fileURL.pathname;
    for (let index = 0; index < pathname.length; index += 1) {
      if (pathname[index] === "%") {
        const third = pathname.codePointAt(index + 2) | 0x20;
        if ((pathname[index + 1] === "2" && third === 102) ||
            (pathname[index + 1] === "5" && third === 99)) {
          throw new ERR_INVALID_FILE_URL_PATH(
            "must not include encoded \\ or / characters",
            fileURL,
          );
        }
      }
    }
    pathname = pathname.replace(/\//g, "\\");
    if (pathname.includes("%")) pathname = decodeURIComponent(pathname);
    if (hostname !== "") {
      return `\\\\${hostname}${pathname}`;
    }
    const letter = pathname.codePointAt(1) | 0x20;
    const separator = pathname[2];
    if (letter < 0x61 || letter > 0x7a || separator !== ":") {
      throw new ERR_INVALID_FILE_URL_PATH("must be absolute", fileURL);
    }
    return pathname.slice(1);
  };
  const fileURLToPath = (path, options = { __proto__: null }) => {
    let fileURL = path;
    if (typeof fileURL === "string") {
      fileURL = new URL(fileURL);
    } else if (!isURL(fileURL)) {
      throw new ERR_INVALID_ARG_TYPE("path", ["string", "URL"], fileURL);
    }
    if (fileURL.protocol !== "file:") {
      throw new ERR_INVALID_URL_SCHEME("file");
    }
    // A virtual file URL keeps its POSIX spelling on every platform; Windows
    // would otherwise reject it as a host path with no drive letter.
    if (isVirtualFileURL(fileURL)) return getPathFromURLPosix(fileURL);
    const windows = options?.windows === true || process.platform === "win32";
    return windows ? getPathFromURLWin32(fileURL) : getPathFromURLPosix(fileURL);
  };
  const toFileURL = (pathname) => {
    pathname = pathname
      .replace(/%/g, "%25")
      .replace(/\?/g, "%3F")
      .replace(/#/g, "%23")
      .replace(/\n/g, "%0A")
      .replace(/\r/g, "%0D")
      .replace(/\t/g, "%09");
    const result = new URL("file://");
    result.pathname = pathname;
    return result;
  };
  // Inverse of isVirtualFileURL for payload paths. A drive-less POSIX path
  // under `VIRTUAL_ROOT` names the packed VFS on Windows too, where
  // path.resolve/win32 would otherwise turn it into a `C:\__thinpack__\...`
  // host path (see `thinpack_vfs::ROOT` and `thinpack_core::file_url`).
  const virtualPathname = (filepath) => {
    const candidate = filepath.replace(/\\/g, "/");
    if (!candidate.startsWith("/") || candidate.startsWith("//")) return null;
    const { posix } = require("node:path");
    const normalized = posix.resolve(candidate);
    if (normalized === VIRTUAL_ROOT ||
        normalized.startsWith(`${VIRTUAL_ROOT}/`)) {
      return normalized;
    }
    return null;
  };
  const pathToFileURL = (filepath) => {
    const input = String(filepath);
    const virtualPath = virtualPathname(input);
    if (virtualPath !== null) return toFileURL(virtualPath);
    const { resolve } = require("node:path");
    let pathname = resolve(input).replace(/\\/g, "/");
    if (!pathname.startsWith("/")) pathname = "/" + pathname;
    return toFileURL(pathname);
  };
  const toPathIfFileURL = (fileURLOrPath) =>
    isURL(fileURLOrPath) ? fileURLToPath(fileURLOrPath) : fileURLOrPath;

  module.exports = { fileURLToPath, pathToFileURL, toPathIfFileURL };
  // Keep the WHATWG URL implementation lazy: fs and other modules only use the
  // file-URL helpers above on ordinary paths. These names mirror whatwg_url.js.
  for (const key of [
    "URL",
    "URLPattern",
    "URLSearchParams",
    "domainToASCII",
    "domainToUnicode",
    "fileURLToPathBuffer",
    "hostlessProtocol",
    "slashedProtocol",
    "unsafeProtocol",
    "urlToHttpOptions",
  ]) {
    Object.defineProperty(module.exports, key, {
      __proto__: null,
      enumerable: true,
      configurable: true,
      get() {
        const value = loadUrl()[key];
        Object.defineProperty(module.exports, key, {
          __proto__: null,
          value,
          writable: true,
          configurable: true,
          enumerable: true,
        });
        return value;
      },
      set(value) {
        Object.defineProperty(module.exports, key, {
          __proto__: null,
          value,
          writable: true,
          configurable: true,
          enumerable: true,
        });
      },
    });
  }
})();
