# 12. Tests and review gates


Test contracts, not the incidental line-by-line implementation. Include zero, one, exact
limit, limit plus one, invalid conversion, overflow, cancellation, stale completion, and
failure before the commit point. Assert that rejected mutations leave state unchanged.

Use property tests for invariants across many inputs and fuzz parsers/unsafe wrappers when
the input space warrants it. Keep generated work bounded and record reproducing seeds.
Separate hermetic unit tests from tests requiring network, credentials, hardware, or services.

Typical gates for a reviewed Cargo workspace:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo test --workspace --release --locked
```

These commands exercise the default feature selection. Test the supported feature matrix
explicitly; `--all-features` is appropriate only when those features are compatible. Audit
what builds and tests execute before running them in an untrusted checkout. Clippy's command
behavior is documented in the [Cargo manual](https://doc.rust-lang.org/cargo/commands/cargo-clippy.html).

If the pinned nightly provides Miri and the test scope supports it, add `cargo miri test` as
a separate gate. Do not install a different moving nightly silently just to make that gate
available. Missing support is a recorded limitation.

A passing formatter is not a passing compiler. A passing compiler is not a runtime test.
A passing unit suite does not establish whole-program security or portability. Report each
kind of evidence accurately.

