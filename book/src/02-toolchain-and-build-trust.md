# 2. Toolchain and build trust


Pin a toolchain in the Rust project's root, not only in editor configuration.
This is a template: replace the date before using it.

```toml
# rust-toolchain.toml — TEMPLATE; choose a tested date.
[toolchain]
channel = "nightly-YYYY-MM-DD"
profile = "minimal"
components = ["rustfmt", "clippy", "rust-src", "rust-analyzer"]
```

`rust-analyzer` belongs in the template: §14 requires the project's selected
toolchain to drive the language server as well as checks, formatting, and
debugging, and rust-analyzer is distributed as a rustup component, so the pin
can supply it. A project whose editor installs and manages rust-analyzer
separately may omit the component as a recorded per-project opt-out; do not
leave which rust-analyzer runs to chance.

An environment override can change the selected toolchain. Record `rustup show active-toolchain`,
`rustc --version --verbose`, and `cargo --version` when diagnosing discrepancies between
terminal, editor, and CI. See the official
[rustup override rules](https://rust-lang.github.io/rustup/overrides.html).

Every unstable feature needs a specific benefit, an owner, a validation path, and a removal
condition. Do not copy obsolete feature gates into new code. For example, let chains are
stable in Rust 1.88 and require edition 2024; they do not need a nightly feature gate on that
baseline. See the [edition guide](https://doc.rust-lang.org/edition-guide/rust-2024/let-chains.html).

Commit application and workspace lockfiles. Keep a reviewed lockfile for reproducible
library development too, while remembering that downstream library users resolve their own
dependency graph. Review registry changes, Git revisions, features, licenses, and native
build dependencies. A lockfile pins resolution; it does not certify a dependency as safe.

Build scripts and procedural macros are executable code. Opening an unfamiliar repository
must not silently authorize its builds, macro expansion, tests, or debugger launch. Apply
the same workspace trust decision in the editor and the terminal.

On a rolling-release Linux distribution, keep project compiler versions separate from
rolling system updates. Record linker, target, libc assumptions, and relevant native
libraries. Use ordinary user privileges for builds. Review third-party package build
instructions before executing them; package availability is not a trust guarantee. Never solve a build permission problem with a privileged Cargo run.

For projects that want release overflow checks, make the policy explicit:

```toml
# Cargo.toml — merge with the existing profile; do not overwrite other settings.
[profile.release]
overflow-checks = true
```

Cargo's development and release defaults differ. This setting is defense in depth; checked
operations still express recoverable overflow at input boundaries. Choose panic behavior
separately: aborting can bypass destructors. See
[Cargo profiles](https://doc.rust-lang.org/cargo/reference/profiles.html).

