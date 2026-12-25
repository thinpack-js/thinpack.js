// Lazy diagnostic report builder for `process.report`. Reports are assembled
// from runtime state and one host metadata op, so the `process` capability
// needs neither `fs` nor `path`.
module.exports = function createProcessReport({
  core,
  ops,
  process,
  pid,
  argv,
  arch,
  platform,
  loadSignals,
  setWriteUncaughtExceptionReport,
}) {
  const {
    validateBoolean,
    validateObject,
    validateString,
  } = require("node:thinpack/internal/validators");
  const { codes } = require("node:thinpack/internal/errors");

  let directory = "";
  let filename = "";
  let compact = false;
  let excludeNetwork = false;
  let excludeEnv = false;
  let signal = "SIGUSR2";
  let reportOnFatalError = false;
  let reportOnSignal = false;
  let reportOnUncaughtException = false;
  let reportSequence = 0;
  let signalListener;
  let watchedSignal;

  const pad = (value, width) => String(value).padStart(width, "0");
  const eventTime = (date) =>
    date.getFullYear() + "-" + pad(date.getMonth() + 1, 2) + "-" +
    pad(date.getDate(), 2) + "T" + pad(date.getHours(), 2) + ":" +
    pad(date.getMinutes(), 2) + ":" + pad(date.getSeconds(), 2) + "Z";
  const generatedFilename = (date) => {
    reportSequence += 1;
    return "report." + date.getFullYear() + pad(date.getMonth() + 1, 2) +
      pad(date.getDate(), 2) + "." + pad(date.getHours(), 2) +
      pad(date.getMinutes(), 2) + pad(date.getSeconds(), 2) + "." +
      pid + ".0." + pad(reportSequence, 3) + ".json";
  };
  const makeSyntheticError = () => {
    const error = new Error("JavaScript Callstack");
    error.code = "ERR_SYNTHETIC";
    return error;
  };
  const errorProperties = (error) => {
    const properties = {};
    let names;
    try {
      names = Object.getOwnPropertyNames(error);
    } catch {
      return properties;
    }
    for (const name of names) {
      if (name === "stack" || name === "message") continue;
      let value;
      try {
        value = error[name];
      } catch {
        continue;
      }
      if (typeof value === "symbol") continue;
      try {
        properties[name] = String(value);
      } catch {
        continue;
      }
    }
    return properties;
  };
  const emptyStackReport = () => ({
    message: "No stack.",
    stack: ["Unavailable."],
    errorProperties: {},
  });
  const stackLines = (text) =>
    text.slice(text.indexOf("\n") + 1)
      .split("\n")
      .map((line) => line.trimStart())
      .filter((line) => line.length > 0);
  const buildJavaScriptStack = (error, synthetic) => {
    if (synthetic) {
      let stackText = "";
      try {
        stackText = error.stack;
      } catch {
        // Keep the fixed synthetic message when reading the stack fails.
      }
      const newline = typeof stackText === "string" ? stackText.indexOf("\n") : -1;
      return {
        message: "Error [ERR_SYNTHETIC]: JavaScript Callstack",
        stack: newline === -1 ? [] : stackLines(stackText),
        errorProperties: errorProperties(error),
      };
    }
    let stackText;
    try {
      stackText = error.stack;
    } catch {
      return emptyStackReport();
    }
    if (typeof stackText !== "string") return emptyStackReport();
    const properties = errorProperties(error);
    const newline = stackText.indexOf("\n");
    if (newline === -1) {
      return { message: stackText, errorProperties: properties };
    }
    return {
      message: stackText.slice(0, newline),
      stack: stackLines(stackText),
      errorProperties: properties,
    };
  };
  const reportMetadata = () => {
    const value = ops.op_process_report_metadata();
    return value !== null && typeof value === "object" ? value : {};
  };
  const buildHeap = (meta) => {
    const usage = core.memoryUsage();
    const heapTotal = Number(usage.heapTotal) || 0;
    const heapUsed = Number(usage.heapUsed) || 0;
    const external = Number(usage.external) || 0;
    const configuredLimit = Number(usage.mallocLimit) || 0;
    const hostTotal = Number(meta.totalMemory) || 0;
    let memoryLimit = configuredLimit;
    if (memoryLimit <= 0) {
      memoryLimit = hostTotal > 0 ? hostTotal : Math.max(heapTotal, heapUsed);
    }
    const availableMemory = Math.max(0, memoryLimit - heapTotal);
    return {
      totalMemory: heapTotal,
      executableMemory: 0,
      totalCommittedMemory: heapTotal,
      availableMemory,
      totalGlobalHandlesMemory: 0,
      usedGlobalHandlesMemory: 0,
      usedMemory: heapUsed,
      memoryLimit,
      mallocedMemory: heapTotal,
      externalMemory: external,
      peakMallocedMemory: 0,
      nativeContextCount: 1,
      detachedContextCount: 0,
      doesZapGarbage: 0,
      heapSpaces: {
        quickjs: {
          memorySize: heapTotal,
          committedMemory: heapTotal,
          capacity: memoryLimit,
          used: heapUsed,
          available: availableMemory,
        },
      },
    };
  };
  const buildResourceUsage = (meta) => {
    const resource = process.resourceUsage();
    const uptime = Math.max(1, Math.floor(process.uptime()));
    const user = resource.userCPUTime / 1e6;
    const kernel = resource.systemCPUTime / 1e6;
    const percent = (value) => (value / uptime) * 100;
    return {
      free_memory: Number(meta.freeMemory) || 0,
      total_memory: Number(meta.totalMemory) || ops.op_process_total_memory(),
      rss: ops.op_process_rss(),
      available_memory: Number(meta.availableMemory) || 0,
      userCpuSeconds: user,
      kernelCpuSeconds: kernel,
      cpuConsumptionPercent: percent(user + kernel),
      userCpuConsumptionPercent: percent(user),
      kernelCpuConsumptionPercent: percent(kernel),
      maxRss: resource.maxRSS * 1024,
      pageFaults: {
        IORequired: resource.majorPageFault,
        IONotRequired: resource.minorPageFault,
      },
      fsActivity: {
        reads: resource.fsRead,
        writes: resource.fsWrite,
      },
    };
  };
  const buildReport = ({
    event,
    trigger,
    reportFilename,
    error,
    synthetic,
    now,
  }) => {
    const meta = reportMetadata();
    const timestamp = now ?? new Date();
    const header = {
      reportVersion: 5,
      event,
      trigger,
      filename: reportFilename,
      dumpEventTime: eventTime(timestamp),
      dumpEventTimeStamp: String(timestamp.getTime()),
      processId: pid,
      threadId: 0,
      cwd: process.cwd(),
      commandLine: argv.slice(),
      nodejsVersion: process.version,
    };
    if (typeof meta.glibcVersionRuntime === "string") {
      header.glibcVersionRuntime = meta.glibcVersionRuntime;
    }
    if (typeof meta.glibcVersionCompiler === "string") {
      header.glibcVersionCompiler = meta.glibcVersionCompiler;
    }
    header.wordSize = typeof meta.wordSize === "number" ? meta.wordSize : 64;
    header.arch = arch;
    header.platform = platform;
    header.componentVersions = { ...process.versions };
    header.release = { ...process.release };
    if (typeof meta.osName === "string") header.osName = meta.osName;
    if (typeof meta.osRelease === "string") header.osRelease = meta.osRelease;
    if (typeof meta.osVersion === "string") header.osVersion = meta.osVersion;
    if (typeof meta.osMachine === "string") header.osMachine = meta.osMachine;
    header.cpus = Array.isArray(meta.cpus) ? meta.cpus : [];
    if (!excludeNetwork) {
      header.networkInterfaces = Array.isArray(meta.networkInterfaces)
        ? meta.networkInterfaces
        : [];
    }
    if (typeof meta.host === "string") header.host = meta.host;

    const resourceUsage = buildResourceUsage(meta);
    const report = {
      header,
      javascriptStack: buildJavaScriptStack(error, synthetic),
      javascriptHeap: buildHeap(meta),
      nativeStack: [],
      resourceUsage,
      uvthreadResourceUsage: {
        userCpuSeconds: resourceUsage.userCpuSeconds,
        kernelCpuSeconds: resourceUsage.kernelCpuSeconds,
        cpuConsumptionPercent: resourceUsage.cpuConsumptionPercent,
        userCpuConsumptionPercent: resourceUsage.userCpuConsumptionPercent,
        kernelCpuConsumptionPercent: resourceUsage.kernelCpuConsumptionPercent,
        fsActivity: { ...resourceUsage.fsActivity },
      },
      libuv: [],
      workers: [],
    };
    if (!excludeEnv) {
      const environmentVariables = {};
      const environment = process.env;
      for (const key of Object.keys(environment)) {
        environmentVariables[key] = environment[key];
      }
      report.environmentVariables = environmentVariables;
    }
    report.userLimits = meta.userLimits !== null &&
        typeof meta.userLimits === "object"
      ? meta.userLimits
      : {};
    report.sharedObjects = Array.isArray(meta.sharedObjects)
      ? meta.sharedObjects
      : [];
    return report;
  };
  const writeReportFile = (targetFilename, contents) => {
    if (targetFilename === "stdout" || targetFilename === "stderr") {
      const isError = targetFilename === "stderr";
      ops.op_thinpack_io_write(contents, isError);
      if (!isError) {
        ops.op_thinpack_io_write("\nNode.js report completed\n", true);
      }
      return true;
    }
    const separator = platform === "win32" ? "\\" : "/";
    const pathname = directory.length > 0
      ? directory + separator + targetFilename
      : targetFilename;
    const errno = ops.op_process_report_write(pathname, contents);
    if (errno !== 0) {
      const directoryText = directory.length > 0
        ? " directory: " + directory
        : "";
      ops.op_thinpack_io_write(
        "\nFailed to open Node.js report file: " + targetFilename +
          directoryText + " (errno: " + errno + ")\n",
        true,
      );
      return false;
    }
    ops.op_thinpack_io_write(
      "\nWriting Node.js report to file: " + targetFilename +
        "\nNode.js report completed\n",
      true,
    );
    return true;
  };
  const writeReportFor = (event, trigger, error, synthetic, requestedFile) => {
    const now = new Date();
    const targetFilename = typeof requestedFile === "string" &&
        requestedFile.length > 0
      ? requestedFile
      : filename.length > 0 ? filename : generatedFilename(now);
    const report = buildReport({
      event,
      trigger,
      reportFilename: targetFilename,
      error,
      synthetic,
      now,
    });
    const contents = JSON.stringify(report, null, compact ? 0 : 2) + "\n";
    return writeReportFile(targetFilename, contents) ? targetFilename : "";
  };
  const reportSignal = () => {
    if (signalListener !== undefined) {
      process.removeListener(watchedSignal, signalListener);
      signalListener = undefined;
    }
    if (!reportOnSignal) return;
    watchedSignal = signal;
    signalListener = (name) => {
      writeReportFor(name, "Signal", makeSyntheticError(), true, undefined);
    };
    process.on(watchedSignal, signalListener);
  };

  setWriteUncaughtExceptionReport((error) => {
    writeReportFor("Exception", "Exception", error, false, undefined);
  });

  return {
    writeReport(file, err) {
      let synthetic = false;
      if (typeof file === "object" && file !== null) {
        err = file;
        file = undefined;
      } else if (file !== undefined) {
        validateString(file, "file");
      }
      if (err === undefined) {
        err = makeSyntheticError();
        synthetic = true;
      } else {
        validateObject(err, "err");
      }
      return writeReportFor("JavaScript API", "API", err, synthetic, file);
    },
    getReport(err) {
      let synthetic = false;
      if (err === undefined) {
        err = makeSyntheticError();
        synthetic = true;
      } else {
        validateObject(err, "err");
      }
      return buildReport({
        event: "JavaScript API",
        trigger: "GetReport",
        reportFilename: null,
        error: err,
        synthetic,
      });
    },
    get directory() { return directory; },
    set directory(value) {
      validateString(value, "directory");
      directory = value;
    },
    get filename() { return filename; },
    set filename(value) {
      validateString(value, "filename");
      filename = value;
    },
    get compact() { return compact; },
    set compact(value) {
      validateBoolean(value, "compact");
      compact = value;
    },
    get excludeNetwork() { return excludeNetwork; },
    set excludeNetwork(value) {
      validateBoolean(value, "excludeNetwork");
      excludeNetwork = value;
    },
    get signal() { return signal; },
    set signal(value) {
      validateString(value, "signal");
      if (loadSignals()[value] === undefined) {
        throw new codes.ERR_UNKNOWN_SIGNAL(value);
      }
      signal = value;
      reportSignal();
    },
    get reportOnFatalError() { return reportOnFatalError; },
    set reportOnFatalError(value) {
      validateBoolean(value, "trigger");
      reportOnFatalError = value;
    },
    get reportOnSignal() { return reportOnSignal; },
    set reportOnSignal(value) {
      validateBoolean(value, "trigger");
      reportOnSignal = value;
      reportSignal();
    },
    get reportOnUncaughtException() { return reportOnUncaughtException; },
    set reportOnUncaughtException(value) {
      validateBoolean(value, "trigger");
      reportOnUncaughtException = value;
    },
    get excludeEnv() { return excludeEnv; },
    set excludeEnv(value) {
      validateBoolean(value, "excludeEnv");
      excludeEnv = value;
    },
  };
};
