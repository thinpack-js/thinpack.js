// Shared Node-style IP literal checks used by `node:net`, `node:dgram` and
// the internal block list (upstream `lib/internal/net.js`).
(() => {
  const isIPv4 = (value) =>
    /^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]\d|\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]\d|\d)$/.test(
      value,
    );

  const isIPv6 = (value) => {
    if (typeof value !== "string") return false;
    // Node accepts a zone identifier (`fe80::1%eth0`) whose characters may be
    // alphanumeric or `-`, `.`, `:`; it is not part of the address itself.
    const zone = value.indexOf("%");
    if (zone !== -1) {
      if (!/^[0-9A-Za-z\-.:]+$/.test(value.slice(zone + 1))) return false;
      value = value.slice(0, zone);
    }
    // A trailing dotted quad (`::ffff:127.0.0.1`) stands for the last two groups;
    // substitute plain groups so a single count rule covers both spellings.
    let text = value;
    const lastColon = value.lastIndexOf(":");
    if (lastColon !== -1 && value.indexOf(".", lastColon) !== -1) {
      const tail = value.slice(lastColon + 1);
      if (!isIPv4(tail)) return false;
      text = `${value.slice(0, lastColon + 1)}0:0`;
    }
    // `::` may compress at most one run of zero groups.
    const sections = text.split("::");
    if (sections.length > 2) return false;
    const head = sections[0] === "" ? [] : sections[0].split(":");
    const tail = sections.length === 2 && sections[1] !== "" ? sections[1].split(":") : [];
    const groups = [...head, ...tail];
    if (!groups.every((group) => /^[0-9a-fA-F]{1,4}$/.test(group))) return false;
    return sections.length === 2 ? groups.length <= 7 : groups.length === 8;
  };

  const isIP = (value) => {
    if (typeof value !== "string") return 0;
    if (isIPv4(value)) return 4;
    return isIPv6(value) ? 6 : 0;
  };

  module.exports = { isIP, isIPv4, isIPv6 };
})();
