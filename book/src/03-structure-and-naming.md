# 3. Structure and naming


Use `snake_case` for modules, functions, fields, and locals; `UpperCamelCase` for types and
traits; `SCREAMING_SNAKE_CASE` for constants. Names carry domain meaning and units:
`output_bytes_max`, `deadline`, `retry_count`, `queue_capacity`, `elapsed_ms`.

Prefer named structs and enums to ambiguous tuples and boolean arguments. A call such as
`open_cache(path, true, false)` hides policy. Use an options type with named fields when the
choices are independently meaningful.

Keep visibility narrow: private first, then `pub(crate)`, then `pub` when a real external API
requires it. Put the public contract before private machinery. Split modules around state
ownership and domain responsibilities, not an arbitrary line count.

Use `rustfmt` as the mechanical authority. Keep comments about intent, proof, and tradeoffs;
remove comments that simply narrate syntax. Review ordinary functions over 70 physical
lines. Split at meaningful contracts, not into one-use helpers that obscure a single proof.

Use explicit imports. Avoid wildcard imports in production modules. Prefer a local type
annotation where inference hides an important width, ownership conversion, or error type.
Do not annotate every obvious local merely to make the file longer.

A small reviewed `rustfmt.toml` can establish the shared baseline:

```toml
edition = "2024"
max_width = 100
hard_tabs = false
tab_spaces = 4
```

Treat compiler and Clippy warnings as actionable. Suppress a particular lint only at the
smallest applicable scope, with a reason. Do not enable every pedantic lint indiscriminately
and then silence the resulting noise globally.

