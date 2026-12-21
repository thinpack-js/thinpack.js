'use strict';

// HTTP server response timeout, Keep-Alive header, and connection-deadline
// behavior: res.setTimeout/req.setTimeout callbacks, advisory Keep-Alive
// headers, connection-start header/request deadlines, and timer cleanup across
// keep-alive and streaming responses.

const assert = require('node:assert/strict');
const http = require('node:http');
const net = require('node:net');

const listen = (server) => new Promise((resolve, reject) => {
  server.once('error', reject);
  server.listen(0, '127.0.0.1', () => resolve(server.address().port));
});

const close = (server) => new Promise((resolve) => server.close(resolve));

const delay = (milliseconds) => new Promise((resolve) => {
  setTimeout(resolve, milliseconds);
});

const get = (port) => new Promise((resolve, reject) => {
  const req = http.get({
    host: '127.0.0.1',
    port,
    path: '/',
    agent: false,
  }, (res) => {
    let body = '';
    res.setEncoding('utf8');
    res.on('data', (chunk) => { body += chunk; });
    res.on('end', () => resolve({ status: res.statusCode, body }));
  });
  req.once('error', reject);
});

// Read the response head (through its terminating blank line), then close the
// client socket so keep-alive servers do not hold the test open.
const firstResponseHead = (port, payload) => new Promise((resolve, reject) => {
  const socket = net.connect(port, '127.0.0.1');
  let data = '';
  const timer = setTimeout(() => {
    socket.destroy();
    reject(new Error('timed out waiting for response headers'));
  }, 2000);
  socket.setEncoding('utf8');
  socket.on('data', (chunk) => {
    data += chunk;
    const end = data.indexOf('\r\n\r\n');
    if (end === -1) return;
    clearTimeout(timer);
    socket.destroy();
    resolve(data.slice(0, end + 4));
  });
  socket.once('error', reject);
  socket.once('connect', () => socket.write(payload));
});

const closedExchange = (port, payload) => new Promise((resolve, reject) => {
  const socket = net.connect(port, '127.0.0.1');
  let data = '';
  const timer = setTimeout(() => {
    socket.destroy();
    reject(new Error('exchange did not close'));
  }, 2000);
  socket.setEncoding('utf8');
  socket.on('data', (chunk) => { data += chunk; });
  socket.once('error', reject);
  socket.once('close', () => {
    clearTimeout(timer);
    resolve(data);
  });
  socket.once('connect', () => {
    if (payload !== null) socket.write(payload);
  });
});

