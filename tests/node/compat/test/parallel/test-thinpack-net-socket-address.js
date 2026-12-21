'use strict';

const assert = require('node:assert/strict');
const net = require('node:net');
const util = require('node:util');

const { BlockList, SocketAddress } = net;

assert.equal(typeof SocketAddress, 'function');
assert.equal(require('net').SocketAddress, SocketAddress);
assert.equal(SocketAddress.isSocketAddress(new SocketAddress()), true);
assert.equal(SocketAddress.isSocketAddress({}), false);
assert.equal(SocketAddress.isSocketAddress(null), false);

// Construction, defaults, normalization and properties.
const defaults = new SocketAddress();
assert.equal(defaults.address, '127.0.0.1');
assert.equal(defaults.port, 0);
assert.equal(defaults.family, 'ipv4');
assert.equal(defaults.flowlabel, 0);
assert.deepEqual(defaults.toJSON(), {
  address: '127.0.0.1',
  port: 0,
  family: 'ipv4',
  flowlabel: 0,
});
assert.equal(JSON.stringify(defaults), JSON.stringify(defaults.toJSON()));
assert.deepEqual(Object.keys(defaults), []);
assert.equal(
  util.inspect(defaults),
  "SocketAddress { address: '127.0.0.1', port: 0, family: 'ipv4', flowlabel: 0 }",
);

const ipv4 = new SocketAddress({
  address: '169.254.0.0',
  port: '80',
  family: 'IPv4',
});
assert.equal(ipv4.address, '169.254.0.0');
assert.equal(ipv4.port, 80);
assert.equal(ipv4.family, 'ipv4');
assert.equal(ipv4.flowlabel, 0);
assert.equal(ipv4 instanceof SocketAddress, true);

const ipv4Flowlabel = new SocketAddress({
  address: '1.2.3.4',
  flowlabel: 7,
});
assert.equal(ipv4Flowlabel.flowlabel, 0);

const ipv6Defaults = new SocketAddress({ family: 'ipv6' });
assert.equal(ipv6Defaults.address, '::');
assert.equal(ipv6Defaults.family, 'ipv6');

const ipv6 = new SocketAddress({
  address: '0:0:0:0:0:0:0:1',
  family: 'IPV6',
  port: 443,
  flowlabel: 5,
});
assert.equal(ipv6.address, '::1');
assert.equal(ipv6.port, 443);
assert.equal(ipv6.family, 'ipv6');
assert.equal(ipv6.flowlabel, 5);

const mapped = new SocketAddress({
  address: '0:0:0:0:0:ffff:c000:0280',
  family: 'ipv6',
});
assert.equal(mapped.address, '::ffff:192.0.2.128');

const zoned = new SocketAddress({
  address: 'fe80::1%eth0',
  family: 'ipv6',
});
assert.equal(zoned.address, 'fe80::1');

// Validation.
assert.throws(() => new SocketAddress(null), {
  name: 'TypeError',
  code: 'ERR_INVALID_ARG_TYPE',
});
assert.throws(() => new SocketAddress('1.2.3.4'), {
  code: 'ERR_INVALID_ARG_TYPE',
});
assert.throws(() => new SocketAddress({ family: 'ipv5' }), {
  code: 'ERR_INVALID_ARG_VALUE',
});
assert.throws(() => new SocketAddress({ family: 4 }), {
  code: 'ERR_INVALID_ARG_VALUE',
});
assert.throws(() => new SocketAddress({ address: 123 }), {
  code: 'ERR_INVALID_ARG_TYPE',
});
assert.throws(() => new SocketAddress({ address: '999.1.1.1' }), {
  code: 'ERR_INVALID_ADDRESS',
});
assert.throws(() => new SocketAddress({ address: '01.2.3.4' }), {
  code: 'ERR_INVALID_ADDRESS',
});
assert.throws(() => new SocketAddress({ address: '::1' }), {
  code: 'ERR_INVALID_ADDRESS',
});
assert.throws(
  () => new SocketAddress({ address: '1.2.3.4', family: 'ipv6' }),
  { code: 'ERR_INVALID_ADDRESS' },
);
assert.throws(() => new SocketAddress({ port: 65536 }), {
  name: 'RangeError',
  code: 'ERR_SOCKET_BAD_PORT',
});
assert.throws(() => new SocketAddress({ port: -1 }), {
  code: 'ERR_SOCKET_BAD_PORT',
});
assert.throws(() => new SocketAddress({ port: 1.5 }), {
  code: 'ERR_SOCKET_BAD_PORT',
});
assert.throws(() => new SocketAddress({ flowlabel: -1 }), {
  code: 'ERR_OUT_OF_RANGE',
});
assert.throws(() => new SocketAddress({ flowlabel: '1' }), {
  code: 'ERR_INVALID_ARG_TYPE',
});

