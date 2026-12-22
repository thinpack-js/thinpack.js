'use strict';

// process.binding('tty_wrap') exposes the minimal TTY binding used by
// readline-sync and other legacy prompt packages.
const assert = require('node:assert/strict');

const binding = process.binding('tty_wrap');
assert.equal(typeof binding.TTY, 'function');
assert.equal(typeof binding.isTTY, 'function');
assert.equal(binding.UV_TTY_MODE_NORMAL, 0);
assert.equal(binding.UV_TTY_MODE_IO, 2);
assert.equal(binding.UV_TTY_MODE_RAW_VT, 3);
assert.equal(binding.isTTY(-1), false);
assert.equal(binding.isTTY(process.stdout.fd), Boolean(process.stdout.isTTY));

const tty = new binding.TTY(process.stdout.fd, false);
assert.equal(typeof tty.setRawMode, 'function');
assert.equal(typeof tty.setBlocking, 'function');
assert.equal(typeof tty.getWindowSize, 'function');
assert.equal(tty.setBlocking(true), 0);
const size = [0, 0];
assert.equal(tty.getWindowSize(size), 0);
assert.equal(size.length, 2);
assert.equal(typeof tty.setRawMode(false), 'number');
tty.close();

assert.equal(process.binding('tty_wrap'), binding);
console.log('process tty_wrap binding ok');