(async () => {
  assert.throws(
    () => http.createServer({ headersTimeout: 100, requestTimeout: 50 }),
    { code: 'ERR_OUT_OF_RANGE' },
  );

  // The Keep-Alive response header is advisory and reflects the server's
  // keepAliveTimeout rounded down to whole seconds. An explicit Keep-Alive or
  // Connection header suppresses the generated one, and timeout 0 omits it.
  const checkHead = async (options, handler, check) => {
    const server = http.createServer(options, handler);
    const port = await listen(server);
    try {
      const head = await firstResponseHead(
        port,
        'GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n',
      );
      check(head);
    } finally {
      await close(server);
    }
  };
  const replyOk = (req, res) => {
    res.setHeader('content-length', '2');
    res.end('ok');
  };
  await checkHead({}, replyOk, (head) => {
    assert.match(head, /\r\nConnection: keep-alive\r\n/);
    assert.match(head, /\r\nKeep-Alive: timeout=5\r\n/i);
  });
  await checkHead({ keepAliveTimeout: 12010 }, replyOk, (head) => {
    assert.match(head, /\r\nKeep-Alive: timeout=12\r\n/i);
  });
  await checkHead({ keepAliveTimeout: 0 }, replyOk, (head) => {
    assert.match(head, /\r\nConnection: keep-alive\r\n/);
    assert.doesNotMatch(head, /Keep-Alive:/i);
  });
  await checkHead({ keepAliveTimeout: 12010 }, (req, res) => {
    res.setHeader('Keep-Alive', 'timeout=50');
    replyOk(req, res);
  }, (head) => {
    assert.equal((head.match(/^keep-alive:/gim) ?? []).length, 1);
    assert.match(head, /^keep-alive: timeout=50\r$/im);
  });
  await checkHead({ keepAliveTimeout: 12010 }, (req, res) => {
    res.setHeader('Connection', 'keep-alive');
    replyOk(req, res);
  }, (head) => {
    assert.match(head, /\r\nConnection: keep-alive\r\n/);
    assert.doesNotMatch(head, /Keep-Alive:/i);
  });
  await checkHead({ keepAliveTimeout: 12010 }, (req, res) => {
    res.setHeader('Connection', 'close');
    replyOk(req, res);
  }, (head) => {
    assert.match(head, /\r\nConnection: close\r\n/);
    assert.doesNotMatch(head, /Keep-Alive:/i);
  });

  // maxRequestsPerSocket is advertised in the Keep-Alive header and the final
  // allowed response asks the client to close.
  {
    const server = http.createServer({ keepAliveTimeout: 12010 }, replyOk);
    server.maxRequestsPerSocket = 2;
    const port = await listen(server);
    try {
      const socket = net.connect(port, '127.0.0.1');
      let data = '';
      socket.setEncoding('utf8');
      const closed = new Promise((resolve, reject) => {
        socket.once('error', reject);
        socket.once('close', resolve);
      });
      socket.on('data', (chunk) => { data += chunk; });
      await new Promise((resolve, reject) => {
        socket.once('connect', resolve);
        socket.once('error', reject);
      });
      socket.write('GET /1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n');
      while ((data.match(/HTTP\/1\.1 200 OK/g) ?? []).length < 1) {
        await delay(5);
      }
      socket.write(
        'GET /2 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n',
      );
      await closed;
      const responses = data.split('HTTP/1.1 200 OK').slice(1);
      assert.equal(responses.length, 2);
      assert.match(responses[0], /\r\nKeep-Alive: timeout=12, max=2\r\n/i);
      assert.match(responses[1], /\r\nConnection: close\r\n/);
      assert.doesNotMatch(responses[1], /Keep-Alive:/i);
    } finally {
      await close(server);
    }
  }

  // ServerResponse.setTimeout works before a socket is assigned.
  {
    const response = new http.ServerResponse({
      method: 'GET',
      url: '/',
      httpVersion: '1.1',
      httpVersionMajor: 1,
      httpVersionMinor: 1,
      headers: {},
    });
    let received;
    assert.equal(response.setTimeout(23), response);
    response.emit('socket', {
      setTimeout(milliseconds) {
        received = milliseconds;
      },
    });
    assert.equal(received, 23);
  }

  // res.setTimeout fires the response timeout event, and a handled timeout is
  // advisory: the response can still finish on the same connection.
  {
    let responseRef;
    let socketRef;
    let calls = 0;
    let callbackThis;
    let callbackSocket;
    const server = http.createServer((req, res) => {
      responseRef = res;
      socketRef = req.socket;
      assert.equal(res.setTimeout(40, function(socket) {
        calls += 1;
        callbackThis = this;
        callbackSocket = socket;
        res.setHeader('content-length', '2');
        res.end('ok');
      }), res);
    });
    const port = await listen(server);
    try {
      const result = await get(port);
      assert.deepEqual(result, { status: 200, body: 'ok' });
      assert.equal(calls, 1);
      assert.equal(callbackThis, responseRef);
      assert.equal(callbackSocket, socketRef);
    } finally {
      await close(server);
    }
  }

  // res.setTimeout(0) disables a previously configured response timeout.
  {
    let timedOut = 0;
    const server = http.createServer((req, res) => {
      res.setTimeout(30, () => { timedOut += 1; });
      res.setTimeout(0);
      setTimeout(() => {
        res.setHeader('content-length', '2');
        res.end('ok');
      }, 80);
    });
    const port = await listen(server);
    try {
      assert.deepEqual(await get(port), { status: 200, body: 'ok' });
      assert.equal(timedOut, 0);
    } finally {
      await close(server);
    }
  }

  // Destroying a timed-out response destroys its socket.
  {
    let calls = 0;
    const server = http.createServer((req, res) => {
      res.setTimeout(40, () => {
        calls += 1;
        res.destroy();
      });
    });
    const port = await listen(server);
    try {
      assert.equal(
        await closedExchange(port, 'GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n'),
        '',
      );
      assert.equal(calls, 1);
    } finally {
      await close(server);
    }
  }

  // req.setTimeout reports the timeout on the request itself and passes the
  // socket, rather than firing directly from the socket timer.
  {
    let reqRef;
    let calls = 0;
    let callbackThis;
    let callbackSocket;
    const server = http.createServer((req, res) => {
      reqRef = req;
      assert.equal(req.setTimeout(40, function(socket) {
        calls += 1;
        callbackThis = this;
        callbackSocket = socket;
        socket.destroy();
      }), req);
    });
    const port = await listen(server);
    try {
      await closedExchange(
        port,
        'POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 5\r\n\r\n',
      );
      assert.equal(calls, 1);
      assert.equal(callbackThis, reqRef);
      assert.equal(callbackSocket, reqRef.socket);
      assert.equal(reqRef.complete, false);
    } finally {
      await close(server);
    }
  }

  // A connection that never sends a byte still receives the 408 once its
  // headers (or request) deadline expires.
  for (const options of [
    { headersTimeout: 50, requestTimeout: 0, keepAliveTimeout: 0,
      connectionsCheckingInterval: 10 },
    { headersTimeout: 0, requestTimeout: 50, keepAliveTimeout: 0,
      connectionsCheckingInterval: 10 },
  ]) {
    const server = http.createServer(options, () => {
      throw new Error('request listener must not run for an idle connection');
    });
    const port = await listen(server);
    try {
      assert.equal(
        await closedExchange(port, null),
        'HTTP/1.1 408 Request Timeout\r\nConnection: close\r\n\r\n',
      );
    } finally {
      await close(server);
    }
  }

  // Completed requests clear their deadlines, so an idle keep-alive connection
  // is not timed out by headersTimeout/requestTimeout and can serve a later
  // request.
  {
    const server = http.createServer({
      headersTimeout: 60,
      requestTimeout: 0,
      keepAliveTimeout: 0,
      connectionsCheckingInterval: 10,
    }, (req, res) => {
      res.setHeader('content-length', '2');
      res.end('ok');
    });
    const port = await listen(server);
    try {
      const socket = net.connect(port, '127.0.0.1');
      let data = '';
      socket.setEncoding('utf8');
      socket.on('data', (chunk) => { data += chunk; });
      await new Promise((resolve, reject) => {
        socket.once('connect', resolve);
        socket.once('error', reject);
      });
      socket.write('GET /1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n');
      while (!data.endsWith('ok')) await delay(5);
      await delay(120);
      assert.equal(socket.destroyed, false);
      assert.doesNotMatch(data, /408/);
      socket.write(
        'GET /2 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n',
      );
      await new Promise((resolve, reject) => {
        socket.once('close', resolve);
        socket.once('error', reject);
      });
      assert.equal((data.match(/HTTP\/1\.1 200 OK/g) ?? []).length, 2);
      assert.doesNotMatch(data, /408/);
    } finally {
      await close(server);
    }
  }

  // requestTimeout only covers receiving the request; a streaming response
  // after the request completed must not be aborted.
  {
    const server = http.createServer({
      headersTimeout: 0,
      requestTimeout: 60,
      keepAliveTimeout: 0,
      connectionsCheckingInterval: 10,
    }, (req, res) => {
      res.writeHead(200, { 'content-length': '4' });
      res.write('pa');
      setTimeout(() => res.end('rt'), 120);
    });
    const port = await listen(server);
    try {
      assert.deepEqual(await get(port), { status: 200, body: 'part' });
    } finally {
      await close(server);
    }
  }

  // A response timeout is replaced by the keep-alive idle deadline when the
  // response finishes, so it cannot fire while the connection idles.
  {
    let responseTimedOut = 0;
    const server = http.createServer((req, res) => {
      res.setTimeout(40, () => { responseTimedOut += 1; });
      res.setHeader('content-length', '2');
      res.end('ok');
    });
    const port = await listen(server);
    try {
      const socket = net.connect(port, '127.0.0.1');
      let data = '';
      socket.setEncoding('utf8');
      socket.on('data', (chunk) => { data += chunk; });
      await new Promise((resolve, reject) => {
        socket.once('connect', resolve);
        socket.once('error', reject);
      });
      socket.write('GET /1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n');
      while (!data.endsWith('ok')) await delay(5);
      await delay(100);
      assert.equal(responseTimedOut, 0);
      assert.equal(socket.destroyed, false);
      socket.write(
        'GET /2 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n',
      );
      await new Promise((resolve, reject) => {
        socket.once('close', resolve);
        socket.once('error', reject);
      });
      assert.equal((data.match(/HTTP\/1\.1 200 OK/g) ?? []).length, 2);
    } finally {
      await close(server);
    }
  }

  // Destroying an incomplete server request aborts it, destroys its socket,
  // and closes its pending response.
  {
    let requestRef;
    let resolveResClosed;
    const resClosed = new Promise((resolve) => { resolveResClosed = resolve; });
    const server = http.createServer((req, res) => {
      requestRef = req;
      res.once('close', resolveResClosed);
      req.destroy(new Error('destroy request'));
    });
    const port = await listen(server);
    try {
      const error = await new Promise((resolve) => {
        const req = http.get({
          host: '127.0.0.1',
          port,
          path: '/',
          agent: false,
        });
        req.once('error', resolve);
      });
      assert.equal(error.code, 'ECONNRESET');
      assert.equal(error.message, 'socket hang up');
      await resClosed;
      assert.equal(requestRef.aborted, true);
      assert.equal(requestRef.destroyed, true);
    } finally {
      await close(server);
    }
  }

  // Non-numeric timeout properties are ignored rather than crashing the
  // connection checker.
  {
    const server = http.createServer();
    server.headersTimeout = 'not-a-number';
    server.requestTimeout = 0;
    server.keepAliveTimeout = 0;
    const port = await listen(server);
    try {
      const socket = net.connect(port, '127.0.0.1');
      socket.on('error', () => {});
      await new Promise((resolve, reject) => {
        socket.once('connect', resolve);
        socket.once('error', reject);
      });
      await delay(80);
      assert.equal(socket.destroyed, false);
      socket.destroy();
    } finally {
      await close(server);
    }
  }
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
