# 7. Ownership and memory


Borrow for inspection; take ownership when retaining or transferring a resource is part of
the contract. Prefer `&str`, `&[T]`, and narrow domain references over a larger container when
only a view is needed. Choose lifetimes that describe real ownership, not merely satisfy the
compiler through leaked memory or unnecessary reference counting.

Treat `.clone()` as an explicit cost and semantic decision. Cloning an `Arc` is different
from cloning a large buffer. Document expensive copies and include their peak memory in the
budget. Shared ownership does not replace a shutdown protocol.

A `Vec` capacity is reserved storage, not a maximum length. Reject excessive growth before
pushing or extending. Use `try_reserve` where allocation failure should become a recoverable
error, but keep an independent logical cap. Reservation can exceed the requested amount.
See the [Vec API](https://doc.rust-lang.org/std/vec/struct.Vec.html).

Fixed arrays can simplify bounded storage, but large arrays may exhaust a thread stack or
produce expensive moves. Review the size and allocation location. Do not turn a small fixed
buffer example into a megabyte-scale stack object without measurement.

Use RAII for ordinary resources. Name the owner of cleanup explicitly when work escapes a
scope through a task, callback, reference-counted object, or subprocess. Do not depend on
process exit to close long-lived resources during normal operation.

Leaked memory stays leaked. Never reclaim or deallocate memory produced by
`Box::leak` — or by another standard-library `leak` function — by converting
it back for dropping (a round-trip "unleak"). The Rust 1.99 documentation
update for `Box::leak` recommends against that pattern because of its
interactions with current and future compiler optimizations and with the
upcoming custom-allocator stabilization. Where later reclamation is part of
the contract, use `Box::into_raw` or `Box::into_non_null` from the start;
their contracts are the ones that permit taking ownership back. Any wrapper
that leaks needs a test that pins this distinction. See the
[Rust 1.99.0 announcement](https://blog.rust-lang.org/2026/10/01/Rust-1.99.0/).

Keep allocation outside tight loops when practical. Reuse buffers with explicit reset
semantics. Clearing a buffer does not promise secure erasure of its previous contents; secret
handling requires a separately reviewed memory and lifetime policy.

