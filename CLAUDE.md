# Oxide

A web browser written in Rust (edition 2024, MSRV 1.91), developed and tested on Windows 11.

## Where to look

- `docs/development.md`: build, test, environment variables, crates. Start here.
- `HANDOFF.md` is very large, so read only the section you need: §4 cross-crate contracts, §6l security, §8.2 gotchas, and the §6 sections by subsystem. This holds even though `development.md` says to read it first.
- `NEXT_STEPS.md`: the plan. `release/README.md`: releases.

## Checks, as CI runs them

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
cargo bench -p oxide-bench -- --test
cargo run -p oxide-wpt -- --jobs 4        # slow; fetches the tests the first time
cargo +1.91 check --workspace --all-targets
```

- While iterating, use `cargo test -p <crate>`.
- Debug a page without a window: `cargo run -- --dump <url> --js`.
- These need the live network: `cargo test -p oxide-net -- --ignored` and `cargo run --release -p oxide-sites`.

## Never break

- Messages from renderer processes are untrusted input; the broker decides.
- Never write to stdout from code that can run in a renderer: it carries the IPC stream.
- After changes to IPC, the renderer, the broker or the sandbox, run both `oxide-core`'s tests and `crates/oxide/tests/renderer_process.rs`.
- SQLite migrations are append-only: never edit one that has shipped.
- Third-party dependencies go in the root `[workspace.dependencies]`.
- The browser's own UI uses `oxide-ui`'s `tokens.rs` and `icons.rs`: no icon files or hard-coded colours.
- Never spoof the user agent or get around bot checks.

## Gotchas

- A running `oxide.exe` locks the binary ("Access is denied"): close it, or use `--exclude oxide`. Don't point `CARGO_TARGET_DIR` at a new folder to get around it.
- Source files are CRLF after checkout: multi-line `sed` or `perl` patterns built around `\n` silently match nothing.
- Setting `RUSTFLAGS` replaces the static C runtime setting in `.cargo/config.toml` that V8 needs, and brings back the `LNK4098` linker warning.

## Git

- No Claude attribution and no `Co-Authored-By` lines.
- Branch before committing. Merge into `main` only once the owner approves.
- Never commit signing keys. Publishing a release is done by a person.
- Run `cargo clean` in worktrees and scratch folders when the work is finished.

## After a change

Update `HANDOFF.md`, `NEXT_STEPS.md`, `README.md` or `docs/` wherever they describe what changed.
