# 6. Bounds and arithmetic


Name resource limits with units. Choose values from the actual workload and operational
budget; the reference module's limits are examples, not universal defaults.

| Resource | Required contract |
| --- | --- |
| Input | Maximum bytes, records, nesting depth, and decoded expansion |
| Work | Maximum iterations, retries, and fan-out per request |
| Memory | Live objects, aggregate bytes, and temporary duplication |
| Output | Captured bytes and diagnostic count, including truncation behavior |
| Time | Deadline and the behavior when cancellation is not immediate |
| Concurrency | Queue capacity, active workers, and admission policy |

Use fixed-width integers for wire and disk formats. Use `usize` for native indexing after
checked conversion. Avoid unchecked `as` casts for externally supplied sizes. Use `TryFrom`
when conversion can fail, and propagate the failure.

Use checked arithmetic for sizes, offsets, deadlines, and allocation products. Validate an
index range without first computing a possibly overflowing end:

```rust
// Standalone helper; returning None means an invalid or unrepresentable range.
fn checked_end(offset: usize, count: usize, length: usize) -> Option<usize> {
    let remaining = length.checked_sub(offset)?;
    if count > remaining {
        return None;
    }
    offset.checked_add(count)
}
```

Saturating arithmetic is appropriate only when saturation is the specified result. Wrapping
arithmetic belongs in algorithms and protocols that explicitly require modular arithmetic.
Do not turn overflow into a smaller accepted allocation.

For floating-point input, decide whether infinities, NaNs, signed zero, denormals, and loss of
precision are allowed. Test those decisions. A tolerance must have units and a reason; a
large arbitrary epsilon can hide an algorithmic error.

Bound aggregate memory, not only individual objects. For workers that each retain one input
and one output, a planning upper bound is:

$$
M_{total} \le M_{shared} + W(M_{input,max} + M_{output,max} + M_{scratch,max}).
$$

This is a budget model, not an allocator measurement. Include queue storage, allocator
rounding, thread stacks, duplicated buffers, and subprocesses in the deployed budget.

