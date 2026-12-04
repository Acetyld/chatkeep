# rusty-leveldb 3.0.3, with one line changed

This is the source of rusty-leveldb 3.0.3 as published on crates.io (MIT licence, see
`LICENSE`), used through `[patch.crates-io]` in chatkeep's `Cargo.toml`. One line differs:
`random_period` in `src/db_iter.rs`.

Published: `rand::random::<isize>() % (2 * READ_BYTES_PERIOD)`. Half of its values are
negative, so the loop in `record_read_sample` that adds periods until the count is positive is
a random walk without drift: usually it ends at once, sometimes it spins for minutes. Every
read of the Claude app's storage goes through it.

Here: `(rand::random::<usize>() % (2 * READ_BYTES_PERIOD as usize)) as isize`, the fix
upstream made in a later release. Every period is now positive, so the loop ends.

Nothing else differs: what is read and written stays exactly what 3.0.3 reads and writes.

`Cargo.toml` has a `[lints.rust]` table added at its end: from crates.io the compiler caps the
lints of a dependency, as a copy in this tree it does not, and a newer compiler denies one of
them by default. It allows those two lints and changes no code. `.cargo-ok` and `Cargo.lock`
of the published package are left out: Cargo uses neither for a dependency.
