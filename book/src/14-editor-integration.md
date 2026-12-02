# 14. Editor integration

Keep this guide with the project's own documentation. Markdown is reference
material; the editor does not load it as code. Your Rust language
configuration, LSP definitions, lint runner, and formatter remain their own
modules.

Use the project's selected toolchain consistently for rust-analyzer, Cargo
checks, formatting, and debugging. Compare the editor's environment with the
terminal before changing diagnostics to conceal a mismatch. Keep one owner
for format-on-save and avoid duplicate check runners.

Make project execution deliberate: workspace trust gates builds, tests,
procedural macros, external tools, and debugging. Read-only browsing and
editing should remain possible before trust. Expensive checks should be
cancellable and must not block editor callbacks.

When a Rust helper feeds editor diagnostics, use a versioned output schema
and bounded records. Specify byte versus character positions and zero- versus
one-based indexing. Carry buffer identity and input version through the
request, and reject stale results before publishing them. These are
integration contracts, not guarantees supplied by Rust's types.
