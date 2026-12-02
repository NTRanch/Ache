# 10. Operating-system boundaries


## Paths and files

Treat a path as a request, not authorization. String prefix checks do not establish directory
containment. Canonicalization alone cannot eliminate races with concurrent filesystem
changes. Sensitive operations need a reviewed handle-based traversal/open policy and a
clear symlink policy.

Keep configuration, persistent state, and cache distinct. Respect configured XDG locations
and validate environment-derived paths. Use restrictive permissions when creating secrets;
changing permissions afterward leaves a possible exposure interval.

Write important updates through a temporary file in the destination filesystem, then rename
at the commit point. Atomic visibility and crash durability are different requirements:
flush/sync the file and parent directory as required by the filesystem and durability
contract. Handle failures without reporting that persistence succeeded.

Use libraries with secure temporary-file creation rather than guessing a filename and then
opening it. Bound directory traversal, archive extraction, decompression, and file reads.
Reject archive entries that escape the authorized destination.

## Processes

Pass an executable and separate argument values with `std::process::Command`. On Linux this
does not invoke a shell implicitly. Keep the executable choice, working directory, and
environment explicit; arguments can still trigger the target program's own dangerous
options. See [Command](https://doc.rust-lang.org/std/process/struct.Command.html).

A process supervisor must bound stdout and stderr while draining both, enforce a deadline,
handle cancellation, terminate according to policy, and reap the child. Do not use unbounded
`output()` capture for an untrusted tool. Killing only a parent may leave descendants alive.
Dropping `Child` does not automatically kill or wait for it; see
[Child lifecycle](https://doc.rust-lang.org/std/process/struct.Child.html).

Sandboxing is an operational layer around the process, not a replacement for these limits.
Grant only the required filesystem, environment, network, and device access. A read-only
host filesystem mount still exposes readable secrets. Test denied-access failures and keep
sandbox mode visible to the user.

## Network and credentials

Set connection, read/write, and overall operation budgets. Bound redirects and response
expansion. Use an established TLS implementation with verification enabled. Check application
authorization independently of successful transport authentication.

Never log tokens or full credential-bearing URLs. Avoid secrets in command-line arguments,
which may be observable by other local processes. Define how credentials are loaded, scoped,
rotated, and released; do not invent a home-grown cryptographic scheme.

