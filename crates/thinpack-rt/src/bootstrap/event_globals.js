// Adapted from Node.js v26.13.1 lib/internal/event_target.js
// (https://github.com/nodejs/node, MIT). The listener table stays behind
// symbols owned by this module; the internal adapter only re-exports what
// node:events needs to read it.
//
// Copyright Joyent, Inc. and other Node contributors.
//
// Permission is hereby granted, free of charge, to any person obtaining a
// copy of this software and associated documentation files (the
// "Software"), to deal in the Software without restriction, including
// without limitation the rights to use, copy, modify, merge, publish,
// distribute, sublicense, and/or sell copies of the Software, and to permit
// persons to whom the Software is furnished to do so, subject to the
// following conditions:
//
// The above copyright notice and this permission notice shall be included
// in all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
// OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
// MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN
// NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
// DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
// OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE
// USE OR OTHER DEALINGS IN THE SOFTWARE.

(() => {
  const kEvents = Symbol("kEvents");
  const kHandlers = Symbol("kHandlers");
  const kTarget = Symbol("kTarget");
  const kIsBeingDispatched = Symbol("kIsBeingDispatched");
  const kTrustEvent = Symbol("kTrustEvent");
  const kStop = Symbol("kStop");
  const kStopPropagation = Symbol("kStopPropagation");
  const kType = Symbol("type");
  const kDetail = Symbol("detail");
  const kDefaultPrevented = Symbol("defaultPrevented");
  const kBubbles = Symbol("bubbles");
  const kCancelable = Symbol("cancelable");
  const kComposed = Symbol("composed");
  const kTimeStamp = Symbol("timeStamp");
  const kInPassiveListener = Symbol("kInPassiveListener");
  const kWeakHandler = Symbol("kWeak");
  const kResistStopPropagation = Symbol("kResistStopPropagation");
  const kMessageEventInit = Symbol("MessageEventInit");
  const kCloseEventInit = Symbol("CloseEventInit");
  const kIsEventTarget = Symbol.for("nodejs.event_target");
  const kMaxEventTargetListeners = Symbol.for("nodejs.event_target.max_listeners");
  const kMaxEventTargetListenersWarned =
    Symbol.for("nodejs.event_target.max_listeners_warned");
  const kDefaultMaxListeners =
    Symbol.for("nodejs.event_target.default_max_listeners");
  const kInspect = Symbol.for("nodejs.util.inspect.custom");

  const kFlagOnce = 1 << 0;
  const kFlagCapture = 1 << 1;
  const kFlagPassive = 1 << 2;
  const kFlagResistStopPropagation = 1 << 3;
  const kFlagRemoved = 1 << 4;
  const kFlagWeak = 1 << 5;

  const kEmptyObject = Object.freeze({ __proto__: null });

  let inspectValue;
  const inspect = (value, options) => {
    inspectValue ??= require("node:thinpack/internal/util/inspect").inspect;
    return inspectValue(value, options);
  };

  const invalidArgType = (name, expected, actual) => {
    const type = name.includes(".") ? "property" : "argument";
    const error = new TypeError(
      `The "${name}" ${type} must be ${expected}. Received ${String(actual)}`,
    );
    error.code = "ERR_INVALID_ARG_TYPE";
    return error;
  };

  const missingArgs = (...names) => {
    const quoted = names.map((name) => `"${name}"`);
    const joined = quoted.length <= 1
      ? quoted.join("")
      : `${quoted.slice(0, -1).join(", ")} and ${quoted[quoted.length - 1]}`;
    const error = new TypeError(
      `The ${joined} argument${names.length > 1 ? "s" : ""} must be specified`,
    );
    error.code = "ERR_MISSING_ARGS";
    return error;
  };

  const invalidThis = (type) => {
    const error = new TypeError(`Value of "this" must be of type ${type}`);
    error.code = "ERR_INVALID_THIS";
    return error;
  };

  const emitWarning = (warning) => {
    globalThis.process.emitWarning(warning);
  };

  const emitUncaughtException = (error) => {
    globalThis.process.nextTick(() => {
      throw error;
    });
  };

  const addCatch = (promise) => {
    const then = promise?.then;
    if (typeof then === "function") {
      then.call(promise, undefined, (error) => {
        emitUncaughtException(error);
      });
    }
  };

  const isEvent = (value) => typeof value?.[kType] === "string";

  class Event {
    constructor(type, options = undefined) {
      if (arguments.length === 0) throw missingArgs("type");
      if (options !== undefined && options !== null) {
        if (typeof options !== "object" || Array.isArray(options)) {
          throw invalidArgType("options", "object", options);
        }
      }
      this[kType] = `${type}`;
      this[kTarget] = null;
      this[kIsBeingDispatched] = false;
      this[kStop] = false;
      this[kStopPropagation] = false;
      this[kInPassiveListener] = false;
      this[kTrustEvent] = Boolean(options?.[kTrustEvent]);
      this[kBubbles] = Boolean(options?.bubbles);
      this[kCancelable] = Boolean(options?.cancelable);
      this[kComposed] = Boolean(options?.composed);
      this[kDefaultPrevented] = false;
      this[kTimeStamp] = Date.now();
    }

    get target() {
      if (!isEvent(this)) throw invalidThis("Event");
      return this[kTarget];
    }

    get currentTarget() {
      if (!isEvent(this)) throw invalidThis("Event");
      return this[kIsBeingDispatched] ? this[kTarget] : null;
    }

    get srcElement() {
      if (!isEvent(this)) throw invalidThis("Event");
      return this[kTarget];
    }

    get type() {
      if (!isEvent(this)) throw invalidThis("Event");
      return this[kType];
    }

    get cancelable() {
      if (!isEvent(this)) throw invalidThis("Event");
      return this[kCancelable];
    }

    get defaultPrevented() {
      if (!isEvent(this)) throw invalidThis("Event");
      return this[kCancelable] && this[kDefaultPrevented];
    }

    get timeStamp() {
      if (!isEvent(this)) throw invalidThis("Event");
      return this[kTimeStamp];
    }

    composedPath() {
      if (!isEvent(this)) throw invalidThis("Event");
      return this[kIsBeingDispatched] ? [this[kTarget]] : [];
    }

    get returnValue() {
      if (!isEvent(this)) throw invalidThis("Event");
      return !this[kCancelable] || !this[kDefaultPrevented];
    }

    set returnValue(value) {
      if (!isEvent(this)) throw invalidThis("Event");
      if (!value) this.preventDefault();
    }

    get bubbles() {
      if (!isEvent(this)) throw invalidThis("Event");
      return this[kBubbles];
    }

    get composed() {
      if (!isEvent(this)) throw invalidThis("Event");
      return this[kComposed];
    }

    get eventPhase() {
      if (!isEvent(this)) throw invalidThis("Event");
      return this[kIsBeingDispatched] ? Event.AT_TARGET : Event.NONE;
    }

    get cancelBubble() {
      if (!isEvent(this)) throw invalidThis("Event");
      return this[kStopPropagation];
    }

    set cancelBubble(value) {
      if (!isEvent(this)) throw invalidThis("Event");
      if (value) this[kStopPropagation] = true;
    }

    get isTrusted() {
      return this[kTrustEvent];
    }

    initEvent(type, bubbles = false, cancelable = false) {
      if (!isEvent(this)) throw invalidThis("Event");
      if (arguments.length === 0) throw missingArgs("type");
      if (this[kIsBeingDispatched]) return;
      this[kType] = `${type}`;
      this[kBubbles] = Boolean(bubbles);
      this[kCancelable] = Boolean(cancelable);
    }

    preventDefault() {
      if (!isEvent(this)) throw invalidThis("Event");
      if (!this[kCancelable] || this[kInPassiveListener]) return;
      this[kDefaultPrevented] = true;
    }

    stopPropagation() {
      if (!isEvent(this)) throw invalidThis("Event");
      this[kStopPropagation] = true;
    }

    stopImmediatePropagation() {
      if (!isEvent(this)) throw invalidThis("Event");
      this[kStopPropagation] = true;
      this[kStop] = true;
    }

    [kInspect](depth, options) {
      if (typeof this?.[kType] !== "string") throw invalidThis("Event");
      const name = this.constructor.name;
      if (depth < 0) return name;
      const opts = {
        ...options,
        depth: Number.isInteger(options?.depth) ? options.depth - 1 : options?.depth,
      };
      return `${name} ${inspect({
        type: this[kType],
        defaultPrevented: this[kDefaultPrevented],
        cancelable: this[kCancelable],
        timeStamp: this[kTimeStamp],
      }, opts)}`;
    }
  }

  Object.defineProperties(Event, {
    NONE: { value: 0, writable: false, configurable: false, enumerable: true },
    CAPTURING_PHASE: { value: 1, writable: false, configurable: false, enumerable: true },
    AT_TARGET: { value: 2, writable: false, configurable: false, enumerable: true },
    BUBBLING_PHASE: { value: 3, writable: false, configurable: false, enumerable: true },
  });

  const enumerable = (value) => ({
    __proto__: null,
    writable: true,
    enumerable: true,
    configurable: true,
    value,
  });

  function makeEnumerable(prototype, names, configurable = true) {
    const descriptors = Object.getOwnPropertyDescriptors(prototype);
    for (const name of names) {
      const descriptor = descriptors[name];
      descriptor.enumerable = true;
      descriptor.configurable = configurable;
      Object.defineProperty(prototype, name, descriptor);
    }
  }

  makeEnumerable(Event.prototype, [
    "target",
    "currentTarget",
    "srcElement",
    "type",
    "cancelable",
    "defaultPrevented",
    "timeStamp",
    "composedPath",
    "returnValue",
    "bubbles",
    "composed",
    "eventPhase",
    "cancelBubble",
    "initEvent",
    "preventDefault",
    "stopPropagation",
    "stopImmediatePropagation",
  ]);
  makeEnumerable(Event.prototype, ["isTrusted"], false);
  Object.defineProperty(Event.prototype, Symbol.toStringTag, {
    __proto__: null,
    writable: false,
    enumerable: false,
    configurable: true,
    value: "Event",
  });

  class CustomEvent extends Event {
    constructor(type, options = kEmptyObject) {
      if (arguments.length === 0) throw missingArgs("type");
      super(type, options);
      this[kDetail] = options?.detail ?? null;
    }

    get detail() {
      if (!isEvent(this) || this[kDetail] === undefined) {
        throw invalidThis("CustomEvent");
      }
      return this[kDetail];
    }
  }

  makeEnumerable(CustomEvent.prototype, ["detail"]);
  Object.defineProperty(CustomEvent.prototype, Symbol.toStringTag, {
    __proto__: null,
    writable: false,
    enumerable: false,
    configurable: true,
    value: "CustomEvent",
  });

  // Web IDL conversion helpers and the MessageEvent, CloseEvent and ErrorEvent
  // classes are ported from Node.js v26.13.1 deps/undici/undici.js
  // (lib/web/webidl/index.js and lib/web/websocket/events.js, MIT,
  // https://github.com/nodejs/node). Keeping them here lets the event globals
  // exist without the fetch capability and lets WebSocket reuse the same
  // classes.
  const UNDEFINED = 1;
  const BOOLEAN = 2;
  const STRING = 3;
  const SYMBOL = 4;
  const NUMBER = 5;
  const BIGINT = 6;
  const NULL = 7;
  const OBJECT = 8;
  const functionHasInstance = Function.call.bind(
    Function.prototype[Symbol.hasInstance],
  );
  const kConstruct = Symbol("kConstruct");
  const kEnumerableProperty = { __proto__: null, enumerable: true };

  const webidl = {
    converters: {},
    util: {},
    errors: {},
    is: {},
    attributes: { Clamp: 1 },
  };

  webidl.errors.exception = (message) =>
    new TypeError(`${message.header}: ${message.message}`);

  webidl.brandCheck = (value, check) => {
    if (!check(value)) {
      const error = new TypeError("Illegal invocation");
      error.code = "ERR_INVALID_THIS";
      throw error;
    }
  };

  webidl.argumentLengthCheck = ({ length }, min, context) => {
    if (length < min) {
      throw webidl.errors.exception({
        header: context,
        message:
          `${min} argument${min !== 1 ? "s" : ""} required, but` +
          `${length ? " only" : ""} ${length} found.`,
      });
    }
  };

  webidl.util.Type = (value) => {
    switch (typeof value) {
      case "undefined":
        return UNDEFINED;
      case "boolean":
        return BOOLEAN;
      case "string":
        return STRING;
      case "symbol":
        return SYMBOL;
      case "number":
        return NUMBER;
      case "bigint":
        return BIGINT;
      case "function":
      case "object":
        return value === null ? NULL : OBJECT;
    }
  };

  webidl.util.TypeValueToString = (value) => {
    switch (webidl.util.Type(value)) {
      case UNDEFINED: return "Undefined";
      case BOOLEAN: return "Boolean";
      case STRING: return "String";
      case SYMBOL: return "Symbol";
      case NUMBER: return "Number";
      case BIGINT: return "BigInt";
      case NULL: return "Null";
      case OBJECT: return "Object";
    }
  };

  webidl.util.Stringify = (value) => {
    switch (webidl.util.Type(value)) {
      case SYMBOL:
        return `Symbol(${value.description})`;
      case OBJECT:
        return inspect(value);
      case STRING:
        return `"${value}"`;
      case BIGINT:
        return `${value}n`;
      default:
        return `${value}`;
    }
  };

  webidl.util.markAsUncloneable = (value) => {
    if (value === null ||
        (typeof value !== "object" && typeof value !== "function")) {
      throw new TypeError("The argument 'value' must be an object");
    }
    globalThis.__thinpack_uncloneable.add(value);
  };

  webidl.util.IntegerPart = (value) => {
    const result = Math.floor(Math.abs(value));
    return value < 0 ? -1 * result : result;
  };

  webidl.util.HasFlag = (flags, attributes) =>
    typeof flags === "number" && (flags & attributes) === attributes;

  webidl.util.ConvertToInt = (value, bitLength, signedness, flags) => {
    const upperBound = 2 ** bitLength - 1;
    let x = Number(value);
    if (x === 0) x = 0;
    if (!Number.isNaN(x) && webidl.util.HasFlag(flags, webidl.attributes.Clamp)) {
      x = Math.min(Math.max(x, 0), upperBound);
      if (Math.floor(x) % 2 === 0) return Math.floor(x);
      return Math.ceil(x);
    }
    if (Number.isNaN(x) || (x === 0 && Object.is(0, x)) ||
        x === Number.POSITIVE_INFINITY || x === Number.NEGATIVE_INFINITY) {
      return 0;
    }
    x = webidl.util.IntegerPart(x);
    return x % 2 ** bitLength;
  };

  webidl.converters.DOMString = (value, prefix, argument) => {
    if (typeof value === "symbol") {
      throw webidl.errors.exception({
        header: prefix,
        message: `${argument} is a symbol, which cannot be converted to a DOMString.`,
      });
    }
    return String(value);
  };

  webidl.converters.USVString = (value) => {
    if (typeof value === "string") return value.toWellFormed();
    return `${value}`.toWellFormed();
  };

  webidl.converters.boolean = (value) => Boolean(value);
  webidl.converters.any = (value) => value;

  webidl.converters["unsigned long"] = (value) =>
    webidl.util.ConvertToInt(value, 32, "unsigned", 0);
  webidl.converters["unsigned short"] = (value, _prefix, _argument, flags) =>
    webidl.util.ConvertToInt(value, 16, "unsigned", flags);

  webidl.interfaceConverter = (typeCheck, name) =>
    (value, prefix, argument) => {
      if (!typeCheck(value)) {
        throw webidl.errors.exception({
          header: prefix,
          message:
            `Expected ${argument} ("${webidl.util.Stringify(value)}") ` +
            `to be an instance of ${name}.`,
        });
      }
      return value;
    };

  webidl.nullableConverter = (converter) =>
    (value, prefix, argument) =>
      value === null ? value : converter(value, prefix, argument);

  webidl.sequenceConverter = (converter) => (value, prefix, argument) => {
    if (webidl.util.Type(value) !== OBJECT) {
      throw webidl.errors.exception({
        header: prefix,
        message: `${argument} (${webidl.util.Stringify(value)}) is not iterable.`,
      });
    }
    const method = value?.[Symbol.iterator]?.();
    if (method === undefined || typeof method.next !== "function") {
      throw webidl.errors.exception({
        header: prefix,
        message: `${argument} is not iterable.`,
      });
    }
    const sequence = [];
    let index = 0;
    while (true) {
      const { done, value: item } = method.next();
      if (done) break;
      sequence.push(converter(item, prefix, `${argument}[${index++}]`));
    }
    return sequence;
  };

  webidl.dictionaryConverter = (converters) => {
    converters.sort((a, b) => (a.key > b.key) - (a.key < b.key));
    return (dictionary, prefix, argument) => {
      const dict = {};
      if (dictionary != null && webidl.util.Type(dictionary) !== OBJECT) {
        throw webidl.errors.exception({
          header: prefix,
          message: `Expected ${dictionary} to be one of: Null, Undefined, Object.`,
        });
      }
      for (const options of converters) {
        const { key, defaultValue, required, converter } = options;
        if (required === true) {
          if (dictionary == null || !Object.hasOwn(dictionary, key)) {
            throw webidl.errors.exception({
              header: prefix,
              message: `Missing required key "${key}".`,
            });
          }
        }
        let value = dictionary?.[key];
        const hasDefault = defaultValue !== undefined;
        if (hasDefault && value === undefined) value = defaultValue();
        if (required || hasDefault || value !== undefined) {
          value = converter(value, prefix, `${argument}.${key}`);
          if (options.allowedValues &&
              !options.allowedValues.includes(value)) {
            throw webidl.errors.exception({
              header: prefix,
              message:
                `${value} is not an accepted type. Expected one of ` +
                `${options.allowedValues.join(", ")}.`,
            });
          }
          dict[key] = value;
        }
      }
      return dict;
    };
  };

  const lazyGlobalAssertion = (name) => {
    let constructor;
    return (value) => {
      if (value === null ||
          (typeof value !== "object" && typeof value !== "function")) {
        return false;
      }
      constructor ??= globalThis[name];
      return typeof constructor === "function" &&
        functionHasInstance(constructor, value);
    };
  };

  webidl.is.MessagePort = lazyGlobalAssertion("MessagePort");
  webidl.converters.MessagePort = webidl.interfaceConverter(
    webidl.is.MessagePort,
    "MessagePort",
  );
  webidl.converters["sequence<MessagePort>"] = webidl.sequenceConverter(
    webidl.converters.MessagePort,
  );

  const eventInit = [
    {
      key: "bubbles",
      converter: webidl.converters.boolean,
      defaultValue: () => false,
    },
    {
      key: "cancelable",
      converter: webidl.converters.boolean,
      defaultValue: () => false,
    },
    {
      key: "composed",
      converter: webidl.converters.boolean,
      defaultValue: () => false,
    },
  ];

  webidl.converters.MessageEventInit = webidl.dictionaryConverter([
    ...eventInit,
    {
      key: "data",
      converter: webidl.converters.any,
      defaultValue: () => null,
    },
    {
      key: "origin",
      converter: webidl.converters.USVString,
      defaultValue: () => "",
    },
    {
      key: "lastEventId",
      converter: webidl.converters.DOMString,
      defaultValue: () => "",
    },
    {
      key: "source",
      converter: webidl.nullableConverter(webidl.converters.MessagePort),
      defaultValue: () => null,
    },
    {
      key: "ports",
      converter: webidl.converters["sequence<MessagePort>"],
      defaultValue: () => [],
    },
  ]);

  webidl.converters.CloseEventInit = webidl.dictionaryConverter([
    ...eventInit,
    {
      key: "wasClean",
      converter: webidl.converters.boolean,
      defaultValue: () => false,
    },
    {
      key: "code",
      converter: webidl.converters["unsigned short"],
      defaultValue: () => 0,
    },
    {
      key: "reason",
      converter: webidl.converters.USVString,
      defaultValue: () => "",
    },
  ]);

  webidl.converters.ErrorEventInit = webidl.dictionaryConverter([
    ...eventInit,
    {
      key: "message",
      converter: webidl.converters.DOMString,
      defaultValue: () => "",
    },
    {
      key: "filename",
      converter: webidl.converters.USVString,
      defaultValue: () => "",
    },
    {
      key: "lineno",
      converter: webidl.converters["unsigned long"],
      defaultValue: () => 0,
    },
    {
      key: "colno",
      converter: webidl.converters["unsigned long"],
      defaultValue: () => 0,
    },
    {
      key: "error",
      converter: webidl.converters.any,
    },
  ]);

  let createFastMessageEvent;

  class MessageEvent extends Event {
    #eventInit;

    constructor(type, eventInitDict = {}) {
      if (type === kConstruct) {
        super(arguments[1], arguments[2]);
        webidl.util.markAsUncloneable(this);
        return;
      }
      const prefix = "MessageEvent constructor";
      webidl.argumentLengthCheck(arguments, 1, prefix);
      type = webidl.converters.DOMString(type, prefix, "type");
      eventInitDict = webidl.converters.MessageEventInit(
        eventInitDict,
        prefix,
        "eventInitDict",
      );
      super(type, eventInitDict);
      this.#eventInit = eventInitDict;
      webidl.util.markAsUncloneable(this);
    }

    get data() {
      webidl.brandCheck(this, webidl.is.MessageEvent);
      return this.#eventInit.data;
    }

    get origin() {
      webidl.brandCheck(this, webidl.is.MessageEvent);
      return this.#eventInit.origin;
    }

    get lastEventId() {
      webidl.brandCheck(this, webidl.is.MessageEvent);
      return this.#eventInit.lastEventId;
    }

    get source() {
      webidl.brandCheck(this, webidl.is.MessageEvent);
      return this.#eventInit.source;
    }

    get ports() {
      webidl.brandCheck(this, webidl.is.MessageEvent);
      if (!Object.isFrozen(this.#eventInit.ports)) {
        Object.freeze(this.#eventInit.ports);
      }
      return this.#eventInit.ports;
    }

    initMessageEvent(
      type,
      bubbles = false,
      cancelable = false,
      data = null,
      origin = "",
      lastEventId = "",
      source = null,
      ports = [],
    ) {
      webidl.brandCheck(this, webidl.is.MessageEvent);
      webidl.argumentLengthCheck(arguments, 1, "MessageEvent.initMessageEvent");
      return new MessageEvent(type, {
        bubbles,
        cancelable,
        data,
        origin,
        lastEventId,
        source,
        ports,
      });
    }

    static {
      createFastMessageEvent = (type, init) => {
        const messageEvent = new MessageEvent(kConstruct, type, init);
        messageEvent.#eventInit = init;
        messageEvent.#eventInit.data ??= null;
        messageEvent.#eventInit.origin ??= "";
        messageEvent.#eventInit.lastEventId ??= "";
        messageEvent.#eventInit.source ??= null;
        messageEvent.#eventInit.ports ??= [];
        return messageEvent;
      };
      webidl.is.MessageEvent = (value) =>
        value != null && typeof value === "object" && #eventInit in value;
    }
  }

  class CloseEvent extends Event {
    #eventInit;

    constructor(type, eventInitDict = {}) {
      const prefix = "CloseEvent constructor";
      webidl.argumentLengthCheck(arguments, 1, prefix);
      type = webidl.converters.DOMString(type, prefix, "type");
      eventInitDict = webidl.converters.CloseEventInit(eventInitDict);
      super(type, eventInitDict);
      this.#eventInit = eventInitDict;
      webidl.util.markAsUncloneable(this);
    }

    get wasClean() {
      webidl.brandCheck(this, webidl.is.CloseEvent);
      return this.#eventInit.wasClean;
    }

    get code() {
      webidl.brandCheck(this, webidl.is.CloseEvent);
      return this.#eventInit.code;
    }

    get reason() {
      webidl.brandCheck(this, webidl.is.CloseEvent);
      return this.#eventInit.reason;
    }

    static {
      webidl.is.CloseEvent = (value) =>
        value != null && typeof value === "object" && #eventInit in value;
    }
  }

  class ErrorEvent extends Event {
    #eventInit;

    constructor(type, eventInitDict) {
      const prefix = "ErrorEvent constructor";
      webidl.argumentLengthCheck(arguments, 1, prefix);
      super(type, eventInitDict);
      webidl.util.markAsUncloneable(this);
      type = webidl.converters.DOMString(type, prefix, "type");
      eventInitDict = webidl.converters.ErrorEventInit(eventInitDict ?? {});
      this.#eventInit = eventInitDict;
    }

    get message() {
      webidl.brandCheck(this, webidl.is.ErrorEvent);
      return this.#eventInit.message;
    }

    get filename() {
      webidl.brandCheck(this, webidl.is.ErrorEvent);
      return this.#eventInit.filename;
    }

    get lineno() {
      webidl.brandCheck(this, webidl.is.ErrorEvent);
      return this.#eventInit.lineno;
    }

    get colno() {
      webidl.brandCheck(this, webidl.is.ErrorEvent);
      return this.#eventInit.colno;
    }

    get error() {
      webidl.brandCheck(this, webidl.is.ErrorEvent);
      return this.#eventInit.error;
    }

    static {
      webidl.is.ErrorEvent = (value) =>
        value != null && typeof value === "object" && #eventInit in value;
    }
  }

  Object.defineProperties(MessageEvent.prototype, {
    [Symbol.toStringTag]: {
      value: "MessageEvent",
      configurable: true,
    },
    data: kEnumerableProperty,
    origin: kEnumerableProperty,
    lastEventId: kEnumerableProperty,
    source: kEnumerableProperty,
    ports: kEnumerableProperty,
    initMessageEvent: kEnumerableProperty,
  });
  Object.defineProperties(CloseEvent.prototype, {
    [Symbol.toStringTag]: {
      value: "CloseEvent",
      configurable: true,
    },
    reason: kEnumerableProperty,
    code: kEnumerableProperty,
    wasClean: kEnumerableProperty,
  });
  Object.defineProperties(ErrorEvent.prototype, {
    [Symbol.toStringTag]: {
      value: "ErrorEvent",
      configurable: true,
    },
    message: kEnumerableProperty,
    filename: kEnumerableProperty,
    lineno: kEnumerableProperty,
    colno: kEnumerableProperty,
    error: kEnumerableProperty,
  });

  let weakListenersState = null;
  let objectToWeakListenerMap = null;
  function weakListeners() {
    weakListenersState ??= new FinalizationRegistry(
      ({ eventTarget, listener, eventType }) => {
        removeWeakListener(eventTarget.deref(), eventType, listener);
      },
    );
    objectToWeakListenerMap ??= new WeakMap();
    return { registry: weakListenersState, map: objectToWeakListenerMap };
  }

  function removeWeakListener(target, type, listener) {
    if (target?.[kEvents] === undefined) return;
    const root = target[kEvents].get(type);
    if (root === undefined || root.next === undefined) return;

    let handler = root.next;
    while (handler !== undefined) {
      if (handler === listener) {
        handler.remove();
        root.size--;
        if (root.size === 0) target[kEvents].delete(type);
        break;
      }
      handler = handler.next;
    }
  }

  function notifyNewListener(target, size, type, listener, once, capture, passive, weak) {
    const max = target[kMaxEventTargetListeners];
    if (max > 0 && size > max && !target[kMaxEventTargetListenersWarned]) {
      target[kMaxEventTargetListenersWarned] = true;
      const warning = new Error(
        "Possible EventTarget memory leak detected. " +
          `${size} ${type} listeners added to ${inspect(target, { depth: -1 })}. ` +
          `MaxListeners is ${max}. Use events.setMaxListeners() to increase limit`,
      );
      warning.name = "MaxListenersExceededWarning";
      warning.target = target;
      warning.type = type;
      warning.count = size;
      emitWarning(warning);
    }
  }

  class Listener {
    constructor(
      eventTarget,
      eventType,
      previous,
      listener,
      once,
      capture,
      passive,
      weak,
      resistStopPropagation,
    ) {
      this.next = undefined;
      if (previous !== undefined) previous.next = this;
      this.previous = previous;

      let flags = 0;
      if (once) flags |= kFlagOnce;
      if (capture) flags |= kFlagCapture;
      if (passive) flags |= kFlagPassive;
      if (weak) flags |= kFlagWeak;
      if (resistStopPropagation) flags |= kFlagResistStopPropagation;
      this.flags = flags;

      if (this.weak) {
        this.callback = new WeakRef(listener);
        weakListeners().registry.register(listener, {
          __proto__: null,
          eventTarget: new WeakRef(eventTarget),
          listener: this,
          eventType,
        }, this);
        this.weakKeyRef = new WeakRef(weak);
        let retained = weakListeners().map.get(weak);
        if (retained === undefined) {
          retained = new Set();
          weakListeners().map.set(weak, retained);
        }
        retained.add(listener);
        this.listener = this.callback;
      } else if (typeof listener === "function") {
        this.callback = listener;
        this.listener = listener;
      } else {
        this.callback = async (...args) => {
          if (listener.handleEvent) {
            await Reflect.apply(listener.handleEvent, listener, args);
          }
        };
        this.listener = listener;
      }
    }

    get once() {
      return Boolean(this.flags & kFlagOnce);
    }

    get capture() {
      return Boolean(this.flags & kFlagCapture);
    }

    get passive() {
      return Boolean(this.flags & kFlagPassive);
    }

    get weak() {
      return Boolean(this.flags & kFlagWeak);
    }

    get resistStopPropagation() {
      return Boolean(this.flags & kFlagResistStopPropagation);
    }

    get removed() {
      return Boolean(this.flags & kFlagRemoved);
    }

    same(listener, capture) {
      const myListener = this.weak ? this.listener.deref() : this.listener;
      return myListener === listener && this.capture === capture;
    }

    remove() {
      if (this.previous !== undefined) this.previous.next = this.next;
      if (this.next !== undefined) this.next.previous = this.previous;
      this.flags |= kFlagRemoved;
      if (this.weak) {
        weakListeners().registry.unregister(this);
        const weakKey = this.weakKeyRef?.deref();
        const listener = this.callback?.deref();
        if (weakKey !== undefined && listener !== undefined) {
          const retained = weakListeners().map.get(weakKey);
          if (retained !== undefined) {
            retained.delete(listener);
            if (retained.size === 0) weakListeners().map.delete(weakKey);
          }
        }
      }
    }
  }

  // Node's EventTarget initializes this from EventEmitter.defaultMaxListeners;
  // node:events publishes that value on a shared symbol because it is an
  // optional capability while EventTarget is always present.
  function defaultMaxListeners() {
    const value = globalThis[kDefaultMaxListeners];
    return typeof value === "number" ? value : 10;
  }

  function initEventTarget(target) {
    target[kEvents] = undefined;
    target[kHandlers] = undefined;
    target[kMaxEventTargetListeners] = defaultMaxListeners();
    target[kMaxEventTargetListenersWarned] = false;
  }

  function getEventsMap(target) {
    if (target[kEvents] === undefined) target[kEvents] = new Map();
    return target[kEvents];
  }

  function isEventTarget(value) {
    return Boolean(value?.constructor?.[kIsEventTarget]) || value === globalThis;
  }

  function dispatch(target, event) {
    const type = event[kType];
    event[kTarget] = target;
    event[kIsBeingDispatched] = true;
    try {
      const root = target[kEvents]?.get(type);
      if (root === undefined || root.next === undefined) return true;

      let handler = root.next;
      while (handler !== undefined) {
        const next = handler.next;
        if (handler.removed ||
            (event[kStop] === true && !handler.resistStopPropagation)) {
          handler = next;
          continue;
        }
        if (handler.once) {
          handler.remove();
          root.size--;
          if (root.size === 0) target[kEvents].delete(type);
        }

        const callback = handler.weak
          ? handler.callback.deref()
          : handler.callback;
        let result;
        try {
          if (callback) {
            if (handler.passive) event[kInPassiveListener] = true;
            result = callback.call(target, event);
          }
          if (result !== undefined && result !== null) addCatch(result);
        } catch (error) {
          emitUncaughtException(error);
        } finally {
          if (handler.passive) event[kInPassiveListener] = false;
        }
        handler = next;
      }
    } finally {
      event[kIsBeingDispatched] = false;
    }
    return !event.defaultPrevented;
  }

  class EventTarget {
    constructor() {
      initEventTarget(this);
    }

    [kInspect](depth, options) {
      const name = this.constructor?.name ?? "EventTarget";
      if (depth < 0) return name;
      const opts = {
        ...options,
        depth: Number.isInteger(options?.depth) ? options.depth - 1 : options?.depth,
      };
      return `${name} ${inspect({}, opts)}`;
    }

    addEventListener(type, listener, options = kEmptyObject) {
      if (!isEventTarget(this)) throw invalidThis("EventTarget");
      if (arguments.length < 2) throw missingArgs("type", "listener");

      let once = false;
      let capture = false;
      let passive = false;
      let weak = false;
      let resistStopPropagation = false;

      if (options !== kEmptyObject && options !== null) {
        if (typeof options === "boolean") {
          capture = options;
        } else {
          if (typeof options !== "object" || Array.isArray(options)) {
            throw invalidArgType("options", "object", options);
          }
          once = Boolean(options.once);
          capture = Boolean(options.capture);
          passive = Boolean(options.passive);
          weak = options[kWeakHandler];
          resistStopPropagation = Boolean(options[kResistStopPropagation]);

          const signal = options.signal;
          if (signal !== undefined) {
            if (signal === null || typeof signal !== "object" ||
                !("aborted" in signal)) {
              throw invalidArgType("options.signal", "AbortSignal", signal);
            }
            if (signal.aborted) return;
            signal.addEventListener("abort", () => {
              this.removeEventListener(type, listener, options);
            }, {
              __proto__: null,
              once: true,
              [kWeakHandler]: this,
              [kResistStopPropagation]: true,
            });
          }
        }
      }

      if (listener === null || listener === undefined) {
        const warning = new Error(
          `addEventListener called with ${listener} which has no effect.`,
        );
        warning.name = "AddEventListenerArgumentTypeWarning";
        warning.target = this;
        warning.type = type;
        emitWarning(warning);
        return;
      }
      if (typeof listener !== "function" &&
          (typeof listener !== "object" || listener === null)) {
        throw invalidArgType("listener", "EventListener", listener);
      }

      type = `${type}`;
      const eventsMap = getEventsMap(this);
      let root = eventsMap.get(type);
      if (root === undefined) {
        root = {
          size: 1,
          next: undefined,
          resistStopPropagation: Boolean(resistStopPropagation),
        };
        new Listener(
          this,
          type,
          root,
          listener,
          once,
          capture,
          passive,
          weak,
          resistStopPropagation,
        );
        notifyNewListener(
          this,
          root.size,
          type,
          listener,
          once,
          capture,
          passive,
          weak,
        );
        eventsMap.set(type, root);
        return;
      }

      let previous = root;
      let handler = root.next;
      while (handler !== undefined && !handler.same(listener, capture)) {
        previous = handler;
        handler = handler.next;
      }
      if (handler !== undefined) return;

      new Listener(
        this,
        type,
        previous,
        listener,
        once,
        capture,
        passive,
        weak,
        resistStopPropagation,
      );
      root.size++;
      root.resistStopPropagation ||= Boolean(resistStopPropagation);
      notifyNewListener(
        this,
        root.size,
        type,
        listener,
        once,
        capture,
        passive,
        weak,
      );
    }

    removeEventListener(type, listener, options = kEmptyObject) {
      if (!isEventTarget(this)) throw invalidThis("EventTarget");
      if (arguments.length < 2) throw missingArgs("type", "listener");
      if (listener === null || listener === undefined) return;
      if (typeof listener !== "function" &&
          (typeof listener !== "object" || listener === null)) {
        throw invalidArgType("listener", "EventListener", listener);
      }

      type = `${type}`;
      const capture = typeof options === "boolean"
        ? options
        : options?.capture === true;

      if (this[kEvents] === undefined) return;
      const root = this[kEvents].get(type);
      if (root === undefined || root.next === undefined) return;

      let handler = root.next;
      while (handler !== undefined) {
        if (handler.same(listener, capture)) {
          handler.remove();
          root.size--;
          if (root.size === 0) this[kEvents].delete(type);
          break;
        }
        handler = handler.next;
      }
    }

    dispatchEvent(event) {
      if (!isEventTarget(this)) throw invalidThis("EventTarget");
      if (arguments.length < 1) throw missingArgs("event");
      if (!(event instanceof Event)) {
        throw invalidArgType("event", "an instance of Event", event);
      }
      if (event[kIsBeingDispatched]) {
        const error = new Error(
          `The event "${event.type}" is already being dispatched`,
        );
        error.code = "ERR_EVENT_RECURSION";
        throw error;
      }
      return dispatch(this, event);
    }
  }

  Object.defineProperty(EventTarget, kIsEventTarget, {
    value: true,
    writable: true,
    configurable: true,
    enumerable: false,
  });

  Object.defineProperties(EventTarget.prototype, {
    addEventListener: enumerable(EventTarget.prototype.addEventListener),
    removeEventListener: enumerable(EventTarget.prototype.removeEventListener),
    dispatchEvent: enumerable(EventTarget.prototype.dispatchEvent),
    [Symbol.toStringTag]: {
      __proto__: null,
      writable: false,
      enumerable: false,
      configurable: true,
      value: "EventTarget",
    },
  });

  // Event handler wrapping follows Deno ext/web/02_event.js makeWrappedHandler,
  // including the special global error handler arguments and return value.
  function makeEventHandler(handler, isSpecialErrorEventHandler = false) {
    function eventHandler(...args) {
      if (typeof eventHandler.handler !== "function") return;
      if (isSpecialErrorEventHandler &&
          webidl.is.ErrorEvent(args[0]) && args[0].type === "error") {
        const event = args[0];
        const result = Reflect.apply(eventHandler.handler, this, [
          event.message,
          event.filename,
          event.lineno,
          event.colno,
          event.error,
        ]);
        if (result === true) event.preventDefault();
        return;
      }
      return Reflect.apply(eventHandler.handler, this, args);
    }
    eventHandler.handler = handler;
    return eventHandler;
  }

  function defineEventHandler(
    target,
    name,
    event = name,
    isSpecialErrorEventHandler = false,
  ) {
    const property = `on${name}`;

    function get() {
      return this[kHandlers]?.get(event)?.handler ?? null;
    }

    function set(value) {
      if (typeof value !== "function" &&
          (typeof value !== "object" || value === null)) {
        value = null;
      }
      if (this[kHandlers] === undefined) this[kHandlers] = new Map();

      let wrapped = this[kHandlers].get(event);
      if (wrapped === undefined) {
        wrapped = makeEventHandler(value, isSpecialErrorEventHandler);
        this[kHandlers].set(event, wrapped);
        this.addEventListener(event, wrapped);
        return;
      }

      const root = this[kEvents]?.get(event);
      if (typeof wrapped.handler === "function" && root !== undefined) {
        root.size--;
      }
      wrapped.handler = value;
      if (typeof wrapped.handler === "function") {
        if (root !== undefined) {
          root.size++;
          notifyNewListener(this, root.size, event, value, false, false, false, false);
        } else {
          this.addEventListener(event, wrapped);
        }
      }
    }

    Object.defineProperty(target, property, {
      __proto__: null,
      get,
      set,
      configurable: true,
      enumerable: true,
    });
  }

  // reportError/reportException follow Deno ext/web/02_event.js
  // (https://github.com/denoland/deno, MIT) and its requiredArguments helper
  // from ext/webidl/00_webidl.js. QuickJS formats Error.stack as a string
  // eagerly, so error frames are read with the caller-file pattern from
  // crates/thinpack-engine-rquickjs/src/bootstrap.js.
  function requiredArguments(length, required, prefix) {
    if (length < required) {
      const message =
        `${prefix ? prefix + ": " : ""}${required} argument` +
        `${required === 1 ? "" : "s"} required, but only ${length} present`;
      const error = new TypeError(message);
      error.code = "ERR_MISSING_ARGS";
      throw error;
    }
  }

  function parseStackFrames(stack) {
    if (typeof stack !== "string") return [];
    const frames = [];
    for (const line of stack.split("\n")) {
      let match = /\((.*):(\d+):(\d+)\)\s*$/.exec(line);
      if (match === null) {
        match = /^\s*at\s+(.*):(\d+):(\d+)\s*$/.exec(line);
      }
      if (match === null) continue;
      frames.push({
        fileName: match[1],
        lineNumber: Number(match[2]),
        columnNumber: Number(match[3]),
      });
    }
    return frames;
  }

  function destructureError(error) {
    let message;
    if (error instanceof Error) {
      const name = error.name == null ? "Error" : `${error.name}`;
      const detail = error.message == null ? "" : `${error.message}`;
      if (name !== "" && detail !== "") {
        message = `Uncaught ${name}: ${detail}`;
      } else if (name !== "") {
        message = `Uncaught ${name}`;
      } else if (detail !== "") {
        message = `Uncaught ${detail}`;
      } else {
        message = "Uncaught";
      }
    } else if (typeof error === "string") {
      message = `Uncaught ${JSON.stringify(error)}`;
    } else {
      message = `Uncaught ${String(error)}`;
    }
    return {
      exceptionMessage: message,
      frames: error instanceof Error ? parseStackFrames(error.stack) : [],
    };
  }

  function callerFrames() {
    const { getCallSites } =
      require("node:thinpack/internal/binding/util");
    return getCallSites(10).map((frame) => ({
      fileName: frame.scriptName,
      lineNumber: frame.lineNumber,
      columnNumber: frame.columnNumber,
    }));
  }

  function isInternalFrame(fileName) {
    return typeof fileName !== "string" ||
      fileName === "" ||
      fileName.startsWith("ext:") ||
      fileName.startsWith("thinpack:") ||
      fileName.startsWith("node:thinpack/");
  }

  let reportExceptionStackedCalls = 0;

  function reportException(error) {
    reportExceptionStackedCalls++;
    try {
      const jsError = destructureError(error);
      const message = jsError.exceptionMessage;
      let filename = "";
      let lineno = 0;
      let colno = 0;
      if (jsError.frames.length > 0) {
        filename = jsError.frames[0].fileName;
        lineno = jsError.frames[0].lineNumber;
        colno = jsError.frames[0].columnNumber;
      } else {
        const frames = callerFrames();
        for (const frame of frames) {
          if (!isInternalFrame(frame.fileName)) {
            filename = frame.fileName;
            lineno = frame.lineNumber;
            colno = frame.columnNumber;
            break;
          }
        }
      }
      const event = new ErrorEvent("error", {
        cancelable: true,
        message,
        filename,
        lineno,
        colno,
        error,
      });
      // Avoid recursing reportException() via error handlers more than once.
      if (reportExceptionStackedCalls > 1 || dispatch(globalThis, event)) {
        queueMicrotask(() => {
          throw error;
        });
      }
    } finally {
      reportExceptionStackedCalls--;
    }
  }

  function reportError(error) {
    if (this !== null && this !== undefined && this !== globalThis) {
      throw new TypeError("Illegal invocation");
    }
    requiredArguments(arguments.length, 1, "Failed to execute 'reportError'");
    reportException(error);
  }

  initEventTarget(globalThis);

  // The globals are installed by the lazy startup getter
  // (startup.js); this module owns the classes and internal table.
  const internal = {
    Event,
    CustomEvent,
    MessageEvent,
    CloseEvent,
    ErrorEvent,
    createFastMessageEvent,
    EventTarget,
    defineEventHandler,
    reportError,
    reportException,
    isEventTarget,
    kEvents,
    kIsBeingDispatched,
    kTarget,
    kTrustEvent,
    kWeakHandler,
    kResistStopPropagation,
    kMaxEventTargetListeners,
    kMaxEventTargetListenersWarned,
  };
  Object.defineProperty(globalThis, "__thinpack_event", {
    value: internal,
    writable: false, configurable: false, enumerable: false,
  });
  module.exports = internal;
})();
