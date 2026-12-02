# 11. Performance and reproducibility


Establish correct behavior before tuning. Measure representative distributions, including
large valid inputs and rejected inputs. Report latency percentiles, throughput, allocations,
and peak memory when they matter. Record compiler, target CPU, flags, dataset, and warmup.

Optimize the dominant cost. Prefer fewer allocations, better locality, and less duplicated
work before unsafe tricks. Do not assume a manual loop outperforms an iterator, or a generic
implementation always beats dynamic dispatch; inspect and measure the actual workload.

Bound specialization and code size. Many generic instantiations can increase compile time,
binary size, and instruction-cache pressure. Public abstraction boundaries should pay for
the complexity they impose on downstream users.

Determinism is a contract where it matters: stable diagnostics, sorted serialized keys,
repeatable tests, and explicit seeds. Do not depend on hash-map iteration order. Parallel
floating-point reductions may change rounding; document the permitted numerical variation.

Avoid universal `target-cpu=native` in distributed binaries. It ties generated instructions
to the build host. Choose an explicit deployment baseline or reviewed runtime dispatch and
test on the least capable supported machine.

