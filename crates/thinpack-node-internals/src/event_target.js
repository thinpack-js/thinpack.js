(() => {
  const event = globalThis.__thinpack_event ??
    require("node:thinpack/internal/event_impl");

  module.exports = {
    Event: event.Event,
    CustomEvent: event.CustomEvent,
    MessageEvent: event.MessageEvent,
    EventTarget: event.EventTarget,
    defineEventHandler: event.defineEventHandler,
    isEventTarget: event.isEventTarget,
    kEvents: event.kEvents,
    kIsBeingDispatched: event.kIsBeingDispatched,
    kTarget: event.kTarget,
    kTrustEvent: event.kTrustEvent,
    kWeakHandler: event.kWeakHandler,
    kResistStopPropagation: event.kResistStopPropagation,
  };
})();
