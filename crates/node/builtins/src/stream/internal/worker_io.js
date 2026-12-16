const { codes } = require("node:thinpack/internal/errors");

class MessageChannel {
  constructor() {
    const Channel = globalThis.MessageChannel;
    if (typeof Channel === "function") {
      return new Channel();
    }
    throw new codes.ERR_NOT_IMPLEMENTED("MessageChannel");
  }
}

module.exports = { MessageChannel };
