# App fixtures

One npm project per program in the README's comparison tables, measured by `cargo xtask apps`.
`package.json` pins the version and `package-lock.json` the transitive tree, so an artifact
only changes size when the tree or the runtime does. The command installs each fixture with
`npm ci --ignore-scripts` and packs it with the default CLI in the Linux x64 GNU QuickJS
release distribution.

A fixture can name a `compile` source in the app table. The command then compiles it with the
packed artifact to `target/apps/<name>-compile` and requires the emitted JavaScript to equal
the `.js` file beside the source. The `tsc` fixture uses this to prove its payload carries the
standard library declarations: `--version` alone also succeeds when they are missing.

## Adding or bumping an app

The app table, its entry point and the files `--include` has to carry live in
`xtask/src/apps.rs`; the fixture directory is named after the artifact.

```sh
(cd tests/apps/prettier && npm install prettier@<version> --package-lock-only)
scripts/link-kit/dist.sh dist
cargo xtask apps --write-baseline        # records every app, reviewed as a diff
```

`--write-baseline` refuses `--only`: a partial measurement must not shrink the baseline to
the apps it happened to run.

Record the baseline using the Debian 12 release builder and the pinned toolchain. Use
`--dist <unpacked-release-directory>` to measure an archive extracted outside `dist/`.
The gate checks both raw and gzip bytes against the same 1% threshold.

The Size workflow also reports a local `hello` fixture (`console.log('hello')`).
It links the required capabilities, runs the executable, and reports its exact raw
and gzip sizes separately. It does not install npm packages or affect the app baseline.
