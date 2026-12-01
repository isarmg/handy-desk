# Server Web asset receipts

This tool builds the React frontend with the locked npm dependencies and runs the native Server build. It verifies the embedded bytes against the final Vite distribution and emits the existing binary-bound receipt used by the installer.

```sh
cargo +1.100.0 run --locked --manifest-path tools/web-build/Cargo.toml -- server --product-root . --mode development
```

Use `--web-only` to build the browser assets or `--rust-only` to embed an existing distribution. The `verify` command checks a saved receipt against the executable and distribution without running the executable. The original source attribution and license are retained in this directory.
