"use strict";

// Modeled after WHATWG HTML §9.2 (Server-sent events) and Node.js/undici's
// lib/web/eventsource/.

const {
  Event,
  EventTarget,
  MessageEvent,
  ErrorEvent,
  defineEventHandler,
} = require("node:thinpack/internal/event_impl");
const { fetch } = require("node:thinpack/internal/undici");

const CONNECTING = 0;
const OPEN = 1;
const CLOSED = 2;
const DEFAULT_RECONNECTION_TIME = 3000;

function isAsciiDigits(value) {
  if (value.length === 0) return false;
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    if (code < 0x30 || code > 0x39) return false;
  }
  return true;
}

function isEventStreamContentType(headerValue) {
  if (typeof headerValue !== "string") return false;
  const semi = headerValue.indexOf(";");
  const essence = (semi === -1 ? headerValue : headerValue.slice(0, semi))
    .trim()
    .toLowerCase();
  return essence === "text/event-stream";
}

function encodeLastEventIdHeader(value) {
  // Fetch headers require ByteString; encode non-ASCII IDs as UTF-8 bytes.
  for (let i = 0; i < value.length; i++) {
    if (value.charCodeAt(i) > 0x7f) {
      const bytes = new TextEncoder().encode(value);
      let out = "";
      for (let j = 0; j < bytes.length; j++) {
        out += String.fromCharCode(bytes[j]);
      }
      return out;
    }
  }
  return value;
}

function parseUrl(url) {
  const base =
    typeof globalThis.location?.href === "string"
      ? globalThis.location.href
      : undefined;
  try {
    return base !== undefined ? new URL(url, base) : new URL(url);
  } catch (err) {
    throw new DOMException(err.message, "SyntaxError");
  }
}

function isValidEventSourceInit(init) {
  return init === undefined || init === null || typeof init === "object";
}

/**
 * Incremental WHATWG §9.2.5 / §9.2.6 Server-Sent Events parser.
 * Assumes incoming chunks were decoded with a streaming UTF-8 TextDecoder
 * (which strips a single leading UTF-8 BOM and preserves invalid bytes as U+FFFD).
 */
class EventSourceParser {
  #lineBuffer = "";
  #discardLineFeed = false;
  #data = "";
  #eventType = "";
  #lastEventIdBuffer = "";
  #onLastEventId;
  #onEvent;
  #onRetry;
  #isStopped;

  constructor({ onLastEventId, onEvent, onRetry, isStopped }) {
    this.#onLastEventId = onLastEventId;
    this.#onEvent = onEvent;
    this.#onRetry = onRetry;
    this.#isStopped = isStopped;
  }

  push(chunk) {
    let pos = 0;
    const len = chunk.length;
    while (pos < len) {
      if (this.#discardLineFeed) {
        this.#discardLineFeed = false;
        if (chunk.charCodeAt(pos) === 0x0a) {
          pos++;
          continue;
        }
      }

      let lineEnd = -1;
      for (let i = pos; i < len; i++) {
        const ch = chunk.charCodeAt(i);
        if (ch === 0x0d || ch === 0x0a) {
          lineEnd = i;
          break;
        }
      }

      if (lineEnd === -1) {
        this.#lineBuffer += chunk.slice(pos);
        return;
      }

      const line = this.#lineBuffer + chunk.slice(pos, lineEnd);
      this.#lineBuffer = "";

      if (chunk.charCodeAt(lineEnd) === 0x0d) {
        if (lineEnd + 1 < len) {
          pos = chunk.charCodeAt(lineEnd + 1) === 0x0a ? lineEnd + 2 : lineEnd + 1;
        } else {
          this.#discardLineFeed = true;
          pos = lineEnd + 1;
        }
      } else {
        pos = lineEnd + 1;
      }

      this.#processLine(line);
      if (this.#isStopped()) return;
    }
  }

  #processLine(line) {
    if (line === "") {
      this.#dispatchEvent();
      return;
    }
    if (line.charCodeAt(0) === 0x3a) {
      // Comment line starting with ':'.
      return;
    }

    const colon = line.indexOf(":");
    let field;
    let value;
    if (colon === -1) {
      field = line;
      value = "";
    } else {
      field = line.slice(0, colon);
      value = line.slice(colon + 1);
      if (value.charCodeAt(0) === 0x20) {
        value = value.slice(1);
      }
    }

    switch (field) {
      case "event":
        this.#eventType = value;
        break;
      case "data":
        this.#data += value + "\n";
        break;
      case "id":
        if (!value.includes("\0")) {
          this.#lastEventIdBuffer = value;
        }
        break;
      case "retry":
        if (isAsciiDigits(value)) {
          this.#onRetry(Math.min(Number(value), 2147483647));
        }
        break;
      default:
        break;
    }
  }

