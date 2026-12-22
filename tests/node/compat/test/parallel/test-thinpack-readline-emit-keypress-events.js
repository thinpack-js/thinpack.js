'use strict';

// readline.emitKeypressEvents decodes terminal key sequences for prompts.
const assert = require('node:assert/strict');
const readline = require('node:readline');
const { PassThrough } = require('node:stream');

assert.equal(typeof readline.emitKeypressEvents, 'function');

const input = new PassThrough();
const events = [];
readline.emitKeypressEvents(input, { escapeCodeTimeout: 20 });
readline.emitKeypressEvents(input, { escapeCodeTimeout: 20 });
input.on('keypress', (str, key) => {
  events.push([str, key]);
});

input.write('\x1b[A');
input.write('\r');
input.write('\x03');
input.write('a');
input.write('A');
input.write('\x1b[1;5C');
input.write('\x1b[Z');
input.write(Buffer.from('中').subarray(0, 1));
input.write(Buffer.from('中').subarray(1));

const expected = [
  [undefined, 'up', false, false],
  ['\r', 'return', false, false],
  ['\x03', 'c', true, false],
  ['a', 'a', false, false],
  ['A', 'a', false, true],
  [undefined, 'right', true, false],
  [undefined, 'tab', false, true],
  ['中', undefined, false, false],
];

setTimeout(() => {
  assert.equal(events.length, expected.length);
  for (let index = 0; index < expected.length; index += 1) {
    const [str, key] = events[index];
    const [expectedStr, expectedName, ctrl, shift] = expected[index];
    assert.equal(str, expectedStr);
    assert.equal(key.name, expectedName);
    assert.equal(key.ctrl, ctrl);
    assert.equal(key.shift, shift);
  }

  // prompts creates an Interface first and passes it as the keypress interface.
  const promptInput = new PassThrough();
  const rl = readline.createInterface({
    input: promptInput,
    escapeCodeTimeout: 20,
  });
  assert.equal(rl.escapeCodeTimeout, 20);
  readline.emitKeypressEvents(promptInput, rl);
  const promptKeys = [];
  promptInput.on('keypress', (str, key) => {
    promptKeys.push([str, key.name]);
  });
  promptInput.write('\x1b[B');
  promptInput.write('\x1b');
  setTimeout(() => {
    assert.deepEqual(promptKeys, [
      [undefined, 'down'],
      [undefined, 'escape'],
    ]);
    rl.close();
    console.log('readline emitKeypressEvents ok');
  }, 40);
}, 20);
