'use strict';

const assert = require('node:assert/strict');
const http = require('node:http');

assert.equal(typeof EventSource, 'function');
assert.equal(EventSource.CONNECTING, 0);
assert.equal(EventSource.OPEN, 1);
assert.equal(EventSource.CLOSED, 2);

const server = http.createServer((req, res) => {
  assert.equal(req.headers.accept, 'text/event-stream');
  res.writeHead(200, { 'content-type': 'text/event-stream; charset=utf-8' });
  res.write(': comment\n');
  res.write('id: 7\n');
  res.write('data: hello\n');
  res.write('data: world\n\n');
  res.write('event: ping\n');
  res.write('data: pong\n\n');
});

server.listen(0, '127.0.0.1', () => {
  const { port } = server.address();
  const es = new EventSource(`http://127.0.0.1:${port}/events`);
  assert.equal(es.readyState, EventSource.CONNECTING);
  const received = [];
  es.addEventListener('open', () => {
    assert.equal(es.readyState, EventSource.OPEN);
    received.push('open');
  });
  es.onmessage = (event) => {
    assert.equal(event.data, 'hello\nworld');
    assert.equal(event.lastEventId, '7');
    received.push('message');
  };
  es.addEventListener('ping', (event) => {
    assert.equal(event.data, 'pong');
    assert.equal(event.lastEventId, '7');
    received.push('ping');
    es.close();
    assert.equal(es.readyState, EventSource.CLOSED);
    server.close();
    assert.deepEqual(received, ['open', 'message', 'ping']);
  });
});
