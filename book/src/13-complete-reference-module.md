# 13. Complete reference module


Save this fence as `bounded_bytes.rs`. It demonstrates private invariants, bounded copying,
recoverable rejection, and failure without mutation. It does not allocate on the heap or use
unsafe code. Large `N` still needs a stack and object-size review.

The invariant is `len <= N`; append first proves `input.len() <= N - len`. Only then is the
new end formed and the public length committed. Clearing changes logical length; it does
not erase previous bytes.

```rust
#![forbid(unsafe_code)]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapacityExceeded {
    pub remaining: usize,
    pub requested: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BoundedBytes<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> BoundedBytes<N> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub fn remaining(&self) -> usize {
        assert!(self.len <= N, "length must fit the backing array");
        N - self.len
    }

    pub fn try_extend(&mut self, input: &[u8]) -> Result<(), CapacityExceeded> {
        let remaining = self.remaining();
        if input.len() > remaining {
            return Err(CapacityExceeded {
                remaining,
                requested: input.len(),
            });
        }

        // input.len() <= N - len proves this addition and slice are valid.
        let end = self.len + input.len();
        self.bytes[self.len..end].copy_from_slice(input);
        self.len = end;
        Ok(())
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }
}

impl<const N: usize> Default for BoundedBytes<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{BoundedBytes, CapacityExceeded};

    #[test]
    fn empty_append_preserves_empty_buffer() {
        let mut buffer = BoundedBytes::<4>::new();
        assert_eq!(buffer.try_extend(b""), Ok(()));
        assert_eq!(buffer.as_slice(), b"");
        assert_eq!(buffer.remaining(), 4);
    }

    #[test]
    fn exact_capacity_is_accepted() {
        let mut buffer = BoundedBytes::<4>::new();
        assert_eq!(buffer.try_extend(b"ab"), Ok(()));
        assert_eq!(buffer.try_extend(b"cd"), Ok(()));
        assert_eq!(buffer.as_slice(), b"abcd");
        assert_eq!(buffer.remaining(), 0);
    }

    #[test]
    fn rejection_preserves_the_entire_buffer() {
        let mut buffer = BoundedBytes::<4>::new();
        buffer.try_extend(b"ab").unwrap();
        let before = BoundedBytes {
            bytes: buffer.bytes,
            len: buffer.len,
        };
        assert_eq!(
            buffer.try_extend(b"cde"),
            Err(CapacityExceeded {
                remaining: 2,
                requested: 3,
            }),
        );
        assert_eq!(buffer, before);
    }

    #[test]
    fn zero_capacity_accepts_only_empty_input() {
        let mut buffer = BoundedBytes::<0>::new();
        assert_eq!(buffer.try_extend(b""), Ok(()));
        assert_eq!(
            buffer.try_extend(b"x"),
            Err(CapacityExceeded {
                remaining: 0,
                requested: 1,
            }),
        );
        assert_eq!(buffer.as_slice(), b"");
    }

    #[test]
    fn clear_allows_reuse() {
        let mut buffer = BoundedBytes::<4>::new();
        buffer.try_extend(b"abcd").unwrap();
        buffer.clear();
        assert_eq!(buffer.as_slice(), b"");
        assert_eq!(buffer.try_extend(b"x"), Ok(()));
        assert_eq!(buffer.as_slice(), b"x");
    }

    #[test]
    fn empty_append_is_valid_when_full() {
        let mut buffer = BoundedBytes::<1>::new();
        buffer.try_extend(b"x").unwrap();
        assert_eq!(buffer.try_extend(b""), Ok(()));
        assert_eq!(buffer.as_slice(), b"x");
    }
}
```

Standalone checks, after saving the fence:

```sh
rustc --edition=2024 --deny warnings --test bounded_bytes.rs -o bounded_bytes_tests
./bounded_bytes_tests
rustc --edition=2024 --deny warnings -O --test bounded_bytes.rs -o bounded_bytes_tests_release
./bounded_bytes_tests_release
```

The error's fields are public because they are informational; callers cannot mutate the
buffer through them. A production library may add `Display` and `Error` implementations to
integrate with its error policy. No generic error framework is necessary for this example.

