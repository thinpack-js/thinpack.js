# Bun benchmark sources

The files below come from `oven-sh/bun` at commit
`87cb532dc8681437cdbbf19d612f9cccabdd0037`. Their bytes are unchanged.

| Upstream path | SHA-256 |
| --- | --- |
| [`bench/crypto/hkdf.mjs`](https://github.com/oven-sh/bun/blob/87cb532dc8681437cdbbf19d612f9cccabdd0037/bench/crypto/hkdf.mjs) | `e30fd8ce075a718e96ac5167847a58b8ccd22c8fb70ad8a0794db85131541ecf` |
| [`bench/snippets/response-body-stream.mjs`](https://github.com/oven-sh/bun/blob/87cb532dc8681437cdbbf19d612f9cccabdd0037/bench/snippets/response-body-stream.mjs) | `63d1ff30904afa63d579006eec17d532247b12142dd5131dc87fa73a81a1fd7e` |
| [`LICENSE.md`](https://github.com/oven-sh/bun/blob/87cb532dc8681437cdbbf19d612f9cccabdd0037/LICENSE.md) | `6754170e072ba56411f9e1dbad7d2ab803326a5e9a9b92e625bda1fa311a7f7e` |

The Bun contributors’ JavaScript fixtures are covered by the MIT declaration in
the accompanying [upstream license](LICENSE.md). The pinned license gives the
declaration without a separate Bun copyright line or the standard permission
text. [`MIT.txt`](MIT.txt) supplies the full MIT terms from the
[SPDX license list](https://github.com/spdx/license-list-data/blob/v3.27.0/text/MIT.txt).

Thinpack supplies [`bench/runner.mjs`](bench/runner.mjs) for the two upstream
imports of `../runner.mjs`. It registers callbacks in source order, runs each
callback 16 times, and awaits async callbacks. After timing, it converts derived
keys to hex, keeps byte counts as numbers, and hashes the JSON array of final
outputs. The two fixtures use only built-in APIs and fixed in-memory inputs.
