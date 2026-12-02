# 16. Review card and validation


Before merging:

- [ ] Inputs are validated before allocation, indexing, and mutation.
- [ ] Types distinguish domain concepts and make invalid states difficult to construct.
- [ ] Work, queues, memory, output, retries, and time have explicit budgets.
- [ ] Arithmetic and conversions preserve sizes and protocol meanings.
- [ ] Errors preserve failure; assertions enforce established invariants.
- [ ] Every resource has an owner and a cleanup/shutdown path.
- [ ] Cancellation cannot publish obsolete results or duplicate effects silently.
- [ ] Unsafe/FFI contracts are local, reviewed, and tested where possible.
- [ ] Logs and subprocess environments expose no unnecessary secrets.
- [ ] Toolchain and dependency changes receive execution-trust review.
- [ ] Boundary tests and the actual supported target/feature matrix are recorded.
- [ ] Performance claims include measurements and their environment.

**Validation record:** the complete `BoundedBytes` module was extracted from this document
and compiled with Rust 1.99.0, edition 2024, with warnings denied. Its six tests passed both
without optimization and with `-O`. The `checked_end` helper was separately exercised at
zero, exact bounds, invalid bounds, and `usize::MAX`. These checks establish only the stated
example behavior. A project's pinned nightly, Cargo workspace, Clippy, Miri, Linux runtime,
and editor integration were not executed for this documentation task.

**Maintenance:** review this guide whenever the pinned toolchain, deployment target, foreign
interfaces, trust model, or supported feature matrix changes. Keep the rule and the evidence
together. Remove obsolete workarounds when their underlying constraint disappears.
