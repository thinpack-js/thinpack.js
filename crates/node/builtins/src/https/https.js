(() => {
  const http = require("node:http");
  const { ClientRequest } = http;
  const tls = require("node:tls");
  const { codes } = require("node:thinpack/internal/errors");

  const kPerRequestCheckServerIdentity = Symbol("per-request checkServerIdentity");
  let perRequestCheckServerIdentityIndex = 0;
  const tlsPolicyObjectIds = new WeakMap();
  let tlsPolicyObjectId = 0;

  // Node 26 encodes TLS policy values with their type and length so distinct
  // policies cannot collapse to the same Agent pool key. Opaque objects and
  // functions get a stable identity in a WeakMap.
  const getTlsOptionKey = (value) => {
    if (value === undefined) return "";
    if (value === null) return "n";
    if (Array.isArray(value)) {
      let key = `a${value.length}`;
      for (let index = 0; index < value.length; index += 1) {
        const itemKey = getTlsOptionKey(value[index]);
        key += `:${itemKey.length}:${itemKey}`;
      }
      return key;
    }
    if (ArrayBuffer.isView(value)) {
      const bytes = Buffer.from(value.buffer, value.byteOffset, value.byteLength);
      return `v${bytes.byteLength}:${bytes.toString("base64")}`;
    }
    const type = typeof value;
    if (type === "object" || type === "function") {
      let id = tlsPolicyObjectIds.get(value);
      if (id === undefined) {
        id = (tlsPolicyObjectId += 1);
        tlsPolicyObjectIds.set(value, id);
      }
      return `o${id}`;
    }
    const string = String(value);
    return `${type[0]}${string.length}:${string}`;
  };

  const getKeyMaterialAgentKey = (
    value,
    passphrase,
    property,
    useTruthyProperties,
  ) => {
    if (!Array.isArray(value)) {
      return `${getTlsOptionKey(value)}:${getTlsOptionKey(passphrase)}`;
    }
    let key = `a${value.length}`;
    for (let index = 0; index < value.length; index += 1) {
      const item = value[index];
      let raw = item;
      let pass = passphrase;
      if (item !== null && typeof item === "object" &&
          !ArrayBuffer.isView(item)) {
        if (useTruthyProperties) {
          raw = item[property] || item;
          pass = item.passphrase || passphrase;
        } else {
          raw = item[property] !== undefined ? item[property] : item;
          pass = item.passphrase !== undefined ? item.passphrase : passphrase;
        }
      }
      const itemKey = `${getTlsOptionKey(raw)}:${getTlsOptionKey(pass)}`;
      key += `:${itemKey.length}:${itemKey}`;
    }
    return key;
  };

  class Server extends http.Server {
    #secure;

    constructor(options, listener) {
      if (typeof options === "function") {
        listener = options;
        options = {};
      }
      super(options, listener);
      this.#secure = tls.createServer(options);
      this.#secure.on("secureConnection", (socket) => this.emit("connection", socket));
      this.#secure.on("tlsClientError", (error) => this.emit("tlsClientError", error));
      this.#secure.on("listening", () => this.emit("listening"));
      this.#secure.on("close", () => this.emit("close"));
    }

    listen(...args) {
      let callback;
      if (args.length > 0 && typeof args[args.length - 1] === "function") {
        callback = args.pop();
        this.once("listening", callback);
      }
      this.#secure.listen(...args);
      return this;
    }

    close(callback) {
      this.#secure.close(callback);
      return this;
    }

    address() {
      return this.#secure.address();
    }

    ref() {
      this.#secure.ref();
      return this;
    }

    unref() {
      this.#secure.unref();
      return this;
    }
  }

  function createConnection(...args) {
    // This signature (port, host, options) differs from http's createConnection.
    let options;
    if (args[0] !== null && typeof args[0] === "object") {
      options = { ...args[0] };
    } else if (args[1] !== null && typeof args[1] === "object") {
      options = { ...args[1] };
    } else if (args[2] === null || typeof args[2] !== "object") {
      options = {};
    } else {
      options = { ...args[2] };
    }
    if (typeof args[0] === "number") options.port = args[0];
    if (typeof args[1] === "string") options.host = args[1];

    const reuseSession = Boolean(
      options._agentKey && !options[kPerRequestCheckServerIdentity],
    );
    if (reuseSession) {
      const session = this._getSession(options._agentKey);
      if (session) options = { session, ...options };
    }

    const socket = tls.connect(options);
    if (options[kPerRequestCheckServerIdentity]) {
      socket[kPerRequestCheckServerIdentity] = true;
    }
    if (reuseSession) {
      socket.on("session", (session) => {
        this._cacheSession(options._agentKey, session);
      });
      socket.once("error", () => {
        this._evictSession(options._agentKey);
      });
    }
    return socket;
  }

  function Agent(options) {
    if (!(this instanceof Agent)) return new Agent(options);
    options = { __proto__: null, ...options };
    options.defaultPort ??= 443;
    options.protocol ??= "https:";
    http.Agent.call(this, options);

    this.maxCachedSessions = this.options.maxCachedSessions;
    if (this.maxCachedSessions === undefined) this.maxCachedSessions = 100;
    this._sessionCache = { map: {}, list: [] };
  }
  Object.setPrototypeOf(Agent.prototype, http.Agent.prototype);
  Object.setPrototypeOf(Agent, http.Agent);

  Agent.prototype.createConnection = createConnection;

  Agent.prototype.keepSocketAlive = function keepSocketAlive(socket) {
    if (socket[kPerRequestCheckServerIdentity]) return false;
    return http.Agent.prototype.keepSocketAlive.call(this, socket);
  };

  Agent.prototype.getName = function getName(options = {}) {
    let name = http.Agent.prototype.getName.call(this, options);

    name += ":";
    if (options.ca) name += getTlsOptionKey(options.ca);

    name += ":";
    if (options.cert) name += getTlsOptionKey(options.cert);

    name += ":";
    if (options.clientCertEngine) name += options.clientCertEngine;

    name += ":";
    if (options.ciphers) name += options.ciphers;

    name += ":";
    if (options.key) {
      name += getKeyMaterialAgentKey(options.key, options.passphrase, "pem", false);
    }

    name += ":";
    if (options.pfx) {
      name += getKeyMaterialAgentKey(options.pfx, options.passphrase, "buf", true);
    }

    name += ":";
    if (options.rejectUnauthorized !== undefined) {
      name += options.rejectUnauthorized;
    }

    name += ":";
    if (options.servername && options.servername !== options.host) {
      name += options.servername;
    }

    name += ":";
    if (options.minVersion) name += options.minVersion;

    name += ":";
    if (options.maxVersion) name += options.maxVersion;

    name += ":";
    if (options.secureProtocol) name += options.secureProtocol;

    name += ":";
    if (options.crl) name += getTlsOptionKey(options.crl);

    name += ":";
    if (options.honorCipherOrder !== undefined) {
      name += options.honorCipherOrder;
    }

    name += ":";
    if (options.ecdhCurve) name += options.ecdhCurve;

    name += ":";
    if (options.dhparam) name += options.dhparam;

    name += ":";
    if (options.secureOptions !== undefined) name += options.secureOptions;

    name += ":";
    if (options.sessionIdContext) name += options.sessionIdContext;

    name += ":";
    if (options.sigalgs) name += JSON.stringify(options.sigalgs);

    name += ":";
    if (options.privateKeyIdentifier) name += options.privateKeyIdentifier;

    name += ":";
    if (options.privateKeyEngine) name += options.privateKeyEngine;

    name += ":";
    if (options.secureContext) name += getTlsOptionKey(options.secureContext);

    name += ":";
    if (options.allowPartialTrustChain !== undefined) {
      name += getTlsOptionKey(options.allowPartialTrustChain);
    }

    name += ":";
    if (options.ALPNProtocols) name += getTlsOptionKey(options.ALPNProtocols);

    name += ":";
    if (options.certificateCompression) {
      name += getTlsOptionKey(options.certificateCompression);
    }

    name += ":";
    if (options.minDHSize !== undefined) {
      name += getTlsOptionKey(options.minDHSize);
    }

    name += ":";
    if (options.pskCallback) name += getTlsOptionKey(options.pskCallback);

    name += ":";
    if (options.requestOCSP !== undefined) {
      name += getTlsOptionKey(options.requestOCSP);
    }

    name += ":";
    if (options.session) name += getTlsOptionKey(options.session);

    if (options[kPerRequestCheckServerIdentity]) {
      name += `:${options[kPerRequestCheckServerIdentity]}`;
    }
    return name;
  };

  Agent.prototype._getSession = function _getSession(key) {
    return this._sessionCache.map[key];
  };

  Agent.prototype._cacheSession = function _cacheSession(key, session) {
    if (this.maxCachedSessions === 0) return;
    if (this._sessionCache.map[key]) {
      this._sessionCache.map[key] = session;
      return;
    }
    if (this._sessionCache.list.length >= this.maxCachedSessions) {
      const oldKey = this._sessionCache.list.shift();
      delete this._sessionCache.map[oldKey];
    }
    this._sessionCache.list.push(key);
    this._sessionCache.map[key] = session;
  };

  Agent.prototype._evictSession = function _evictSession(key) {
    const index = this._sessionCache.list.indexOf(key);
    if (index === -1) return;
    this._sessionCache.list.splice(index, 1);
    delete this._sessionCache.map[key];
  };

  const shouldUseEnvProxy = () => {
    const env = process.env;
    let enabled = env?.NODE_USE_ENV_PROXY === "1";
    const applyFlags = (args) => {
      for (const arg of args) {
        if (arg === "--") break;
        if (arg === "--use-env-proxy") enabled = true;
        else if (arg === "--no-use-env-proxy") enabled = false;
      }
    };
    if (typeof env?.NODE_OPTIONS === "string" && env.NODE_OPTIONS.trim() !== "") {
      applyFlags(env.NODE_OPTIONS.trim().split(/\s+/));
    }
    if (Array.isArray(process.execArgv)) {
      applyFlags(process.execArgv);
    }
    return enabled;
  };

  const redactProxyUrl = (proxyUrl) => {
    const raw = `${proxyUrl}`;
    try {
      const parsedURL = new URL(raw);
      if (parsedURL.username || parsedURL.password) {
        parsedURL.username = "";
        parsedURL.password = "";
        return parsedURL.href;
      }
      return raw;
    } catch {
      return raw.replace(/\/\/[^/]*@/, "//[redacted]@");
    }
  };

  const getInitialProxyEnv = () => {
    if (!shouldUseEnvProxy()) return undefined;
    const env = process.env;
    const proxyUrl = env.https_proxy || env.HTTPS_PROXY;
    if (!proxyUrl) return undefined;
    if (proxyUrl.includes("\r") || proxyUrl.includes("\n")) {
      throw new codes.ERR_PROXY_INVALID_CONFIG(
        `Invalid proxy URL: ${redactProxyUrl(proxyUrl)}`,
      );
    }
    let parsed;
    try {
      parsed = new URL(proxyUrl);
    } catch {
      throw new codes.ERR_PROXY_INVALID_CONFIG(redactProxyUrl(proxyUrl));
    }
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      throw new codes.ERR_PROXY_INVALID_CONFIG(
        `Unsupported proxy protocol: ${parsed.protocol}`,
      );
    }
    return {
      http_proxy: env.http_proxy,
      HTTP_PROXY: env.HTTP_PROXY,
      https_proxy: env.https_proxy,
      HTTPS_PROXY: env.HTTPS_PROXY,
      no_proxy: env.no_proxy,
      NO_PROXY: env.NO_PROXY,
    };
  };

  let globalAgent = new Agent({
    keepAlive: true,
    scheduling: "lifo",
    timeout: 5000,
    proxyEnv: getInitialProxyEnv(),
  });

  const hasAgentCheckServerIdentity = (options) => {
    let { agent } = options;
    if (agent === false) return false;
    if (agent === null || agent === undefined) {
      if (typeof options.createConnection === "function") return false;
      agent = globalAgent;
    }
    return agent?.options?.checkServerIdentity !== undefined;
  };

  const request = (input, options, callback) => {
    if (typeof options === "function") {
      callback = options;
      options = undefined;
    }
    const inputIsOptions = input !== null && typeof input === "object" &&
      !(input instanceof URL);
    const merged = inputIsOptions
      ? { ...input, ...(options ?? {}) }
      : { ...(options ?? {}) };
    if (merged.checkServerIdentity !== undefined &&
        merged.checkServerIdentity !== tls.checkServerIdentity &&
        !hasAgentCheckServerIdentity(merged)) {
      merged[kPerRequestCheckServerIdentity] =
        (perRequestCheckServerIdentityIndex += 1);
    }
    merged._defaultAgent = globalAgent;
    if (inputIsOptions) {
      return new ClientRequest(merged, callback);
    }
    return new ClientRequest(input, merged, callback);
  };

  const get = (input, options, callback) => {
    const req = request(input, options, callback);
    req.end();
    return req;
  };

  const ServerExport = new Proxy(Server, {
    apply: (target, _thisArg, args) => new target(...args),
  });

  module.exports = {
    ...http,
    Agent,
    Server: ServerExport,
    get globalAgent() {
      return globalAgent;
    },
    set globalAgent(value) {
      globalAgent = value;
    },
    request,
    get,
    createServer: (options, listener) => new Server(options, listener),
  };
})();
