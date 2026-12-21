'use strict';

const assert = require('node:assert/strict');
const { Blob } = require('node:buffer');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const root = fs.mkdtempSync(path.join(os.tmpdir(), 'thinpack-open-as-blob-'));

(async () => {
  try {
    const data = 'hello openAsBlob';
    const testfile = path.join(root, 'open-as-blob.txt');
    fs.writeFileSync(testfile, data);
    const missing = path.join(root, 'missing.txt');

    assert.throws(() => fs.openAsBlobSync(missing), {
      code: 'ENOENT',
      syscall: 'stat',
      path: missing,
    });

    for (const input of [testfile, Buffer.from(testfile), pathToFileURL(testfile)]) {
      const blob = fs.openAsBlobSync(input, { type: 'text/plain' });
      assert.ok(blob instanceof Blob);
      assert.equal(blob.size, Buffer.byteLength(data));
      assert.equal(blob.type, 'text/plain');
      assert.equal(await blob.text(), data);
    }

    const promise = fs.openAsBlob(testfile);
    assert.ok(promise instanceof Promise);
    const asyncBlob = await promise;
    assert.ok(asyncBlob instanceof Blob);
    assert.equal(await asyncBlob.text(), data);

    const slicing = path.join(root, 'slice.txt');
    fs.writeFileSync(slicing, '0123456789');
    const sliced = fs.openAsBlobSync(slicing);
    assert.equal(sliced.slice(2, 5).size, 3);
    assert.equal(await sliced.slice(2, 5).text(), '234');
    assert.equal(await sliced.slice(5).text(), '56789');
    assert.equal(await sliced.slice(-3).text(), '789');

    const mutationFile = path.join(root, 'mutation.txt');
    fs.writeFileSync(mutationFile, data);
    const mutated = fs.openAsBlobSync(mutationFile);
    fs.writeFileSync(mutationFile, `${data}!`);
    await assert.rejects(mutated.text(), { name: 'NotReadableError' });

    const sameSizeFile = path.join(root, 'same-size.txt');
    fs.writeFileSync(sameSizeFile, 'hello');
    const sameSize = fs.openAsBlobSync(sameSizeFile);
    fs.writeFileSync(sameSizeFile, 'world');
    fs.utimesSync(sameSizeFile, new Date(), new Date(Date.now() + 1000));
    await assert.rejects(sameSize.text(), { name: 'NotReadableError' });

    const deletedFile = path.join(root, 'deleted.txt');
    fs.writeFileSync(deletedFile, 'gone');
    const deleted = fs.openAsBlobSync(deletedFile);
    fs.unlinkSync(deletedFile);
    await assert.rejects(deleted.text(), { name: 'NotReadableError' });

    const largeData = '0123456789abcdef'.repeat(20000);
    const largeFile = path.join(root, 'large.txt');
    fs.writeFileSync(largeFile, largeData);
    const largeBlob = fs.openAsBlobSync(largeFile);
    assert.equal(largeBlob.size, largeData.length);
    assert.equal(await largeBlob.text(), largeData);
    const arrayBuffer = await largeBlob.arrayBuffer();
    assert.equal(Buffer.from(arrayBuffer).toString(), largeData);

    const reader = largeBlob.stream().getReader();
    let streamedBytes = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      streamedBytes += value.byteLength;
    }
    assert.equal(streamedBytes, largeData.length);

    console.log('fs openAsBlob ok');
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
