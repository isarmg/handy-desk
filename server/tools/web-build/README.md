# Server Web asset receipts

This Handy Desk Server tool builds the React frontend with the locked npm dependencies and runs the native Server build. It verifies the embedded bytes against the final Vite distribution and emits the binary-bound receipt used by the installer.

```sh
cargo +1.100.0 run --locked --manifest-path tools/web-build/Cargo.toml -- server --product-root . --mode development
```

Use `--web-only` to build the browser assets or `--rust-only` to embed an existing distribution. The `verify` command checks a saved receipt against the executable and distribution without running the executable. The build uses `web-build.json` and accepts `HANDY_DESK_SERVER_WEB_DIST` or `--dist` to select a distribution directory.
