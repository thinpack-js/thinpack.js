// Shared `net.BlockList` base used by `node:net` and `node:dgram`.
// Moved verbatim from `net.js` so both capabilities share one implementation.
(() => {
  const { codes } = require("node:thinpack/internal/errors");
  const { isIPv4, isIPv6 } = require("node:thinpack/internal/net");

  const invalidAddress = () => {
    const error = new Error("Invalid socket address");
    error.code = "ERR_INVALID_ADDRESS";
    return error;
  };
  const normalizeFamily = (family) => {
    if (family === undefined) return "ipv4";
    if (family === "ipv4" || family === "ipv6") return family;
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
  const formatIPv6 = (value) => {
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
  const formatAddressValue = (value, family) => {
    if (family === "ipv4") {
      return [24n, 16n, 8n, 0n]
        .map((shift) => String((value >> shift) & 0xFFn))
        .join(".");
    }
    return formatIPv6(value);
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

    addAddress(address, type) {
      const family = normalizeFamily(type);
      const value = parseAddressValue(address, family);
      if (value === null) throw invalidAddress();
      const bits = family === "ipv4" ? 32 : 128;
      this.#rules.push({
        kind: "Address",
        family,
        start: value,
        end: value,
        prefix: bits,
        text: `Address: ${family === "ipv4" ? "IPv4" : "IPv6"} ${formatAddressValue(value, family)}`,
      });
    }

    addRange(start, end, type) {
      const family = normalizeFamily(type);
      const from = parseAddressValue(start, family);
      const to = parseAddressValue(end, family);
      if (from === null || to === null) throw invalidAddress();
      if (from > to) {
        throw new codes.ERR_INVALID_ARG_VALUE("range", `${start}-${end}`);
      }
      const bits = family === "ipv4" ? 32 : 128;
      this.#rules.push({
        kind: "Range",
        family,
        start: from,
        end: to,
        prefix: bits,
        text: `Range: ${family === "ipv4" ? "IPv4" : "IPv6"} ${formatAddressValue(from, family)}-${formatAddressValue(to, family)}`,
      });
    }

    addSubnet(net, prefix, type) {
      const family = normalizeFamily(type);
      const bits = family === "ipv4" ? 32 : 128;
      if (!Number.isInteger(prefix)) {
        throw new codes.ERR_INVALID_ARG_TYPE("prefix", "number", prefix);
      }
      if (prefix < 0 || prefix > bits) {
        throw new codes.ERR_OUT_OF_RANGE("prefix", `>= 0 && <= ${bits}`, prefix);
      }
      const value = parseAddressValue(net, family);
      if (value === null) throw invalidAddress();
      const shift = BigInt(bits - prefix);
      const start = (value >> shift) << shift;
      const end = prefix === 0 ? (1n << BigInt(bits)) - 1n : start | ((1n << shift) - 1n);
      this.#rules.push({
        kind: "Subnet",
        family,
        start,
        end,
        prefix,
        text: `Subnet: ${family === "ipv4" ? "IPv4" : "IPv6"} ${formatAddressValue(start, family)}/${prefix}`,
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

    addAddresses(addresses, type) {
      for (const address of addresses) this.addAddress(address, type);
    }

    removeAddress(address, type) {
      const family = normalizeFamily(type);
      const value = parseAddressValue(address, family);
      if (value === null) throw invalidAddress();
      this.#rules = this.#rules.filter(
        (rule) => !(rule.kind === "Address" && rule.family === family && rule.start === value),
      );
    }

    removeRange(start, end, type) {
      const family = normalizeFamily(type);
      const from = parseAddressValue(start, family);
      const to = parseAddressValue(end, family);
      if (from === null || to === null) throw invalidAddress();
      this.#rules = this.#rules.filter(
        (rule) =>
          !(rule.kind === "Range" && rule.family === family &&
            rule.start === from && rule.end === to),
      );
    }

    removeSubnet(net, prefix, type) {
      const family = normalizeFamily(type);
      const bits = family === "ipv4" ? 32 : 128;
      const value = parseAddressValue(net, family);
      if (value === null) throw invalidAddress();
      const shift = BigInt(bits - prefix);
      const start = (value >> shift) << shift;
      const end = prefix === 0 ? (1n << BigInt(bits)) - 1n : start | ((1n << shift) - 1n);
      this.#rules = this.#rules.filter(
        (rule) =>
          !(rule.kind === "Subnet" && rule.family === family &&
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

    check(address, type) {
      const family = normalizeFamily(type);
      const value = parseAddressValue(address, family);
      if (value === null) return false;
      const mapped = family === "ipv6" && (value >> 32n) === 0xFFFFn
        ? value & 0xFFFFFFFFn
        : null;
      for (const rule of this.#rules) {
        if (rule.family === family && value >= rule.start && value <= rule.end) {
          return true;
        }
        if (family === "ipv6" && rule.family === "ipv4" && mapped !== null) {
          if (mapped >= rule.start && mapped <= rule.end) return true;
        }
        if (family === "ipv4" && rule.family === "ipv6") {
          const mappedValue = (0xFFFFn << 32n) | value;
          if (mappedValue >= rule.start && mappedValue <= rule.end) return true;
        }
      }
      return false;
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

  module.exports = { BlockList };
})();
