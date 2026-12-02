# 9. Unsafe code and foreign interfaces


Default to safe Rust. For a crate that requires no unsafe code, a crate-level policy is:

```rust
#![forbid(unsafe_code)]
```

A crate that genuinely needs unsafe code cannot use that prohibition for the same code.
Instead, isolate the boundary and require review. On edition 2024 the
`unsafe_op_in_unsafe_fn` lint already warns by default — explicit unsafe
blocks inside an `unsafe fn` are the edition's baseline, not an opt-in
extra — and this guide denies it: `#![deny(unsafe_op_in_unsafe_fn)]`
keeps unsafe operations visibly scoped.

Every unsafe operation needs a local safety explanation covering applicable obligations:
valid allocation, provenance, alignment, initialized elements, bounds, aliasing, lifetime,
thread access, and the corresponding foreign API contract. "The caller knows" is insufficient
unless that obligation is part of an explicit public safety contract.

An unsafe block does not permit undefined behavior. The reference defines the obligations;
review assumptions whenever representation or ownership changes. See
[behavior considered undefined](https://doc.rust-lang.org/reference/behavior-considered-undefined.html).

For FFI, define ABI, representation, encoding, nullability, length units, ownership transfer,
and the allocator responsible for release. Keep callbacks alive for exactly the promised
period. Do not allow unwinding across a boundary that does not support it. Translate errors
at the boundary using the agreed foreign representation.

Avoid exposing safe wrappers that accept pointers or lengths without proving the invariants
required by their internal unsafe code. Add adversarial tests to the wrapper, not only happy
path tests to the foreign routine.

Use Miri where supported to exercise unsafe assumptions. It detects problems on executed
paths; it is not a proof of soundness and does not model every foreign interaction.
See [Miri's supported checks and limitations](https://github.com/rust-lang/miri).