// Static parse follows WHATWG IPv4 host parsing and bracketed IPv6 syntax.
for (const [input, expected] of [
  ['1.2.3.4', { address: '1.2.3.4', port: 0, family: 'ipv4' }],
  ['192.168.257:1', { address: '192.168.1.1', port: 1, family: 'ipv4' }],
  ['0xffffffff', { address: '255.255.255.255', port: 0, family: 'ipv4' }],
  ['[1:0::]', { address: '1::', port: 0, family: 'ipv6' }],
  ['[1::8]:123', { address: '1::8', port: 123, family: 'ipv6' }],
  ['[::1]:80', { address: '::1', port: 0, family: 'ipv6' }],
]) {
  const parsed = SocketAddress.parse(input);
  assert.ok(parsed instanceof SocketAddress, input);
  assert.deepEqual(parsed.toJSON(), { ...expected, flowlabel: 0 }, input);
}
for (const input of [
  'not an ip',
  'abc.123',
  '259.1.1.1',
  '12:12:12',
  '1.2.3.4:65536',
  '[::1]:65536',
  '',
]) {
  assert.equal(SocketAddress.parse(input), undefined, input);
}
assert.throws(() => SocketAddress.parse(1), { code: 'ERR_INVALID_ARG_TYPE' });

// BlockList accepts SocketAddress instances like Node.
const block = new BlockList();
const maskStart = new SocketAddress({ address: '169.254.0.0' });
const maskEnd = new SocketAddress({ address: '169.254.0.1' });
block.addRange(maskStart, maskEnd);
assert.equal(block.check('169.254.0.0'), true);
assert.equal(block.check(maskStart), true);
assert.equal(block.check('169.254.0.1'), true);
assert.equal(block.check('169.254.0.2'), false);
assert.deepEqual(block.rules, ['Range: IPv4 169.254.0.0-169.254.0.1']);

const v4 = new SocketAddress({ address: '10.0.0.5', port: 1234 });
const v4b = new SocketAddress({ address: '10.0.0.6' });
const v6 = new SocketAddress({ address: '2001:db8::1', family: 'ipv6' });
const v6b = new SocketAddress({ address: '2001:db8::ff', family: 'ipv6' });

const addresses = new BlockList();
addresses.addAddress(v4);
addresses.addAddress(v6);
addresses.addAddress(v4b, 'bad-family-is-ignored-for-socket-address');
assert.equal(addresses.check(v4), true);
assert.equal(addresses.check('10.0.0.5'), true);
assert.equal(addresses.check('10.0.0.6'), true);
assert.equal(addresses.check(v6), true);
assert.equal(addresses.check('2001:db8::1', 'IPv6'), true);
assert.equal(addresses.check('2001:db8::2', 'ipv6'), false);
assert.deepEqual(addresses.rules, [
  'Address: IPv4 10.0.0.6',
  'Address: IPv6 2001:db8::1',
  'Address: IPv4 10.0.0.5',
]);
assert.equal(addresses.size, 3);

