# Daddy Style Rust

**Safety > performance > developer experience.**

Daddy Style is a discipline of strict requirements, set down in advance and
kept without exception — not because rules are satisfying in themselves, but
because they are how the work is looked after. Every requirement in this book
exists for the practitioner's benefit: follow them and the work thrives;
break them and poor outcomes follow as a mechanical consequence, the way a
missed bound becomes an overflow and an unowned resource becomes a leak.
Discipline, here, is a form of care.

This volume is the Rust book of Daddy Style: a practical coding standard for
Rust services, command-line tools, and libraries. It is an independent
interpretation of a safety-first engineering philosophy first written down
for a high-assurance database project — not an official document of that
project, or of Rust.

Correctness comes before speed. Speed comes before convenience when the
tradeoff is real. Measure the tradeoff; do not use the priority order to
justify speculative complexity.

| Policy | Baseline |
| --- | --- |
| Edition | Rust 2024 |
| Project toolchain | An exact, reviewed nightly date, pinned per project |
| Examples | Stable language features unless explicitly marked otherwise |
| Formatting | `rustfmt`, four spaces, 100-column target |
| Function size | Review ordinary functions above 70 physical lines |
| Primary platform | Linux; portability claims require target-specific checks |

## How to use this book

Read chapters 1–6 first: they are the contract everything else stands on —
what an operation must declare, how the toolchain is trusted, how types carry
state, how errors and assertions divide the work, and how every resource gets
a named bound. Chapters 7–12 are the working disciplines: ownership, control
flow, unsafe code, operating-system boundaries, performance, and the test
gates that prove the rest. Chapter 13 is a complete reference module that
demonstrates the standard end to end. Chapters 14–16 cover editor
integration, documentation, and the review card to run before merging.
Chapter 17 applies the whole book inside one real codebase — ache, the
repository this book ships with.

Use this rule for exceptions: name the rule, explain the need, bound the
resulting risk, and record a test or review condition. An exception belongs
near the affected code or in its design record. Blanket waivers are
difficult to maintain.
