// Shared `net.SocketAddress` and `net.BlockList` implementation used by
// `node:net` and `node:dgram` (the latter uses `BlockList` only).
(() => {
  const { codes } = require("node:thinpack/internal/errors");
  const { isIPv4, isIPv6 } = require("node:thinpack/internal/net");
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
  const parseIPv4Value = (address) => {
    if (typeof address !== "string" || !isIPv4(address)) return null;
    let value = 0n;
    for (const part of address.split(".")) {
      value = (value << 8n) | BigInt(Number(part));
    }
    return value;
  };
  const parseIPv6Value = (address) => {
    if (typeof address !== "string") return null;
    const zone = address.indexOf("%");
    if (zone !== -1) address = address.slice(0, zone);
    let text = address;
    const lastColon = text.lastIndexOf(":");
    if (lastColon !== -1 && text.indexOf(".", lastColon) !== -1) {
      const tail = parseIPv4Value(text.slice(lastColon + 1));
      if (tail === null) return null;
      const high = ((tail >> 16n) & 0xFFFFn).toString(16);
      const low = (tail & 0xFFFFn).toString(16);
      text = `${text.slice(0, lastColon + 1)}${high}:${low}`;
    }
    if (!isIPv6(text)) return null;
    const sections = text.split("::");
    if (sections.length > 2) return null;
    let groups;
    if (sections.length === 2) {
      const head = sections[0] === "" ? [] : sections[0].split(":");
      const tail = sections[1] === "" ? [] : sections[1].split(":");
      const zeros = 8 - head.length - tail.length;
      if (zeros < 1) return null;
      groups = [...head, ...Array(zeros).fill("0"), ...tail];
    } else {
      groups = text.split(":");
      if (groups.length !== 8) return null;
    }
    let value = 0n;
    for (const group of groups) {
      if (!/^[0-9a-fA-F]{1,4}$/.test(group)) return null;
      value = (value << 16n) | BigInt(Number.parseInt(group, 16));
    }
    return value;
  };
  const parseAddressValue = (address, family) =>
    family === "ipv6" ? parseIPv6Value(address) : parseIPv4Value(address);
  const formatIPv4 = (value) =>
    [24n, 16n, 8n, 0n]
      .map((shift) => String((value >> shift) & 0xFFn))
      .join(".");
  const formatIPv6 = (value) => {
    const high = value >> 32n;
    if (high === 0xFFFFn) return `::ffff:${formatIPv4(value & 0xFFFFFFFFn)}`;
    if (high === 0n && ((value >> 16n) & 0xFFFFn) !== 0n) {
      return `::${formatIPv4(value & 0xFFFFFFFFn)}`;
    }
    const groups = [];
    for (let index = 7; index >= 0; index -= 1) {
      groups.push(Number((value >> BigInt(index * 16)) & 0xFFFFn).toString(16));
    }
    let bestStart = -1;
    let bestLength = 1;
    for (let index = 0; index < 8; ) {
      if (groups[index] !== "0") {
        index += 1;
        continue;
      }
      let end = index;
      while (end < 8 && groups[end] === "0") end += 1;
      if (end - index > bestLength) {
        bestStart = index;
        bestLength = end - index;
      }
      index = end;
    }
    if (bestStart === -1) return groups.join(":");
    const head = groups.slice(0, bestStart).join(":");
    const tail = groups.slice(bestStart + bestLength).join(":");
    return `${head}::${tail}`;
  };
  const formatAddressValue = (value, family) =>
    family === "ipv4" ? formatIPv4(value) : formatIPv6(value);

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
      address: formatIPv4(BigInt(value)),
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

      const value = parseAddressValue(address, normalizedFamily);
      if (value === null) throw invalidAddress();
      this.#detail = {
        address: formatAddressValue(value, normalizedFamily),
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
      const value = parseAddressValue(resolved.address, resolvedFamily);
      if (value === null) throw invalidAddress();
      const bits = resolvedFamily === "ipv4" ? 32 : 128;
      const addressKey = resolvedFamily === "ipv4"
        ? (0xFFFFn << 32n) | value
        : value;
      this.#rules = this.#rules.filter(
        (rule) => !(rule.kind === "Address" && rule.addressKey === addressKey),
      );
      this.#rules.push({
        kind: "Address",
        family: resolvedFamily,
        start: value,
        end: value,
        prefix: bits,
        addressKey,
        text: `Address: ${resolvedFamily === "ipv4" ? "IPv4" : "IPv6"} ${formatAddressValue(value, resolvedFamily)}`,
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
      const from = parseAddressValue(startAddress.address, resolvedFamily);
      const to = parseAddressValue(endAddress.address, resolvedFamily);
      if (from === null || to === null) throw invalidAddress();
      if (from > to) {
        throw new codes.ERR_INVALID_ARG_VALUE("start", start, "must come before end");
      }
      const bits = resolvedFamily === "ipv4" ? 32 : 128;
      this.#rules.push({
        kind: "Range",
        family: resolvedFamily,
        start: from,
        end: to,
        prefix: bits,
        text: `Range: ${resolvedFamily === "ipv4" ? "IPv4" : "IPv6"} ${formatAddressValue(from, resolvedFamily)}-${formatAddressValue(to, resolvedFamily)}`,
      });
    }

    addSubnet(network, prefix, family = "ipv4") {
      const resolved = coerceSocketAddress(network, family, "network");
      const resolvedFamily = resolved.family;
      const bits = resolvedFamily === "ipv4" ? 32 : 128;
      validateInt32(prefix, "prefix", 0, bits);
      prefix += 0;
      const value = parseAddressValue(resolved.address, resolvedFamily);
      if (value === null) throw invalidAddress();
      const shift = BigInt(bits - prefix);
      const start = (value >> shift) << shift;
      const end = prefix === 0 ? (1n << BigInt(bits)) - 1n : start | ((1n << shift) - 1n);
      this.#rules.push({
        kind: "Subnet",
        family: resolvedFamily,
        start,
        end,
        prefix,
        text: `Subnet: ${resolvedFamily === "ipv4" ? "IPv4" : "IPv6"} ${formatAddressValue(start, resolvedFamily)}/${prefix}`,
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
      const resolvedFamily = resolved.family;
      const value = parseAddressValue(resolved.address, resolvedFamily);
      if (value === null) throw invalidAddress();
      const addressKey = resolvedFamily === "ipv4"
        ? (0xFFFFn << 32n) | value
        : value;
      this.#rules = this.#rules.filter(
        (rule) => !(rule.kind === "Address" && rule.addressKey === addressKey),
      );
    }

    removeRange(start, end, family = "ipv4") {
      const startAddress = coerceSocketAddress(start, family, "start");
      const endAddress = coerceSocketAddress(end, family, "end");
      if (startAddress.family !== endAddress.family) throw invalidAddress();
      const resolvedFamily = startAddress.family;
      const from = parseAddressValue(startAddress.address, resolvedFamily);
      const to = parseAddressValue(endAddress.address, resolvedFamily);
      if (from === null || to === null) throw invalidAddress();
      this.#rules = this.#rules.filter(
        (rule) =>
          !(rule.kind === "Range" && rule.family === resolvedFamily &&
            rule.start === from && rule.end === to),
      );
    }

    removeSubnet(network, prefix, family = "ipv4") {
      const resolved = coerceSocketAddress(network, family, "network");
      const resolvedFamily = resolved.family;
      const bits = resolvedFamily === "ipv4" ? 32 : 128;
      validateInt32(prefix, "prefix", 0, bits);
      prefix += 0;
      const value = parseAddressValue(resolved.address, resolvedFamily);
      if (value === null) throw invalidAddress();
      const shift = BigInt(bits - prefix);
      const start = (value >> shift) << shift;
      const end = prefix === 0 ? (1n << BigInt(bits)) - 1n : start | ((1n << shift) - 1n);
      this.#rules = this.#rules.filter(
        (rule) =>
          !(rule.kind === "Subnet" && rule.family === resolvedFamily &&
            rule.start === start && rule.end === end),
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
      const value = parseAddressValue(resolvedAddress, resolvedFamily);
      if (value === null) return false;
      const mapped = resolvedFamily === "ipv6" && (value >> 32n) === 0xFFFFn
        ? value & 0xFFFFFFFFn
        : null;
      for (const rule of this.#rules) {
        if (rule.family === resolvedFamily && value >= rule.start && value <= rule.end) {
          return true;
        }
        if (resolvedFamily === "ipv6" && rule.family === "ipv4" && mapped !== null) {
          if (mapped >= rule.start && mapped <= rule.end) return true;
        }
        if (resolvedFamily === "ipv4" && rule.family === "ipv6") {
          const mappedValue = (0xFFFFn << 32n) | value;
          if (mappedValue >= rule.start && mappedValue <= rule.end) return true;
        }
      }
      return false;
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