const ranges = new BlockList();
ranges.addRange(v6, v6b);
assert.equal(ranges.check('2001:db8::80', 'ipv6'), true);
assert.equal(ranges.check('2001:db8::100', 'ipv6'), false);
assert.deepEqual(ranges.rules, ['Range: IPv6 2001:db8::1-2001:db8::ff']);
assert.throws(() => ranges.addRange(v6b, v6), {
  code: 'ERR_INVALID_ARG_VALUE',
});
ranges.removeRange(v6, v6b);
assert.equal(ranges.size, 0);

const subnets = new BlockList();
subnets.addSubnet(new SocketAddress({ address: '192.168.1.0' }), 24);
subnets.addSubnet(new SocketAddress({ address: 'fc00::', family: 'ipv6' }), 7);
assert.equal(subnets.check('192.168.1.42'), true);
assert.equal(subnets.check('192.168.2.1'), false);
assert.equal(subnets.check('fd00::1', 'ipv6'), true);
assert.equal(subnets.check('::ffff:192.168.1.42', 'ipv6'), true);
assert.deepEqual(subnets.rules, [
  'Subnet: IPv6 fc00::/7',
  'Subnet: IPv4 192.168.1.0/24',
]);
subnets.removeSubnet(new SocketAddress({ address: '192.168.1.0' }), 24);
assert.equal(subnets.check('192.168.1.42'), false);
assert.equal(subnets.size, 1);
assert.throws(
  () => subnets.addSubnet(new SocketAddress({ address: '1.2.3.4' }), 33),
  { code: 'ERR_OUT_OF_RANGE' },
);
assert.throws(
  () => subnets.addSubnet(new SocketAddress({ address: '1.2.3.4' }), '24'),
  { code: 'ERR_INVALID_ARG_TYPE' },
);

const removals = new BlockList();
const removable = new SocketAddress({ address: '10.1.2.3' });
removals.addAddress(removable);
removals.removeAddress(removable);
assert.equal(removals.check(removable), false);

const batch = new BlockList();
batch.addAddresses([v4, v4b]);
assert.equal(batch.check(v4), true);
assert.equal(batch.check(v4b), true);
assert.throws(() => batch.addAddresses('10.0.0.1'), {
  code: 'ERR_INVALID_ARG_TYPE',
});
assert.throws(() => batch.addAddress('10.0.0.1', null), {
  code: 'ERR_INVALID_ARG_TYPE',
});
assert.throws(() => batch.addAddress({ address: '10.0.0.1' }), {
  code: 'ERR_INVALID_ARG_TYPE',
});

// WHATWG host parsing details and canonical mixed-family BlockList addresses.
assert.equal(SocketAddress.parse('%31.2.3.4').address, '1.2.3.4');
assert.equal(SocketAddress.parse('\t127.0.0.1:80').address, '127.0.0.1');
assert.equal(SocketAddress.parse('//1.2.3.4:80').address, '1.2.3.4');
assert.equal(SocketAddress.parse('[::1%25eth0]:80'), undefined);
assert.equal(SocketAddress.parse('[fe80::1%eth0]:80'), undefined);

const mappedList = new BlockList();
mappedList.addAddress('1.2.3.4', 'ipv4');
mappedList.addAddress('::ffff:1.2.3.4', 'ipv6');
assert.equal(mappedList.size, 1);
assert.deepEqual(mappedList.rules, ['Address: IPv6 ::ffff:1.2.3.4']);
mappedList.removeAddress('1.2.3.4', 'ipv4');
assert.equal(mappedList.size, 0);

const atomic = new BlockList();
assert.throws(() => atomic.addAddresses(['1.2.3.4', 7], 'ipv4'), {
  code: 'ERR_INVALID_ARG_TYPE',
  message: /"addresses\[1\]"/,
});
assert.equal(atomic.size, 0);

console.log('net socket address ok');