  #dispatchEvent() {
    // Commit lastEventId even when data is empty (WHATWG §9.2.6).
    this.#onLastEventId(this.#lastEventIdBuffer);

    const data = this.#data;
    const eventType = this.#eventType;
    this.#data = "";
    this.#eventType = "";

    if (data === "") return;

    const payload = data.endsWith("\n") ? data.slice(0, -1) : data;
    const type = eventType === "" ? "message" : eventType;
    this.#onEvent(type, payload);
  }
}

class EventSource extends EventTarget {
  #url;
  #origin;
  #withCredentials;
  #readyState = CONNECTING;
  #lastEventId = "";
  #reconnectionTime = DEFAULT_RECONNECTION_TIME;
  #abortController = null;
  #reconnectTimer = null;

  constructor(url, eventSourceInitDict = {}) {
    if (arguments.length < 1) {
      throw new TypeError(
        "EventSource constructor: At least 1 argument required, but only 0 present.",
      );
    }
    const urlString = String(url);
    const urlRecord = parseUrl(urlString);
    if (!isValidEventSourceInit(eventSourceInitDict)) {
      throw new TypeError(
        "EventSource constructor: Expected eventSourceInitDict to be an object.",
      );
    }
    super();
    this.#url = urlRecord.href;
    this.#origin = urlRecord.origin;
    this.#withCredentials = Boolean(eventSourceInitDict?.withCredentials);
    this.#connect();
  }

