//! Explicit `--asset` entries opt a packed app into the `node:sea` asset
//! surface; an ordinary packed app reports `isSea() === false` (covered by
//! `packed::sea-default-not-sea`).

use super::super::{Cli, Outcome};
use super::{TempDir, build_packed_payload_with_assets, run_binary};

pub(super) const NAME: &str = "packed::sea-with-assets";
const DIRECTORY: &str = "sea-with-assets";
const ENTRY: &str = "/__thinpack__/main.js";

const FILES: &[(&str, &str)] = &[(
    ENTRY,
    r#"
const assert = require('node:assert/strict');
const sea = require('node:sea');

assert.equal(sea.isSea(), true);
assert.deepEqual(sea.getAssetKeys(), ['alpha.txt', 'config.json']);

const raw = sea.getRawAsset('alpha.txt');
assert.equal(raw instanceof ArrayBuffer, true);
assert.equal(new TextDecoder().decode(raw), 'alpha bytes');
assert.equal(sea.getAsset('alpha.txt', 'utf8'), 'alpha bytes');
assert.equal(sea.getAsset('config.json', 'utf8'), '{"ok":true}\n');
assert.equal(sea.getAsset('alpha.txt', 'utf8'), 'alpha bytes');
assert.deepEqual(sea.getAssetKeys(), ['alpha.txt', 'config.json']);

const blob = sea.getAssetAsBlob('alpha.txt', { type: 'text/plain' });
assert.equal(blob.size, 11);
assert.equal(blob.type, 'text/plain');

assert.throws(() => sea.getAsset('missing'), {
  code: 'ERR_SINGLE_EXECUTABLE_APPLICATION_ASSET_NOT_FOUND',
});
assert.throws(() => sea.getRawAsset('missing'), {
  code: 'ERR_SINGLE_EXECUTABLE_APPLICATION_ASSET_NOT_FOUND',
});
assert.throws(() => sea.getAssetAsBlob('missing'), {
  code: 'ERR_SINGLE_EXECUTABLE_APPLICATION_ASSET_NOT_FOUND',
});
console.log('sea assets ok');
"#,
)];

const ASSETS: &[(&str, &[u8])] = &[
    ("config.json", b"{\"ok\":true}\n"),
    ("alpha.txt", b"alpha bytes"),
];

pub(super) fn matches(cli: &Cli) -> bool {
    cli.matches(NAME)
}

pub(super) fn print_list(cli: &Cli) {
    if matches(cli) {
        println!("{NAME}");
    }
}

pub(super) fn run_test() -> Outcome {
    let directory = match TempDir::new(DIRECTORY) {
        Ok(directory) => directory,
        Err(error) => {
            return Outcome::Failed(format!("cannot create test directory: {error}"));
        }
    };
    let binary = match build_packed_payload_with_assets(
        ENTRY,
        FILES,
        ASSETS,
        &["assert", "sea"],
        directory.path(),
    ) {
        Ok(binary) => binary,
        Err(error) => {
            return Outcome::Failed(format!("cannot build packed test executable: {error}"));
        }
    };
    run_binary(&binary, directory.path(), None, Some("sea assets ok"))
}
