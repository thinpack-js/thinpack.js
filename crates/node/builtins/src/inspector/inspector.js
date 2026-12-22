(() => {
  const { codes } = require("node:thinpack/internal/errors");
  const notImplemented = (name) => new codes.ERR_NOT_IMPLEMENTED(`inspector.${name}`);

  class Session {
    connect() { throw notImplemented("Session.connect"); }
    connectToMainThread() { throw notImplemented("Session.connectToMainThread"); }
    disconnect() {}
    post(method, params, callback) {
      const error = notImplemented(`Session.post(${method})`);
      if (typeof callback === "function") {
        queueMicrotask(() => callback(error));
        return;
      }
      return Promise.reject(error);
    }
  }

  const protocolEvent = (name) => () => { throw notImplemented(name); };
  const Network = {
    requestWillBeSent: protocolEvent("Network.requestWillBeSent"),
    responseReceived: protocolEvent("Network.responseReceived"),
    loadingFinished: protocolEvent("Network.loadingFinished"),
    loadingFailed: protocolEvent("Network.loadingFailed"),
    dataSent: protocolEvent("Network.dataSent"),
    dataReceived: protocolEvent("Network.dataReceived"),
    webSocketCreated: protocolEvent("Network.webSocketCreated"),
    webSocketClosed: protocolEvent("Network.webSocketClosed"),
    webSocketHandshakeResponseReceived:
      protocolEvent("Network.webSocketHandshakeResponseReceived"),
  };
  const NetworkResources = {
    put: protocolEvent("NetworkResources.put"),
  };
  const DOMStorage = {
    domStorageItemAdded: protocolEvent("DOMStorage.domStorageItemAdded"),
    domStorageItemRemoved: protocolEvent("DOMStorage.domStorageItemRemoved"),
    domStorageItemUpdated: protocolEvent("DOMStorage.domStorageItemUpdated"),
    domStorageItemsCleared: protocolEvent("DOMStorage.domStorageItemsCleared"),
    registerStorage: protocolEvent("DOMStorage.registerStorage"),
  };

  module.exports = {
    Session,
    console,
    open() { throw notImplemented("inspector.open"); },
    close() {},
    url: () => undefined,
    waitForDebugger() {},
    Network,
    NetworkResources,
    DOMStorage,
  };
})();