  get readyState() {
    if (!(#readyState in this)) throw new TypeError("Illegal invocation");
    return this.#readyState;
  }

  get url() {
    if (!(#readyState in this)) throw new TypeError("Illegal invocation");
    return this.#url;
  }

  get withCredentials() {
    if (!(#readyState in this)) throw new TypeError("Illegal invocation");
    return this.#withCredentials;
  }

  close() {
    if (!(#readyState in this)) throw new TypeError("Illegal invocation");
    this.#readyState = CLOSED;
    if (this.#reconnectTimer !== null) {
      clearTimeout(this.#reconnectTimer);
      this.#reconnectTimer = null;
    }
    if (this.#abortController !== null) {
      const controller = this.#abortController;
      this.#abortController = null;
      controller.abort();
    }
  }

  async #connect() {
    if (this.#readyState === CLOSED) return;
    this.#readyState = CONNECTING;

    const controller = new AbortController();
    this.#abortController = controller;

    const headers = {
      Accept: "text/event-stream",
      "Cache-Control": "no-store",
    };
    if (this.#lastEventId.length > 0) {
      headers["Last-Event-ID"] = encodeLastEventIdHeader(this.#lastEventId);
    }

    let response;
    try {
      response = await fetch(this.#url, {
        method: "GET",
        headers,
        credentials: this.#withCredentials ? "include" : "same-origin",
        cache: "no-store",
        redirect: "follow",
        signal: controller.signal,
      });
    } catch (err) {
      if (this.#readyState === CLOSED || controller.signal.aborted) return;
      this.#reestablishConnection(err);
      return;
    } finally {
      // Flush the streaming TextDecoder so its native encoding_rs resource in
      // OpState is always released on abort, close, or read errors.
      try {
        decoder.decode();
      } catch {}
    }

    if (this.#readyState === CLOSED || controller.signal.aborted) {
      response.body?.cancel?.().catch(() => {});
      return;
    }

    if (response.status !== 200) {
      response.body?.cancel?.().catch(() => {});
      this.#failConnection(`EventSource's response has a status of ${response.status}.`);
      return;
    }

    const contentType = response.headers.get("content-type");
    if (!isEventStreamContentType(contentType)) {
      response.body?.cancel?.().catch(() => {});
      this.#failConnection(
        `EventSource's response has a Content-Type specifying an unsupported type: ${contentType}.`,
      );
      return;
    }

    let origin = this.#origin;
    if (response.url) {
      try {
        origin = new URL(response.url).origin;
      } catch {
        // Retain initial origin if response.url cannot be parsed.
      }
    }

    this.#readyState = OPEN;
    this.dispatchEvent(new Event("open"));
    if (this.#readyState === CLOSED || controller.signal.aborted) {
      response.body?.cancel?.().catch(() => {});
      return;
    }

    if (!response.body) {
      this.#reestablishConnection();
      return;
    }

    const decoder = new TextDecoder("utf-8");
    const parser = new EventSourceParser({
      onLastEventId: (id) => {
        this.#lastEventId = id;
      },
      onEvent: (type, data) => {
        this.dispatchEvent(
          new MessageEvent(type, {
            data,
            origin,
            lastEventId: this.#lastEventId,
          }),
        );
      },
      onRetry: (delay) => {
        this.#reconnectionTime = delay;
      },
      isStopped: () => this.#readyState === CLOSED || controller.signal.aborted,
    });

    const reader = response.body.getReader();
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (this.#readyState === CLOSED || controller.signal.aborted) {
          reader.cancel().catch(() => {});
          return;
        }
        if (done) {
          parser.push(decoder.decode());
          break;
        }
        parser.push(decoder.decode(value, { stream: true }));
        if (this.#readyState === CLOSED || controller.signal.aborted) {
          reader.cancel().catch(() => {});
          return;
        }
      }
    } catch (err) {
      if (this.#readyState === CLOSED || controller.signal.aborted) return;
      this.#reestablishConnection(err);
      return;
    } finally {
      // Flush the streaming TextDecoder so its native encoding_rs resource in
      // OpState is always released on abort, close, or read errors.
      try {
        decoder.decode();
      } catch {}
    }

    if (this.#readyState !== CLOSED && !controller.signal.aborted) {
      this.#reestablishConnection();
    }
  }

  #reestablishConnection(error) {
    this.#abortController = null;
    if (this.#readyState === CLOSED) return;
    this.#readyState = CONNECTING;
    const event =
      error !== undefined
        ? new ErrorEvent("error", {
            message: error?.message ?? String(error),
            error,
          })
        : new Event("error");
    this.dispatchEvent(event);
    if (this.#readyState !== CONNECTING) return;
    this.#reconnectTimer = setTimeout(() => {
      this.#reconnectTimer = null;
      if (this.#readyState !== CONNECTING) return;
      this.#connect();
    }, this.#reconnectionTime);
  }

  #failConnection(message) {
    this.#abortController = null;
    if (this.#reconnectTimer !== null) {
      clearTimeout(this.#reconnectTimer);
      this.#reconnectTimer = null;
    }
    if (this.#readyState === CLOSED) return;
    this.#readyState = CLOSED;
    this.dispatchEvent(new ErrorEvent("error", { message }));
  }
}

const constantDescriptor = (value) => ({
  value,
  writable: false,
  enumerable: true,
  configurable: false,
});

Object.defineProperties(EventSource, {
  CONNECTING: constantDescriptor(CONNECTING),
  OPEN: constantDescriptor(OPEN),
  CLOSED: constantDescriptor(CLOSED),
});

Object.defineProperties(EventSource.prototype, {
  CONNECTING: constantDescriptor(CONNECTING),
  OPEN: constantDescriptor(OPEN),
  CLOSED: constantDescriptor(CLOSED),
  url: { enumerable: true },
  withCredentials: { enumerable: true },
  readyState: { enumerable: true },
  close: { enumerable: true },
  [Symbol.toStringTag]: {
    value: "EventSource",
    writable: false,
    enumerable: false,
    configurable: true,
  },
});

defineEventHandler(EventSource.prototype, "open");
defineEventHandler(EventSource.prototype, "message");
defineEventHandler(EventSource.prototype, "error");

module.exports = { EventSource };
