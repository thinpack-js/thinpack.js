'use strict';

// https keeps its own ClientRequest path, so patching http.request/http.get
// (as global-agent does) does not intercept HTTPS requests.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const https = require('node:https');

const fixture = (name) => fs.readFileSync(
  path.join(__dirname, '..', 'fixtures', 'tls', name),
);

(async () => {
  assert.notEqual(https.get, http.get);
  assert.notEqual(https.request, http.request);

  const server = https.createServer({
    key: fixture('server.key'),
    cert: fixture('server.pem'),
  }, (req, res) => {
    res.end(req.url);
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const originalRequest = http.request;
  const originalGet = http.get;
  http.request = () => { throw new Error('patched http.request was called'); };
  http.get = () => { throw new Error('patched http.get was called'); };
  try {
    const port = server.address().port;
    const body = await new Promise((resolve, reject) => {
      const req = https.get({
        host: '127.0.0.1',
        port,
        path: '/secure',
        servername: 'localhost',
        ca: fixture('ca.pem'),
      }, (res) => {
        let text = '';
        res.setEncoding('utf8');
        res.on('data', (chunk) => { text += chunk; });
        res.on('end', () => resolve(text));
      });
      req.on('error', reject);
    });
    assert.equal(body, '/secure');
  } finally {
    http.request = originalRequest;
    http.get = originalGet;
    await new Promise((resolve) => server.close(resolve));
  }
  console.log('https request isolation ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
