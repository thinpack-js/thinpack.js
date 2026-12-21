(() => {
  const core = globalThis.__thinpack.core;
  const { ops } = core;
  const { codes } = require("node:thinpack/internal/errors");
  const { validateInt32 } = require("node:thinpack/internal/validators");
  const systemError = (error, syscall) => {
    const errno = Number(error.message);
    if (!Number.isInteger(errno) || errno >= 0) return error;
    const { getSystemErrorName, getSystemErrorMessage } =
      require("node:thinpack/internal/util");
    return new codes.ERR_SYSTEM_ERROR({
      errno,
      code: getSystemErrorName(errno),
      message: getSystemErrorMessage(errno),
      syscall,
    });
  };
  const homedir = () => {
    const environment = process.platform === "win32"
      ? process.env.USERPROFILE
      : process.env.HOME;
    return environment || ops.op_os_homedir();
  };
  const constants = require("node:thinpack/internal/constants").os;

  const ENDIANNESS =
    new Uint8Array(new Uint16Array([1]).buffer)[0] === 1 ? "LE" : "BE";
  const OS_TYPE = ({
    win32: "Windows_NT",
    linux: "Linux",
    darwin: "Darwin",
    freebsd: "FreeBSD",
    openbsd: "OpenBSD",
    sunos: "SunOS",
  })[process.platform] ?? process.platform;
  const MACHINE = ({
    x64: "x86_64",
    arm64: "aarch64",
    ia32: "i386",
  })[process.arch] ?? process.arch;

  let system;
  const systemInfo = () => system ??= ops.op_os_system_info();

  const os = {
    arch: () => process.arch,
    platform: () => process.platform,
    type: () => OS_TYPE,
    release: () => systemInfo()[1] || "unknown",
    version: () => systemInfo()[2] || "unknown",
    hostname: () => ops.op_os_hostname() || "localhost",
    homedir: () => homedir(),
    tmpdir: () => {
      let path = process.env.TMPDIR || process.env.TMP || process.env.TEMP;
      if (path && path.length > 1) {
        while (path.endsWith("/")) path = path.slice(0, -1);
      }
      return path || ops.op_os_tmpdir();
    },
    endianness: () => ENDIANNESS,
    cpus: () => {
      const fields = ops.op_os_cpus();
      const cpus = [];
      for (let index = 0; index + 6 < fields.length; index += 7) {
        cpus.push({
          model: fields[index],
          speed: fields[index + 1],
          times: {
            user: fields[index + 2],
            nice: fields[index + 3],
            sys: fields[index + 4],
            idle: fields[index + 5],
            irq: fields[index + 6],
          },
        });
      }
      return cpus;
    },
    totalmem: () => systemInfo()[0] || 0,
    freemem: () => ops.op_os_freemem(),
    uptime: () => ops.op_os_uptime(),
    loadavg: () => ops.op_os_loadavg(),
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
        raw = ops.op_os_network_interfaces();
      } catch (error) {
        // The op sends the negative libuv errno; Node's Linux binding reports
        // the raw getifaddrs failure through ERR_SYSTEM_ERROR.
        const failure = systemError(error, "uv_interface_addresses");
        if (process.platform !== "linux" || failure === error) throw error;
        throw failure;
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
    machine: () => MACHINE,
    availableParallelism: () => ops.op_os_available_parallelism(),
    constants,
    // Mirrors Node's `lib/os.js` `getPriority`/`setPriority` validation and the
    // libuv `uv_os_getpriority`/`uv_os_setpriority` system-error shape.
    getPriority: (pid) => {
      if (pid === undefined) {
        pid = 0;
      } else {
        validateInt32(pid, "pid");
      }
      try {
        return ops.op_os_get_priority(pid | 0);
      } catch (error) {
        throw systemError(error, "uv_os_getpriority");
      }
    },
    setPriority: (pid, priority) => {
      if (priority === undefined) {
        priority = pid;
        pid = 0;
      }
      validateInt32(pid, "pid");
      validateInt32(priority, "priority", -20, 19);
      try {
        ops.op_os_set_priority(pid | 0, priority | 0);
      } catch (error) {
        throw systemError(error, "uv_os_setpriority");
      }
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
