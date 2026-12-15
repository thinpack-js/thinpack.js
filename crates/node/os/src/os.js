(() => {
  const { codes } = require("node:thinpack/internal/errors");
  const homedir = () => {
    const environment = process.platform === "win32"
      ? process.env.USERPROFILE
      : process.env.HOME;
    return environment || globalThis.__thinpack.core.ops.op_os_homedir();
  };
  const constants = require("node:thinpack/internal/constants").os;

  let system;
  const systemInfo = () => system ??= globalThis.__thinpack.core.ops.op_os_system_info().split("\0");
  const live = () => globalThis.__thinpack.core.ops.op_os_live_info().split("\0");

  const os = {
    arch: () => process.arch,
    platform: () => process.platform,
    type: () => ({
      win32: "Windows_NT",
      linux: "Linux",
      darwin: "Darwin",
      freebsd: "FreeBSD",
      openbsd: "OpenBSD",
      sunos: "SunOS",
    })[process.platform] ?? process.platform,
    release: () => systemInfo()[1] || "unknown",
    version: () => systemInfo()[2] || "unknown",
    hostname: () => systemInfo()[3] || "localhost",
    homedir: () => homedir(),
    tmpdir: () => {
      let path = process.env.TMPDIR || process.env.TMP || process.env.TEMP;
      if (path && path.length > 1) {
        while (path.endsWith("/")) path = path.slice(0, -1);
      }
      return path || globalThis.__thinpack.core.ops.op_os_tmpdir();
    },
    endianness: () =>
      new Uint8Array(new Uint16Array([1]).buffer)[0] === 1 ? "LE" : "BE",
    cpus: () => {
      const fields = globalThis.__thinpack.core.ops.op_os_cpus().split("\0");
      const cpus = [];
      for (let index = 0; index + 6 < fields.length; index += 7) {
        cpus.push({
          model: fields[index],
          speed: Number(fields[index + 1]),
          times: {
            user: Number(fields[index + 2]),
            nice: Number(fields[index + 3]),
            sys: Number(fields[index + 4]),
            idle: Number(fields[index + 5]),
            irq: Number(fields[index + 6]),
          },
        });
      }
      return cpus;
    },
    totalmem: () => Number(systemInfo()[0]) || 0,
    freemem: () => Number(live()[0]) || 0,
    uptime: () => Number(live()[1]) || 0,
    loadavg: () => {
      const fields = live();
      return [fields[2], fields[3], fields[4]].map(Number);
    },
    userInfo: () => {
      const env = process.env;
      // Windows has no uid/gid; Node reports -1 there (and no shell).
      const isWindows = process.platform === "win32";
      return {
        uid: isWindows ? -1 : process.getuid(),
        gid: isWindows ? -1 : process.getgid(),
        username: env.USER || (isWindows && env.USERNAME) || "unknown",
        homedir: homedir(),
        shell: isWindows ? null : (env.SHELL || "/bin/sh"),
      };
    },
    networkInterfaces: () => {
      let raw;
      try {
        raw = globalThis.__thinpack.core.ops.op_os_network_interfaces();
      } catch (error) {
        // The op sends negative errno. Node's Linux binding reports the raw
        // positive errno from getifaddrs for this syscall.
        const errno = -Number(error.message);
        if (process.platform !== "linux" || !Number.isInteger(errno) || errno <= 0) {
          throw error;
        }
        const { getSystemErrorName, getSystemErrorMessage } = require("node:thinpack/internal/util");
        throw new codes.ERR_SYSTEM_ERROR({
          errno,
          code: getSystemErrorName(errno),
          message: getSystemErrorMessage(errno),
          syscall: "uv_interface_addresses",
        });
      }
      const result = {};
      for (const entry of raw.split("\n")) {
        if (entry === "") continue;
        const [name, address, netmask, family, mac, internal, cidr, scopeid] =
          entry.split("\0");
        const info = {
          address,
          netmask,
          family,
          mac,
          internal: internal === "1",
          cidr,
        };
        if (family === "IPv6") info.scopeid = Number(scopeid);
        if (result[name] === undefined) result[name] = [];
        result[name].push(info);
      }
      return result;
    },
    machine: () => ({ x64: "x86_64", arm64: "aarch64", ia32: "i386" })[process.arch] ?? process.arch,
    availableParallelism: () => globalThis.__thinpack.core.ops.op_os_available_parallelism(),
    constants,
    // `os.constants.priority` is not implemented; the priority accessors are
    // loud instead of reporting fabricated values.
    getPriority: () => {
      throw new codes.ERR_NOT_IMPLEMENTED("os.getPriority");
    },
    setPriority: () => {
      throw new codes.ERR_NOT_IMPLEMENTED("os.setPriority");
    },
  };

  Object.defineProperty(os, "EOL", {
    value: process.platform === "win32" ? "\r\n" : "\n",
    writable: false,
    configurable: true,
    enumerable: true,
  });
  module.exports = os;
})();
