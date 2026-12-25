(() => {
  const { Buffer } = require("node:buffer");

  const collect = async (stream) => {
    const chunks = [];
    for await (const chunk of stream) {
      if (typeof chunk === "string") {
        chunks.push(Buffer.from(chunk));
      } else if (Buffer.isBuffer(chunk) || chunk instanceof Uint8Array) {
        chunks.push(chunk);
      } else if (ArrayBuffer.isView(chunk)) {
        chunks.push(Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength));
      } else {
        chunks.push(Buffer.from(chunk));
      }
    }
    if (chunks.length === 0) return Buffer.alloc(0);
    return Buffer.concat(chunks);
  };

  const buffer = (stream) => collect(stream);
  const arrayBuffer = async (stream) => {
    const chunks = [];
    for await (const chunk of stream) {
      if (typeof chunk === "string") {
        chunks.push(Buffer.from(chunk));
      } else if (Buffer.isBuffer(chunk) || chunk instanceof Uint8Array) {
        chunks.push(chunk);
      } else if (ArrayBuffer.isView(chunk)) {
        chunks.push(Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength));
      } else {
        chunks.push(Buffer.from(chunk));
      }
    }
    if (chunks.length === 0) return new ArrayBuffer(0);
    if (chunks.length === 1) {
      const only = chunks[0];
      return only.buffer.slice(only.byteOffset, only.byteOffset + only.byteLength);
    }
    const bytes = Buffer.concat(chunks);
    if (bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength) {
      return bytes.buffer;
    }
    return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
  };
  const text = async (stream) => (await collect(stream)).toString("utf8");
  const json = async (stream) => JSON.parse(await text(stream));
  const blob = async (stream) => new Blob([await collect(stream)]);

  module.exports = { buffer, arrayBuffer, text, json, blob };
})();
