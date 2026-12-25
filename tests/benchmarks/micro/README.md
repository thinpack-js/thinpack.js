# Local Offline Microbenchmarks

Fast, self-contained microbenchmarks targeting `thinpack-rt` runtime hot paths and `thinpack` packing / VFS startup without downloading Node/TypeScript archives or building a full Debian link kit.

## Usage

Build release binaries first:

```sh
cargo build --release -p thinpack-cli -p thinpack-rt
```

Run the full suite (default: 5 measured runs, 1 warmup) and save JSON results:

```sh
python3 tests/benchmarks/micro/run.py --output /tmp/micro.json
```

Compare a refactored build against a saved baseline:

```sh
python3 tests/benchmarks/micro/run.py --compare /tmp/baseline_micro.json --output /tmp/after_micro.json
```

Run a subset of workloads:

```sh
python3 tests/benchmarks/micro/run.py --case buffer-alloc-concat --case regexp-hot --case pack-and-vfs
```
