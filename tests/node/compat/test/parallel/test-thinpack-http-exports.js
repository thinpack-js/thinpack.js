'use strict';

// http.ClientRequest and http.OutgoingMessage are exported and share Node's
// prototype chain; public ClientRequest construction reaches a real server.
const assert = require('node:assert/strict');
const http = require('node:http');
const Stream = require('node:stream');

assert.equal(typeof http.ClientRequest, 'function');
assert.equal(typeof http.OutgoingMessage, 'function');
assert.equal(Object.getPrototypeOf(http.ClientRequest), http.OutgoingMessage);
assert.equal(Object.getPrototypeOf(http.ServerResponse), http.OutgoingMessage);
assert.ok(http.ClientRequest.prototype instanceof http.OutgoingMessage);
assert.ok(http.ServerResponse.prototype instanceof http.OutgoingMessage);
assert.ok(http.OutgoingMessage.prototype instanceof Stream);
assert.equal(typeof http.ClientRequest.prototype.destroy, 'function');

const message = new http.OutgoingMessage();
assert.equal(message.headersSent, false);
assert.equal(message.destroyed, false);
message.setHeader('X-Word', 'value');
assert.equal(message.getHeader('x-word'), 'value');
assert.equal(Object.getPrototypeOf(message.getHeaders()), null);
assert.deepEqual({ ...message.getHeaders() }, { 'x-word': 'value' });
assert.deepEqual(message.getHeaderNames(), ['x-word']);
assert.equal(message.hasHeader('X-Word'), true);
message.removeHeader('x-word');
assert.equal(message.hasHeader('x-word'), false);
message.destroy();
assert.equal(message.destroyed, true);

(async () => {
  const server = http.createServer((req, res) => {
    res.end(req.method + ' ' + req.url);
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  try {
    const body = await new Promise((resolve, reject) => {
      const req = new http.ClientRequest({
        host: '127.0.0.1',
        port: server.address().port,
        path: '/public-constructor',
      }, (res) => {
        assert.ok(req instanceof http.ClientRequest);
        let text = '';
        res.setEncoding('utf8');
        res.on('data', (chunk) => { text += chunk; });
        res.on('end', () => resolve(text));
      });
      req.on('error', reject);
      req.end();
    });
    assert.equal(body, 'GET /public-constructor');
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
  console.log('http exports ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
