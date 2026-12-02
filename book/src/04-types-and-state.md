# 4. Types and state


Represent distinct concepts with distinct types when confusing them could violate a
contract: byte offsets versus element counts, authenticated identity versus user-supplied
identity, validated configuration versus raw configuration.

Use enums for mutually exclusive states. Avoid combinations such as `started`, `finished`,
`failed`, and `cancelled` booleans that can contradict one another. Exhaustive matching makes
new states visible to existing code.

Keep fields private when their relationship is an invariant. Expose constructors that
validate and methods that preserve that relationship. Deserialization is another constructor;
it must not bypass validation by populating supposedly validated fields directly.

Prefer `Option<T>` for legitimate absence and `Result<T, E>` for failure. Avoid magic values
such as `-1`, empty paths, or an all-zero identifier unless the protocol explicitly assigns
that meaning. Do not convert failure into an empty collection and report success.

A state transition follows **validate → prepare → commit → observe**. Validate before mutation;
prepare fallible resources before publishing new state. If rollback is impossible, document
partial progress and return enough information for the caller to recover safely.

```mermaid
stateDiagram-v2
    [*] --> Validating
    Validating --> Rejected: invalid input
    Validating --> Preparing: contract satisfied
    Preparing --> Rejected: preparation failed
    Preparing --> Committed: publish once
    Rejected --> [*]
    Committed --> [*]
```

Text equivalent: rejected validation or preparation leaves the published state unchanged;
only successful preparation reaches the commit point.

## Struct layout discipline

For any struct that lives in a large collection (ECS components, board/state
structs, training/eval loop records), pin its size with a `size_of` assertion
in tests so silent growth from a new field fails the gate instead of the
memory budget.

Order fields largest-alignment first when laying out such structs by hand;
padding is a cost you choose, not one you discover. The worked example behind
this rule shrank a struct from 32 to 16 bytes by field ordering alone.

Wherever `#[repr(C)]` appears, field order is ABI: order manually, never rely
on the compiler, and assert the total size.

This is a targeted habit, not a blanket rule: one-off structs and
clarity-critical layouts are exempt; note the exemption rather than contorting
the type.
