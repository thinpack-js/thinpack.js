// Shared `net.SocketAddress` and `net.BlockList` implementation used by
// `node:net` and `node:dgram` (the latter uses `BlockList` only).
(() => {
  const { codes } = require("node:thinpack/internal/errors");
  const {
    op_net_blocklist_check,
    op_net_canonical_ip,
    op_net_compare_ip,
    op_net_normalize_subnet,
  } = globalThis.__thinpack.core.ops;
  const {
    validateArray,
    validateInt32,
    validateObject,
    validatePort,
    validateString,
    validateUint32,
  } = require("node:thinpack/internal/validators");

  const kInspect = Symbol.for("nodejs.util.inspect.custom");
  const inspect = (value, options) =>
    require("node:thinpack/internal/util/inspect").inspect(value, options);

  const invalidAddress = () => {
    const error = new Error("Invalid socket address");
    error.code = "ERR_INVALID_ADDRESS";
    return error;
  };
  const normalizeFamily = (family) => {
    if (family === undefined) return "ipv4";
    validateString(family, "family");
    const normalized = family.toLowerCase();
    if (normalized === "ipv4" || normalized === "ipv6") return normalized;
    throw new codes.ERR_INVALID_ARG_VALUE("options.family", family);
  };
  const formatIPv4 = (value) =>
    `${(value >>> 24) & 0xff}.${(value >>> 16) & 0xff}.${(value >>> 8) & 0xff}.${value & 0xff}`;
  const addressKey = (address, family) =>
    family === "ipv6" ? address : op_net_canonical_ip(`::ffff:${address}`, true);

  // WHATWG URL's IPv4 host parser accepts decimal, octal and hexadecimal
  // numbers and treats the final part as filling the remaining octets.
  const parseIPv4Number = (input) => {
    if (input === "") return null;
    let radix = 10;
    let digits = input;
    if (digits.length >= 2 && digits[0] === "0" &&
        (digits[1] === "x" || digits[1] === "X")) {
      radix = 16;
      digits = digits.slice(2);
    } else if (digits.length >= 2 && digits[0] === "0") {
      radix = 8;
      digits = digits.slice(1);
    }
    if (digits === "") return 0;
    if (radix === 16 && !/^[0-9a-fA-F]+$/.test(digits)) return null;
    if (radix === 8 && !/^[0-7]+$/.test(digits)) return null;
    if (radix === 10 && !/^[0-9]+$/.test(digits)) return null;
    const value = Number.parseInt(digits, radix);
    return Number.isSafeInteger(value) && value <= 0xFFFFFFFF ? value : null;
  };
  const parseIPv4Host = (input) => {
    if (input === "") return null;
    let parts = input.split(".");
    if (parts[parts.length - 1] === "") {
      if (parts.length === 1) return null;
      parts = parts.slice(0, -1);
    }
    if (parts.length === 0 || parts.length > 4) return null;
    const numbers = [];
    for (const part of parts) {
      const value = parseIPv4Number(part);
      if (value === null) return null;
      numbers.push(value);
    }
    for (let index = 0; index < numbers.length - 1; index += 1) {
      if (numbers[index] > 255) return null;
    }
    const last = numbers[numbers.length - 1];
    if (last >= 256 ** (5 - numbers.length)) return null;
    let value = last;
    for (let index = 0; index < numbers.length - 1; index += 1) {
      value += numbers[index] * 256 ** (3 - index);
    }
    return value;
  };
  const parseSocketAddress = (input) => {
    validateString(input, "input");
    let authority = input.replace(/[\t\n\r]/gu, "");
    authority = authority.replace(/[\u0000-\u0020]+$/u, "");
    while (authority.startsWith("//")) authority = authority.slice(2);
    const end = authority.search(/[/?#\\]/);
    if (end !== -1) authority = authority.slice(0, end);
    if (authority.includes("@")) {
      authority = authority.slice(authority.lastIndexOf("@") + 1);
    }
    if (authority === "") return undefined;
    let host;
    let port = 0;
    const parsePort = (text) => {
      if (text === "") return 0;
      if (!/^[0-9]+$/.test(text)) return null;
      const value = Number(text);
      if (value > 65535) return null;
      return value === 80 ? 0 : value;
    };
    if (authority[0] === "[") {
      const close = authority.indexOf("]");
      if (close === -1) return undefined;
      host = authority.slice(1, close);
      if (host.includes("%")) return undefined;
      const rest = authority.slice(close + 1);
      if (rest !== "") {
        if (rest[0] !== ":") return undefined;
        const parsed = parsePort(rest.slice(1));
        if (parsed === null) return undefined;
        port = parsed;
      }
      try {
        return new SocketAddress({ address: host, port, family: "ipv6" });
      } catch {
        return undefined;
      }
    }
    const colon = authority.indexOf(":");
    if (colon !== -1) {
      if (authority.indexOf(":", colon + 1) !== -1) return undefined;
      host = authority.slice(0, colon);
      const parsed = parsePort(authority.slice(colon + 1));
      if (parsed === null) return undefined;
      port = parsed;
    } else {
      host = authority;
    }
    try {
      host = decodeURIComponent(host);
    } catch {
      return undefined;
    }
    const value = parseIPv4Host(host);
    if (value === null) return undefined;
    return new SocketAddress({
      address: formatIPv4(value),
      port,
      family: "ipv4",
    });
  };

  const socketAddresses = new WeakSet();
  class SocketAddress {
    #detail;

    constructor(options = {}) {
      validateObject(options, "options");
      let { family = "ipv4" } = options;
      const {
        address = family === "ipv4" ? "127.0.0.1" : "::",
        port = 0,
        flowlabel = 0,
      } = options;

      if (typeof family?.toLowerCase === "function") {
        family = family.toLowerCase();
      }
      let normalizedFamily;
      switch (family) {
        case "ipv4":
          normalizedFamily = "ipv4";
          break;
        case "ipv6":
          normalizedFamily = "ipv6";
          break;
        default:
          throw new codes.ERR_INVALID_ARG_VALUE("options.family", options.family);
      }

      validateString(address, "options.address");
      const validatedPort = validatePort(port, "options.port");
      validateUint32(flowlabel, "options.flowlabel", false);

      const canonical = op_net_canonical_ip(address, normalizedFamily === "ipv6");
      if (canonical === null) throw invalidAddress();
      this.#detail = {
        address: canonical,
        port: validatedPort,
        family: normalizedFamily,
        flowlabel: normalizedFamily === "ipv6" ? flowlabel + 0 : 0,
      };
      socketAddresses.add(this);
    }

    static isSocketAddress(value) {
      return socketAddresses.has(value);
    }

    static parse(input) {
      return parseSocketAddress(input);
    }

    get address() {
      return this.#detail.address;
    }

    get port() {
      return this.#detail.port;
    }

    get family() {
      return this.#detail.family;
    }

    get flowlabel() {
      return this.#detail.flowlabel;
    }

    [kInspect](depth, options) {
      if (depth < 0) return this;
      const opts = {
        ...options,
        depth: options.depth == null ? null : options.depth - 1,
      };
      return `SocketAddress ${inspect(this.toJSON(), opts)}`;
    }

    toJSON() {
      return {
        address: this.address,
        port: this.port,
        family: this.family,
        flowlabel: this.flowlabel,
      };
    }
  }

  const coerceSocketAddress = (address, family, name) => {
    if (SocketAddress.isSocketAddress(address)) return address;
    validateString(address, name);
    validateString(family, "family");
    return new SocketAddress({ address, family });
  };

  const blockLists = new WeakSet();
  class BlockList {
    #rules = [];

    constructor() {
      blockLists.add(this);
    }

    static isBlockList(value) {
      return blockLists.has(value);
    }

    get rules() {
      return this.#rules.slice().reverse().map((rule) => rule.text);
    }

    get size() {
      return this.#rules.length;
    }

    #addResolvedAddress(resolved) {
      const resolvedFamily = resolved.family;
      const key = addressKey(resolved.address, resolvedFamily);
      this.#rules = this.#rules.filter(
        (rule) => !(rule.kind === "Address" && rule.key === key),
      );
      this.#rules.push({
        kind: "Address",
        key,
        text: `Address: ${resolvedFamily === "ipv4" ? "IPv4" : "IPv6"} ${resolved.address}`,
      });
    }

    addAddress(address, family = "ipv4") {
      this.#addResolvedAddress(coerceSocketAddress(address, family, "address"));
    }

    addRange(start, end, family = "ipv4") {
      const startAddress = coerceSocketAddress(start, family, "start");
      const endAddress = coerceSocketAddress(end, family, "end");
      if (startAddress.family !== endAddress.family) throw invalidAddress();
      const resolvedFamily = startAddress.family;
      if (
        op_net_compare_ip(
          startAddress.address,
          endAddress.address,
          resolvedFamily === "ipv6",
        ) > 0
      ) {
        throw new codes.ERR_INVALID_ARG_VALUE("start", start, "must come before end");
      }
      this.#rules.push({
        kind: "Range",
        text: `Range: ${resolvedFamily === "ipv4" ? "IPv4" : "IPv6"} ${startAddress.address}-${endAddress.address}`,
      });
    }

    addSubnet(network, prefix, family = "ipv4") {
      const resolved = coerceSocketAddress(network, family, "network");
      const ipv6 = resolved.family === "ipv6";
      validateInt32(prefix, "prefix", 0, ipv6 ? 128 : 32);
      prefix += 0;
      const cidr = op_net_normalize_subnet(resolved.address, prefix, ipv6);
      if (cidr === null) throw invalidAddress();
      this.#rules.push({
        kind: "Subnet",
        text: `Subnet: ${ipv6 ? "IPv6" : "IPv4"} ${cidr}`,
      });
    }

    addCIDR(cidr, type) {
      if (typeof cidr !== "string") {
        throw new codes.ERR_INVALID_ARG_TYPE("cidr", "string", cidr);
      }
      const slash = cidr.lastIndexOf("/");
      const family = normalizeFamily(type);
      const address = slash === -1 ? cidr : cidr.slice(0, slash);
      const prefix = slash === -1
        ? (family === "ipv4" ? 32 : 128)
        : Number(cidr.slice(slash + 1));
      this.addSubnet(address, prefix, family);
    }

    addCIDRs(cidrs, type) {
      for (const cidr of cidrs) this.addCIDR(cidr, type);
    }

    addAddresses(addresses, family = "ipv4") {
      validateArray(addresses, "addresses");
      validateString(family, "family");
      const resolvedAddresses = [];
      for (let index = 0; index < addresses.length; index += 1) {
        const address = addresses[index];
        if (SocketAddress.isSocketAddress(address)) {
          resolvedAddresses.push(address);
          continue;
        }
        validateString(address, `addresses[${index}]`);
        resolvedAddresses.push(new SocketAddress({ address, family }));
      }
      for (const resolved of resolvedAddresses) {
        this.#addResolvedAddress(resolved);
      }
    }

    removeAddress(address, family = "ipv4") {
      const resolved = coerceSocketAddress(address, family, "address");
      const key = addressKey(resolved.address, resolved.family);
      this.#rules = this.#rules.filter(
        (rule) => !(rule.kind === "Address" && rule.key === key),
      );
    }

    removeRange(start, end, family = "ipv4") {
      const startAddress = coerceSocketAddress(start, family, "start");
      const endAddress = coerceSocketAddress(end, family, "end");
      if (startAddress.family !== endAddress.family) throw invalidAddress();
      const label = startAddress.family === "ipv4" ? "IPv4" : "IPv6";
      const text = `Range: ${label} ${startAddress.address}-${endAddress.address}`;
      this.#rules = this.#rules.filter(
        (rule) => !(rule.kind === "Range" && rule.text === text),
      );
    }

    removeSubnet(network, prefix, family = "ipv4") {
      const resolved = coerceSocketAddress(network, family, "network");
      const ipv6 = resolved.family === "ipv6";
      validateInt32(prefix, "prefix", 0, ipv6 ? 128 : 32);
      prefix += 0;
      const cidr = op_net_normalize_subnet(resolved.address, prefix, ipv6);
      if (cidr === null) throw invalidAddress();
      const text = `Subnet: ${ipv6 ? "IPv6" : "IPv4"} ${cidr}`;
      this.#rules = this.#rules.filter(
        (rule) => !(rule.kind === "Subnet" && rule.text === text),
      );
    }

    removeCIDR(cidr, type) {
      if (typeof cidr !== "string") {
        throw new codes.ERR_INVALID_ARG_TYPE("cidr", "string", cidr);
      }
      const slash = cidr.lastIndexOf("/");
      const address = slash === -1 ? cidr : cidr.slice(0, slash);
      const prefix = slash === -1 ? undefined : Number(cidr.slice(slash + 1));
      const family = normalizeFamily(type);
      this.removeSubnet(address, prefix ?? (family === "ipv4" ? 32 : 128), family);
    }

    clear() {
      this.#rules.length = 0;
    }

    toJSON() {
      return this.rules;
    }

    fromJSON(data) {
      this.clear();
      if (!Array.isArray(data)) {
        throw new codes.ERR_INVALID_ARG_TYPE("data", "Array", data);
      }
      // `rules` is newest-first, so replay in reverse to preserve the order
      // a subsequent `rules` read reports.
      for (let index = data.length - 1; index >= 0; index -= 1) {
        const line = data[index];
        if (typeof line !== "string") {
          throw new codes.ERR_INVALID_ARG_TYPE("rule", "string", line);
        }
        const match = /^(Address|Range|Subnet): (IPv4|IPv6) (.+)$/.exec(line);
        if (!match) {
          throw new codes.ERR_INVALID_ARG_VALUE("rule", line);
        }
        const family = match[2] === "IPv4" ? "ipv4" : "ipv6";
        if (match[1] === "Address") {
          this.addAddress(match[3], family);
        } else if (match[1] === "Range") {
          const dash = match[3].indexOf("-");
          if (dash === -1) {
            throw new codes.ERR_INVALID_ARG_VALUE("rule", line);
          }
          this.addRange(match[3].slice(0, dash), match[3].slice(dash + 1), family);
        } else {
          const slash = match[3].lastIndexOf("/");
          if (slash === -1) {
            throw new codes.ERR_INVALID_ARG_VALUE("rule", line);
          }
          this.addSubnet(
            match[3].slice(0, slash),
            Number(match[3].slice(slash + 1)),
            family,
          );
        }
      }
    }

    check(address, family = "ipv4") {
      let resolvedFamily;
      let resolvedAddress;
      if (SocketAddress.isSocketAddress(address)) {
        resolvedFamily = address.family;
        resolvedAddress = address.address;
      } else {
        validateString(address, "address");
        validateString(family, "family");
        try {
          const socketAddress = new SocketAddress({ address, family });
          resolvedFamily = socketAddress.family;
          resolvedAddress = socketAddress.address;
        } catch {
          return false;
        }
      }
      if (this.#rules.length === 0) return false;
      return op_net_blocklist_check(
        resolvedAddress,
        resolvedFamily === "ipv6",
        this.#rules.map((rule) => rule.text),
      );
    }

    [kInspect](depth, options) {
      if (depth < 0) return this;
      const opts = {
        ...options,
        depth: options.depth == null ? null : options.depth - 1,
      };
      return `BlockList ${inspect({ rules: this.rules }, opts)}`;
    }
  }
  BlockList.PRIVATE_RANGES = [
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "127.0.0.0/8",
    "::1/128",
    "169.254.0.0/16",
    "fe80::/10",
    "fc00::/7",
  ];

  module.exports = { BlockList, SocketAddress };
})();
