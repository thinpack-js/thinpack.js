# Thinpack, Node and Bun performance

Run **Performance** from the GitHub Actions tab on a trusted ref. The manual
Linux x86_64 job builds the checkout’s QuickJS release distribution and uploads
`results.json` and `results.md`. It also adds the Markdown table to the job summary.

To reproduce locally, use x86_64 Linux, Python 3.12+, a C compiler and an extracted
Thinpack QuickJS distribution with `thinpack` next to `link-kit/`.

```sh
python3 tests/benchmarks/run.py --thinpack /path/to/dist/thinpack --output /tmp/thinpack-perf
```

Pass `--bun /path/to/bun` to compare a third runtime in the same alternating run. The
report records the Bun version, executable size and hash, and adds Bun columns to the
Markdown and JSON results. `--downloads /path/to/archives` reuses checked archives from a
previous run or an offline mirror. For a smoke run, add `--case tsc --runs 1 --warmups 0 --pack-runs 1`.
The harness verifies the Node Linux binary archive and the TypeScript tarball
against [`baselines.json`](baselines.json) before extraction. The Node digest comes
from the [official release checksums](https://nodejs.org/en/blog/release/v26.12.0).
The TypeScript tarball matches the SHA-512 integrity in the repository’s
[TS compiler fixture lockfile](../apps/tsc/package-lock.json). Extraction runs no
package installers or lifecycle scripts.

- Node runs each source entry and Thinpack runs the corresponding packed entry.
  Both use the same working directory and workload arguments, with fresh processes
  and a balanced alternating order. Every timed run verifies its result and exit
  code. The `tsc` case checks all 24 emitted JavaScript files.
- The startup fixture measures launch through exit. Other wall times include
  startup, work and shutdown. Synthetic fixtures also time the operation inside
  the process. A small native timer measures wall time and Linux `wait4` peak RSS
  without sampling. RSS tracks the process or its largest waited child. Both
  runtime compile caches are disabled. The harness leaves OS page caches in
  their normal state.
- The HTTP case measures 32 sequential round trips using one connection. The
  client and server are both part of the workload, so the result describes
  loopback round-trip latency. A runner that blocks loopback reports the case as
  unsupported.
- Pack times cover startup, CJS loading and `tsc`. Each pair uses a fresh Thinpack
  pack cache, then reuses that cache for the second pack. Both executables are
  run for validation outside the timed interval. Sizes are raw bytes for the Node
  runtime, Thinpack CLI and each packed executable. Node uses the original source
  files beside its runtime.

JSON retains every measured sample and records runtime hashes, the link kit ID,
the harness commit and runner metadata. Compare repeated runs on matching hardware
and runner images before interpreting changes. Performance values carry no pass/fail
threshold. Failed validations appear in the report and produce a failing exit code.

The Thinpack-authored fixtures follow [Bun’s release benchmark harness](https://github.com/oven-sh/bun/tree/main/bench/site)
for pinned inputs, repeated samples and recorded versions, and
[Node’s benchmark guide](https://github.com/nodejs/node/blob/main/doc/contributing/writing-and-running-benchmarks.md)
for repeated, fixed-workload runtime comparisons. Bun’s
[benchmarking guide](https://bun.com/docs/project/benchmarking) discusses sizing
HTTP load generators for throughput tests. Bun’s public
[GitHub workflows](https://github.com/oven-sh/bun/tree/main/.github/workflows) have
no dedicated benchmark workflow. Its [Buildkite bootstrap](https://github.com/oven-sh/bun/blob/main/.buildkite/bootstrap.yml)
invokes a generated pipeline. The Thinpack job adapts the benchmark method and
uses Thinpack’s release build script.

## Upstream Bun fixtures

Two cases execute byte-for-byte copies of Bun benchmarks with a fixed-iteration
Thinpack adapter. The adapter runs each upstream callback 16 times and times the
whole batch inside the process. Each timed sample checks a SHA-256 digest of the
last result from every callback in registration order. Compare these samples
between Node and Thinpack. Published Bun scores use a different runner and timing
method. [Sources, hashes, and license](fixtures/bun/README.md)

- `bun-hkdf` derives keys for Bun’s 14 synchronous and asynchronous SHA-256 and
  SHA-512 HKDF variants and checks the derived bytes.
- `bun-response-stream` reads in-memory `Response` bodies through a stream reader
  at five fixed sizes from 100 bytes to 1 MiB and checks the byte counts.

```sh
python3 tests/benchmarks/run.py --thinpack /path/to/dist/thinpack --output /tmp/thinpack-bun-perf \
  --case bun-hkdf --case bun-response-stream --runs 1 --warmups 0 --pack-runs 1
```
