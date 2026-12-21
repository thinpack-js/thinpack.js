'use strict';

const assert = require('node:assert/strict');
const net = require('node:net');

const listen = (server, options) => new Promise((resolve, reject) => {
  server.once('error', reject);
  server.listen(options, resolve);
});

const connect = (options) => new Promise((resolve, reject) => {
  const socket = net.connect(options);
  socket.once('connect', () => resolve(socket));
  socket.once('error', reject);
});

const close = (server) => new Promise((resolve) => {
  server.closeAllConnections?.();
  server.close(resolve);
});

(async () => {
  const ipv6Available = await new Promise((resolve) => {
    const probe = net.createServer();
    probe.once('error', () => resolve(false));
    probe.listen({ port: 0, host: '::1' }, () => {
      probe.close(() => resolve(true));
    });
  });

  // listen(port) without a host uses Node's unspecified address: dual-stack
  // `::` when IPv6 is available, with a `0.0.0.0` fallback otherwise.
  const dual = net.createServer((socket) => socket.on('error', () => {}));
  await listen(dual, { port: 0 });
  const dualAddress = dual.address();
  assert.ok(dualAddress.port > 0);
  if (ipv6Available) {
    assert.deepEqual(
      { address: dualAddress.address, family: dualAddress.family },
      { address: '::', family: 'IPv6' },
    );
    const v6 = await connect({ port: dualAddress.port, host: '::1' });
    v6.destroy();
    // IPv4 connections reach the dual-stack listener as IPv4-mapped addresses.
    const v4 = await connect({ port: dualAddress.port, host: '127.0.0.1' });
    v4.destroy();
  } else {
    assert.deepEqual(
      { address: dualAddress.address, family: dualAddress.family },
      { address: '0.0.0.0', family: 'IPv4' },
    );
  }
  await close(dual);

  if (ipv6Available) {
    const only6 = net.createServer((socket) => socket.on('error', () => {}));
    await listen(only6, { port: 0, ipv6Only: true });
    const only6Address = only6.address();
    assert.equal(only6Address.address, '::');
    assert.equal(only6Address.family, 'IPv6');
    const v6 = await connect({ port: only6Address.port, host: '::1' });
    v6.destroy();
    await assert.rejects(
      connect({ port: only6Address.port, host: '127.0.0.1' }),
      (error) => error.code === 'ECONNREFUSED',
    );
    await close(only6);
  }

  const v4Only = net.createServer((socket) => socket.on('error', () => {}));
  await listen(v4Only, { port: 0, host: '127.0.0.1' });
  const v4Address = v4Only.address();
  assert.deepEqual(
    { address: v4Address.address, family: v4Address.family },
    { address: '127.0.0.1', family: 'IPv4' },
  );
  const client = await connect({ port: v4Address.port, host: '127.0.0.1' });
  client.destroy();
  await close(v4Only);

  console.log('net listen default address ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
