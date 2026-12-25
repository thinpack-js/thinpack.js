(() => {
  const { op_binding_class_id } = globalThis.__thinpack.core.ops;
  const tag = Object.prototype.toString;

  // Probe QuickJS internal class IDs once at load time: integer comparison is
  // O(1), allocates no "[object ...]" strings, and ignores Symbol.toStringTag.
  const CLASS_MAPPED_ARGUMENTS = op_binding_class_id(
    (function(a) { return a ? null : arguments; })(0),
  );
  const CLASS_ARGUMENTS = op_binding_class_id(
    (function(a) { "use strict"; return a ? null : arguments; })(0),
  );
  const CLASS_ARRAY_BUFFER = op_binding_class_id(new ArrayBuffer(0));
  const CLASS_ASYNC_FUNCTION = op_binding_class_id(async function() {});
  const CLASS_BIGINT = op_binding_class_id(Object(0n));
  const CLASS_BOOLEAN = op_binding_class_id(new Boolean());
  const CLASS_DATE = op_binding_class_id(new Date(0));
  const CLASS_ERROR = op_binding_class_id(new Error());
  const CLASS_GENERATOR_FUNCTION = op_binding_class_id(function*() {});
  const CLASS_GENERATOR = op_binding_class_id((function*() {})());
  const CLASS_MAP = op_binding_class_id(new Map());
  const CLASS_MAP_ITERATOR = op_binding_class_id((new Map())[Symbol.iterator]());
  const CLASS_NUMBER = op_binding_class_id(new Number());
  const CLASS_PROMISE = op_binding_class_id(Promise.resolve());
  const CLASS_PROXY = op_binding_class_id(new Proxy({}, {}));
  const CLASS_REGEXP = op_binding_class_id(/(?:)/);
  const CLASS_SET = op_binding_class_id(new Set());
  const CLASS_SET_ITERATOR = op_binding_class_id((new Set())[Symbol.iterator]());
  const CLASS_SHARED_ARRAY_BUFFER = typeof SharedArrayBuffer === "function"
    ? op_binding_class_id(new SharedArrayBuffer(0))
    : -1;
  const CLASS_STRING = op_binding_class_id(new String());
  const CLASS_SYMBOL = op_binding_class_id(Object(Symbol()));
  const CLASS_WEAK_MAP = op_binding_class_id(new WeakMap());
  const CLASS_WEAK_SET = op_binding_class_id(new WeakSet());

  const isObj = (value) => typeof value === "object" && value !== null;
  const hasObjClass = (value, classId) =>
    typeof value === "object" && value !== null && op_binding_class_id(value) === classId;
  const hasFnClass = (value, classId) =>
    typeof value === "function" && op_binding_class_id(value) === classId;

  const isArgumentsObject = (value) => {
    if (!isObj(value)) return false;
    const id = op_binding_class_id(value);
    return id === CLASS_MAPPED_ARGUMENTS || id === CLASS_ARGUMENTS;
  };
  const isArrayBuffer = (value) => hasObjClass(value, CLASS_ARRAY_BUFFER);
  const isSharedArrayBuffer = (value) =>
    CLASS_SHARED_ARRAY_BUFFER > 0 && hasObjClass(value, CLASS_SHARED_ARRAY_BUFFER);
  const isAnyArrayBuffer = (value) => {
    if (!isObj(value)) return false;
    const id = op_binding_class_id(value);
    return id === CLASS_ARRAY_BUFFER ||
      (CLASS_SHARED_ARRAY_BUFFER > 0 && id === CLASS_SHARED_ARRAY_BUFFER);
  };
  const isAsyncFunction = (value) => hasFnClass(value, CLASS_ASYNC_FUNCTION);
  const isBigIntObject = (value) => hasObjClass(value, CLASS_BIGINT);
  const isBooleanObject = (value) => hasObjClass(value, CLASS_BOOLEAN);
  const isDate = (value) => hasObjClass(value, CLASS_DATE);
  const isGeneratorFunction = (value) => hasFnClass(value, CLASS_GENERATOR_FUNCTION);
  const isGeneratorObject = (value) => hasObjClass(value, CLASS_GENERATOR);
  const isMap = (value) => hasObjClass(value, CLASS_MAP);
  const isMapIterator = (value) => hasObjClass(value, CLASS_MAP_ITERATOR);
  const isModuleNamespaceObject = (value) =>
    isObj(value) &&
    Object.getPrototypeOf(value) === null &&
    tag.call(value) === "[object Module]";
  const isNativeError = (value) => hasObjClass(value, CLASS_ERROR);
  const isNumberObject = (value) => hasObjClass(value, CLASS_NUMBER);
  const isPromise = (value) => hasObjClass(value, CLASS_PROMISE);
  const isProxy = (value) =>
    (isObj(value) || typeof value === "function") &&
    op_binding_class_id(value) === CLASS_PROXY;
  const isRegExp = (value) => hasObjClass(value, CLASS_REGEXP);
  const isSet = (value) => hasObjClass(value, CLASS_SET);
  const isSetIterator = (value) => hasObjClass(value, CLASS_SET_ITERATOR);
  const isStringObject = (value) => hasObjClass(value, CLASS_STRING);
  const isSymbolObject = (value) => hasObjClass(value, CLASS_SYMBOL);
  const isWeakMap = (value) => hasObjClass(value, CLASS_WEAK_MAP);
  const isWeakSet = (value) => hasObjClass(value, CLASS_WEAK_SET);
  const isBoxedPrimitive = (value) => {
    if (!isObj(value)) return false;
    const id = op_binding_class_id(value);
    return (
      id === CLASS_NUMBER ||
      id === CLASS_STRING ||
      id === CLASS_BOOLEAN ||
      id === CLASS_SYMBOL ||
      id === CLASS_BIGINT
    );
  };

  module.exports = {
    isAnyArrayBuffer,
    isArgumentsObject,
    isArrayBuffer,
    isAsyncFunction,
    isBigIntObject,
    isBooleanObject,
    isBoxedPrimitive,
    isDate,
    isExternal: () => false,
    isGeneratorFunction,
    isGeneratorObject,
    isMap,
    isMapIterator,
    isModuleNamespaceObject,
    isNativeError,
    isNumberObject,
    isPromise,
    isProxy,
    isRegExp,
    isSet,
    isSetIterator,
    isSharedArrayBuffer,
    isStringObject,
    isSymbolObject,
    isWeakMap,
    isWeakSet,
  };
})();
