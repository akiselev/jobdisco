# Validation notes

The source archive was assembled in an environment without a Rust toolchain, so `cargo check` / `cargo test` could not be executed during packaging.

Checks that were executed during packaging:

- `Cargo.toml` parsed with Python `tomllib`.
- `assets/package.json` parsed as JSON.
- `assets/playwright_worker.mjs` passed `node --check` under Node 22.
- The SQLite migration SQL was extracted from `src/db.rs`, applied to a fresh SQLite database, and smoke-tested by inserting one tenant and one job.
- Rust source/tests passed a lexical delimiter-balance audit with strings/comments ignored.
- Git dependency revisions were checked against the requested repositories before packaging.

The first local validation step should therefore be:

```bash
cargo check --all-targets
cargo test
```

Then install the optional browser runtime and run a live smoke test:

```bash
cargo run -- browser setup
cargo run -- discover https://boards.greenhouse.io/<tenant>
cargo run -- scan due --limit 4
```
