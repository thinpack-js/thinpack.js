import { createRequire } from 'module';

const require = createRequire(import.meta.url);
const fixtures = require('./fixtures.js');

export const {
  fixturesDir,
  path,
  fileURL,
  readSync,
  readKey,
  readKeys,
  utf8TestText,
  utf8TestTextPath,
} = fixtures;
export default fixtures;
