# Local Cargo registry

Native workspaces resolve upstream crates by default. Their lockfiles retain
the crates.io package identities and SHA-256 checksums. This registry mirrors
the original archives and index records for offline builds. From the repository
root, select the mirror explicitly. One-KVM selects it automatically when Cargo
runs inside `one-kvm/`.

```sh
cargo --config .cargo/native-offline.toml build --locked --offline
```

After changing a dependency, update the affected lockfiles, add any newly
locked archives and index records, and run
`python3 .github/scripts/check-local-rust-dependencies.py --prune`. The script
verifies upstream checksums and removes versions absent from every native
lockfile. The full lock graphs preserve Windows, Linux, macOS, Android and
iOS dependencies. The server and its installer have their own lockfiles.

The mirror follows zxs-s's lockfile-driven pruning at archive granularity.
Keeping upstream archives intact preserves their license files and source
checksums. Platform adaptations that still carry local behavior live under
`vendor/platform`, `vendor/gpui` or the relevant feature directory.
[zxs-s pruning reference](https://github.com/isarmg/zxs-s/blob/ace36e3e720092792f6a24c1b7e0179459dc4b5d/tools/vendor_prune.py)

## Target-pruned source bundles

Run these commands from the repository root with Python 3.11+ and the project's
Rust toolchain. The native export uses the checked-in archive mirror. The server
export fetches pinned crates.io packages as needed.

```sh
python3 tools/vendor-dependencies.py native target/vendor-native
python3 tools/vendor-dependencies.py server target/vendor-server
cargo --config target/vendor-native/.cargo/vendor.toml build --locked --offline --manifest-path apps/desktop/Cargo.toml
cargo --config target/vendor-server/.cargo/vendor.toml build --locked --offline --manifest-path server/Cargo.toml
```

The script resolves every supported target with all workspace features enabled.
It retains complete build inputs for reachable packages. Other locked packages
retain Cargo resolution files and upstream attribution. Each bundle contains a
`VENDOR.json` inventory with package checksums, licenses, target reachability and
lockfile hashes, plus a `VENDOR.sha256` file for validating the exported files.
