# Local validation and releases

Builds and tests run locally with the Rust version and components pinned in `rust-toolchain.toml`. Hosted CI and tag-release workflows have been removed. The canonical integration branch is `main`; the prior `master` history is retained.

Install FFmpeg/ffprobe on PATH for media integration tests. Distribution builds must use the intended LGPL FFmpeg build; inspect `ffmpeg -hide_banner -buildconf` and reject `--enable-gpl` when validating that distribution configuration.

```sh
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo clippy --locked --lib --no-default-features -- -D warnings
cargo test --locked
cargo build --release --locked
```

Run checks and smoke the release binary natively on every supported OS. For an installed target toolchain, `cargo build --release --locked --target <target>` writes the binary under `target/<target>/release/`. Package it with README, LICENSE and CHANGELOG, generate SHA-256 checksums, and review the version's changelog before any explicitly requested release upload. Pushes and tags no longer build or publish downloads.
