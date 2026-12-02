# 5. Contracts and errors


Validate external input with ordinary control flow and return a meaningful error. Assert
facts that a correct implementation has already established. An attacker supplying malformed
input is not an internal invariant failure.

| Situation | Preferred response |
| --- | --- |
| Invalid user input, protocol data, or configuration | A typed error with bounded context |
| Expected missing value | `Option`, or a domain error if absence violates the request |
| Corrupt internal relationship | `assert!` or an explicit invariant failure |
| Expensive redundant development check | `debug_assert!` |
| Unavailable optional tool | Explicit unavailable status; no fabricated success |

`assert!` remains active in release builds; `debug_assert!` normally does not. Neither should
replace a recoverable input check. Never put required mutation inside an assertion expression.
See [Rust's assertion documentation](https://doc.rust-lang.org/std/macro.assert.html).

Library errors should be structured enough for callers to decide what to do. Preserve the
cause when adding context. Human-readable text is for people, not a stable parsing protocol.
Keep sensitive paths, credentials, and payloads out of default messages.

Use `?` to propagate failure where the caller owns recovery. Match explicitly when a failure
changes cleanup, retry policy, or state. Do not silently discard `Result` with `let _ =` unless
the operation is intentionally best-effort and its loss is recorded or justified.

Avoid `unwrap()` and `expect()` on external data, I/O, lock acquisition, and subprocess results.
An `expect()` for a proven internal property needs that proof nearby. Tests may use these
methods to make failures immediate and readable.

Panic is not ordinary error handling. Do not use `catch_unwind` as general recovery from
corrupted state. Destructors must not depend on successfully reporting fallible business
operations; provide explicit `finish`, `flush`, or `close` behavior where the result matters.

