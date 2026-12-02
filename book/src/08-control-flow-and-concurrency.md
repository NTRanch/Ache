# 8. Control flow and concurrency


Prefer early returns and shallow branches. Loops need a finite input bound, an explicit
iteration budget, or a service lifecycle with bounded batches and cancellation. Use an
explicit stack with a depth cap instead of recursion in production paths under this policy.

A service loop may be intentionally long-lived. Each turn must still bound work and yield
control. Record when new work is rejected, delayed, or dropped. Never disguise dropped work
as successful completion.

Use bounded queues. Define behavior for a full queue: reject, block until a deadline, or
replace obsolete work. A queue of pointers can still retain an unbounded payload unless
admission counts the referenced bytes.

For locks, document the protected invariant and any lock ordering. Minimize critical
sections. Do not hold a blocking mutex across an `.await`. Choose poisoning recovery only
when the protected state can be revalidated; do not blindly call `into_inner()` everywhere.

Async cancellation is runtime- and operation-specific. Dropping a future does not guarantee
that already-started external work has stopped. Own task handles, drain or abort according
to a documented policy, and observe completion. Spawned blocking work and child processes
need their own termination design.

Use a generation token for work whose result can become stale. Capture the input identity,
version, and options when starting. Before publishing, check the token and the current
object's validity. Cancellation saves resources; a freshness check protects correctness.

Retries require a retryable error class, bounded attempts, a total deadline, and an
idempotency argument. Retries after a possibly successful write can duplicate effects.

