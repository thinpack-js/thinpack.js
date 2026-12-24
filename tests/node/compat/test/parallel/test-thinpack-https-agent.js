'use strict';

// The http and https Agent APIs, including globalAgent inheritance and the
// createConnection wrapper pattern cacheable-lookup installs on https.globalAgent.

const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const https = require('node:https');

const fixture = (name) => fs.readFileSync(
  path.join(__dirname, '..', 'fixtures', 'tls', name),
);

const listen = (server) => new Promise((resolve, reject) => {
  server.once('error', reject);
  server.listen(0, '127.0.0.1', resolve);
});

const close = (server) => new Promise((resolve) => server.close(resolve));

const request = (mod, options) => new Promise((resolve, reject) => {
  const req = mod.get(options, (res) => {
    let body = '';
    res.setEncoding('utf8');
    res.on('data', (chunk) => { body += chunk; });
    res.on('end', () => resolve({ req, res, body }));
  });
  req.on('error', reject);
});

(async () => {
  for (const [agent, Agent] of [
    [http.globalAgent, http.Agent],
    [https.globalAgent, https.Agent],
  ]) {
    assert.ok(agent instanceof Agent);
    assert.ok(agent instanceof EventEmitter);
    for (const method of [
      'createConnection', 'getName', 'addRequest', 'createSocket',
      'removeSocket', 'keepSocketAlive', 'reuseSocket', 'destroy',
    ]) {
      assert.equal(typeof agent[method], 'function', method);
    }
  }
  assert.equal(Object.getPrototypeOf(https.Agent), http.Agent);
  assert.ok(https.globalAgent instanceof http.Agent);
  assert.ok(https.Agent.prototype instanceof http.Agent);
  assert.equal(http.globalAgent.protocol, 'http:');
  assert.equal(http.globalAgent.defaultPort, 80);
  assert.equal(https.globalAgent.protocol, 'https:');
  assert.equal(https.globalAgent.defaultPort, 443);
  assert.equal(http.globalAgent.keepAlive, true);
  assert.equal(https.globalAgent.keepAlive, true);
  assert.equal(https.globalAgent.options.keepAlive, true);
  assert.equal(http.Agent.defaultMaxSockets, Infinity);
  assert.ok(http.Agent() instanceof http.Agent);
  assert.ok(https.Agent() instanceof https.Agent);

  const httpAgent = new http.Agent();
  assert.equal(httpAgent.getName(), 'localhost::');
  assert.equal(
    httpAgent.getName({ host: '0.0.0.0', port: 80, localAddress: '192.168.1.1' }),
    '0.0.0.0:80:192.168.1.1',
  );
  assert.equal(httpAgent.getName({ family: 6 }), 'localhost:::6');
  assert.equal(
    httpAgent.getName({ socketPath: '/tmp/example.sock' }),
    'localhost:::/tmp/example.sock',
  );
  const bareHttpsAgent = new https.Agent();
  assert.equal(bareHttpsAgent.getName(), 'localhost::::::::::::::::::::::::::::::');
  assert.equal(
    https.globalAgent.getName({ host: 'example.com', port: 443 }),
    'example.com:443:::::::::::::::::::::::::::::',
  );
  assert.match(
    bareHttpsAgent.getName({
      host: 'example.com',
      port: 443,
      rejectUnauthorized: false,
      servername: 'other.example',
    }),
    /^example\.com:443:.*:false:other\.example:/,
  );
  assert.throws(() => new http.Agent({ scheduling: 'bad' }), {
    code: 'ERR_INVALID_ARG_VALUE',
  });
  assert.throws(() => new http.Agent({ maxTotalSockets: 0 }), {
    code: 'ERR_OUT_OF_RANGE',
  });
  assert.throws(() => new http.Agent({ maxTotalSockets: '1' }), {
    code: 'ERR_INVALID_ARG_TYPE',
  });
  assert.throws(() => http.request({ protocol: 'https:' }), {
    code: 'ERR_INVALID_PROTOCOL',
    name: 'TypeError',
  });
  assert.throws(() => https.request({ protocol: 'http:' }), {
    code: 'ERR_INVALID_PROTOCOL',
    name: 'TypeError',
  });

  // Wrapping https.globalAgent.createConnection (cacheable-lookup's install)
  // takes effect for real requests and restores cleanly.
  {
    const wrapperKey = Symbol('cacheableLookupCreateConnection');
    const original = https.globalAgent.createConnection;
    const originalMaxSockets = https.globalAgent.maxSockets;
    const key = fixture('server.key');
    const cert = fixture('server.pem');
    const ca = fixture('ca.pem');
    const server = https.createServer({ key, cert }, (req, res) => {
      res.end(req.url);
    });
    await listen(server);
    let createCalls = 0;
    https.globalAgent.maxSockets = 1;
    https.globalAgent[wrapperKey] = original;
    https.globalAgent.createConnection = function createConnection(options, callback) {
      createCalls += 1;
      return https.globalAgent[wrapperKey].call(this, options, callback);
    };
    try {
      const port = server.address().port;
      const base = { host: '127.0.0.1', port, servername: 'localhost', ca };
      const first = await request(https, { ...base, path: '/first' });
      assert.equal(first.body, '/first');
      await new Promise((resolve) => setTimeout(resolve, 0));
      const second = await request(https, { ...base, path: '/second' });
      assert.equal(second.body, '/second');
      assert.equal(second.req.reusedSocket, true);
      assert.equal(createCalls, 1);
    } finally {
      https.globalAgent.createConnection = https.globalAgent[wrapperKey];
      delete https.globalAgent[wrapperKey];
      https.globalAgent.maxSockets = originalMaxSockets;
      https.globalAgent.destroy();
      await close(server);
    }
    assert.equal(https.globalAgent.createConnection, original);
  }

  // A custom http.Agent pools through createConnection and addRequest.
  {
    const agent = new http.Agent({ keepAlive: true, maxSockets: 1 });
    const baseCreateConnection = agent.createConnection;
    let createCalls = 0;
    let connections = 0;
    agent.createConnection = function createConnection(options, callback) {
      createCalls += 1;
      return baseCreateConnection.call(this, options, callback);
    };
    const server = http.createServer((req, res) => {
      res.end(req.url);
    });
    server.on('connection', () => { connections += 1; });
    await listen(server);
    try {
      const port = server.address().port;
      const base = { host: '127.0.0.1', port, agent };
      const first = await request(http, { ...base, path: '/one' });
      assert.equal(first.body, '/one');
      await new Promise((resolve) => setTimeout(resolve, 0));
      const second = await request(http, { ...base, path: '/two' });
      assert.equal(second.body, '/two');
      assert.equal(second.req.reusedSocket, true);
      assert.equal(createCalls, 1);
      assert.equal(connections, 1);
      const name = agent.getName({ host: '127.0.0.1', port });
      assert.ok(name in agent.sockets || name in agent.freeSockets);
    } finally {
      agent.destroy();
      await close(server);
    }
  }

  // Requests without an explicit agent use the exported globalAgent.
  {
    const previous = http.globalAgent;
    const agent = new http.Agent({ keepAlive: true, maxSockets: 1 });
    const useCount = { value: 0 };
    const baseCreateConnection = agent.createConnection;
    agent.createConnection = function createConnection(options, callback) {
      useCount.value += 1;
      return baseCreateConnection.call(this, options, callback);
    };
    const server = http.createServer((req, res) => {
      res.end('global agent');
    });
    await listen(server);
    http.globalAgent = agent;
    try {
      const port = server.address().port;
      const response = await request(http, { host: '127.0.0.1', port, path: '/' });
      assert.equal(response.body, 'global agent');
      assert.equal(useCount.value, 1);
    } finally {
      http.globalAgent = previous;
      agent.destroy();
      await close(server);
    }
  }

  console.log('http and https agent API ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
