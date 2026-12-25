// Node's deprecated `domain` module. The synchronous methods follow Node's
// `lib/domain.js` and Deno's `ext/node/polyfills/domain.ts` (`Domain`,
// `create`, `run`, `bind`, `intercept`, `enter`, `exit`, error annotation).
// The active domain lives in an AsyncLocalStorage-style store so timers,
// promises and other async resources created inside a domain run under it;
// this runtime's QuickJS promise hooks do not emit before/after callbacks, so
// the store replaces Node's async_hooks pairing for async propagation.
const { EventEmitter } = require('node:events');
const core = globalThis.__thinpack.core;
const {
  AsyncLocalStorage,
  createHook,
} = require('node:thinpack/internal/async_hooks');

const domainStorage = new AsyncLocalStorage();
const entered = [];
let domainActivated = false;
const activateDomainTracking = () => {
  if (!domainActivated) {
    domainActivated = true;
    globalThis.__thinpack_async_hooks_active =
      (globalThis.__thinpack_async_hooks_active | 0) + 1;
  }
};

process.emitWarning(
  'The `domain` module is deprecated and should not be used.',
  'DeprecationWarning',
  'DEP0032',
);

Object.defineProperty(process, 'domain', {
  configurable: true,
  enumerable: true,
  get() {
    const domain = domainStorage.getStore();
    return domain === undefined ? null : domain;
  },
  set(value) {
    activateDomainTracking();
    domainStorage.enterWith(value === null ? undefined : value);
  },
});

const asyncHook = createHook({
  init(_asyncId, _type, _triggerAsyncId, resource) {
    const domain = domainStorage.getStore();
    if (domain === undefined || domain === null) return;
    if (resource !== null &&
        (typeof resource === 'object' || typeof resource === 'function')) {
      try {
        Object.defineProperty(resource, 'domain', {
          configurable: true,
          enumerable: false,
          value: domain,
          writable: true,
        });
      } catch {
        // Frozen resources cannot carry the tag; the store still routes errors.
      }
    }
  },
});

function emitError(error) {
  this.emit('error', error);
}

const kDomainHooks = Symbol.for('nodejs.domain.hooks');

function annotate(error, domain, { thrown, bound, emitter }) {
  if (typeof error !== 'object' || error === null) return;
  error.domainThrown = thrown;
  if (bound !== undefined) error.domainBound = bound;
  if (emitter !== undefined) error.domainEmitter = emitter;
  Object.defineProperty(error, 'domain', {
    configurable: true,
    enumerable: false,
    value: domain,
    writable: true,
  });
}

class Domain extends EventEmitter {
  members = [];

  constructor() {
    super();
    activateDomainTracking();
    asyncHook.enable();
  }

  add(emitter) {
    if (emitter.domain === this) return;
    if (emitter.domain) emitter.domain.remove(emitter);
    Object.defineProperty(emitter, 'domain', {
      configurable: true,
      enumerable: false,
      value: this,
      writable: true,
    });
    this.members.push(emitter);
  }

  remove(emitter) {
    emitter.domain = null;
    const index = this.members.indexOf(emitter);
    if (index !== -1) this.members.splice(index, 1);
  }

  bind(fn) {
    const domain = this;
    const bound = function bound(...args) {
      let failure;
      let threw = false;
      const result = domainStorage.run(domain, () => {
        try {
          return Reflect.apply(fn, this, args);
        } catch (error) {
          threw = true;
          failure = error;
          return undefined;
        }
      });
      if (threw) {
        annotate(failure, domain, { thrown: false, bound: fn });
        Reflect.apply(emitError, domain, [failure]);
        return undefined;
      }
      return result;
    };
    Object.defineProperty(bound, 'domain', {
      configurable: true,
      enumerable: false,
      value: this,
      writable: true,
    });
    return bound;
  }

  intercept(fn) {
    const domain = this;
    return function intercepted(error, ...args) {
      if (error) {
        annotate(error, domain, { thrown: false, bound: fn });
        Reflect.apply(emitError, domain, [error]);
        return undefined;
      }
      return domain.bind(fn).apply(this, args);
    };
  }

  run(fn, ...args) {
    const domain = this;
    let failure;
    let threw = false;
    const result = domainStorage.run(domain, () => {
      try {
        return Reflect.apply(fn, domain, args);
      } catch (error) {
        threw = true;
        failure = error;
        return undefined;
      }
    });
    if (threw) {
      annotate(failure, domain, { thrown: true });
      Reflect.apply(emitError, domain, [failure]);
      return undefined;
    }
    return result;
  }

  enter() {
    const previousContext = core.getAsyncContext();
    entered.push({ domain: this, previousContext });
    domainStorage.enterWith(this);
    return this;
  }

  exit() {
    let index = -1;
    for (let position = entered.length - 1; position >= 0; position--) {
      if (entered[position].domain === this) {
        index = position;
        break;
      }
    }
    if (index !== -1) {
      const entry = entered[index];
      entered.splice(index);
      core.setAsyncContext(entry.previousContext);
      return this;
    }
    if (domainStorage.getStore() === this) {
      domainStorage.enterWith(undefined);
    }
    return this;
  }

  _errorHandler(error) {
    if ((typeof error === 'object' && error !== null) ||
        typeof error === 'function') {
      annotate(error, this, { thrown: true });
    }
    const previousContext = core.getAsyncContext();
    const hadDomain = domainStorage.getStore() !== undefined;
    if (hadDomain) domainStorage.enterWith(undefined);
    try {
      if (this.listenerCount('error') > 0) {
        this.emit('error', error);
        return true;
      }
      return false;
    } finally {
      if (hadDomain) core.setAsyncContext(previousContext);
    }
  }

  dispose() {
    this.removeAllListeners();
    return this;
  }
}

function initEmitter(emitter) {
  if (emitter instanceof Domain) return;
  const domain = domainStorage.getStore();
  if (domain !== undefined && domain !== null && !emitter.domain) {
    Object.defineProperty(emitter, 'domain', {
      configurable: true,
      enumerable: false,
      value: domain,
      writable: true,
    });
  }
}

function emitDomainError(emitter, error) {
  const domain = emitter.domain;
  annotate(error, domain, { thrown: false, emitter });
  const previousContext = core.getAsyncContext();
  const hadDomain = domainStorage.getStore() !== undefined;
  if (hadDomain) domainStorage.enterWith(undefined);
  try {
    domain.emit('error', error);
  } finally {
    if (hadDomain) core.setAsyncContext(previousContext);
  }
  return false;
}

EventEmitter[kDomainHooks](initEmitter, emitDomainError);

function create() {
  return new Domain();
}

Object.defineProperty(process, '_handleDomainError', {
  configurable: true,
  writable: true,
  enumerable: false,
  value(error, domain) {
    const target = arguments.length > 1 ? domain : domainStorage.getStore();
    if (target === undefined || target === null ||
        typeof target._errorHandler !== 'function') {
      return false;
    }
    return target._errorHandler(error) === true;
  },
});

const exported = {
  Domain,
  create,
  createDomain: create,
};

Object.defineProperty(exported, 'active', {
  configurable: true,
  enumerable: true,
  get() {
    const domain = domainStorage.getStore();
    return domain === undefined ? null : domain;
  },
  set(value) {
    activateDomainTracking();
    domainStorage.enterWith(value === null ? undefined : value);
  },
});

module.exports = exported;
