#!/usr/bin/env python3
"""Export locked upstream Cargo dependencies for the supported build targets."""

import argparse
from collections import defaultdict
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tempfile
import tomllib


ROOT = Path(__file__).resolve().parents[1]
LINUX = "x86_64-unknown-linux-gnu"
WINDOWS = "x86_64-pc-windows-msvc"
MAC = "aarch64-apple-darwin"
ANDROID = "aarch64-linux-android"
DESKTOP = (LINUX, WINDOWS, MAC)
NATIVE = (*DESKTOP, ANDROID, "aarch64-apple-ios", "aarch64-apple-ios-sim")
KVM = (LINUX, "aarch64-unknown-linux-gnu", "armv7-unknown-linux-gnueabihf", WINDOWS)
WASM = "wasm32-unknown-unknown"
WORKSPACES = {
    "native": {
        "Cargo.toml": NATIVE,
        "vendor/gpui/Cargo.toml": NATIVE,
        "one-kvm/Cargo.toml": KVM,
        "one-kvm/crates/management/Cargo.toml": KVM,
        "one-kvm/tools/web-build/Cargo.toml": (LINUX, WINDOWS),
        "one-kvm/web/xcss-web/Cargo.toml": (LINUX, WASM),
        "drivers/virtual-display/Cargo.toml": (LINUX, WINDOWS),
        "experiments/gpui-android-smoke/Cargo.toml": (ANDROID,),
        "experiments/slint-validation/Cargo.toml": DESKTOP,
        "experiments/windows-texture-bridge/Cargo.toml": (WINDOWS, "x86_64-pc-windows-gnu"),
    },
    "server": {
        "server/Cargo.toml": (LINUX,),
        "server/tools/installer/Cargo.toml": DESKTOP,
        "server/tools/web-build/Cargo.toml": (LINUX,),
    },
}
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
ATTRIBUTION = re.compile(r"^(licen[cs]es?|notices?|copyright|copying|unlicense|authors)([._-]|$)", re.I)
CATALOG_FILES = {".cargo-checksum.json", ".cargo_vcs_info.json", "Cargo.toml", "Cargo.toml.orig"}
# Older manifests can rely on implicitly discovered targets and build scripts.
IMPLICIT_TARGETS = {"src/lib.rs", "src/main.rs", "build.rs"}


def cargo(*arguments, capture=False):
    return subprocess.run(
        ["cargo", *map(str, arguments)], cwd=ROOT, check=True,
        stdout=subprocess.PIPE if capture else subprocess.DEVNULL,
    ).stdout


def reachable(workspaces, config):
    graph = defaultdict(set)
    for manifest, targets in workspaces.items():
        for target in targets:
            metadata = json.loads(cargo(
                "--config", config, "metadata", "--manifest-path", manifest,
                "--locked", "--offline", "--all-features", "--format-version", "1",
                "--filter-platform", target, capture=True,
            ))
            ids = {node["id"] for node in metadata["resolve"]["nodes"]}
            for package in metadata["packages"]:
                if package["source"] == REGISTRY and package["id"] in ids:
                    graph[package["name"], package["version"]].add(target)
    return graph


def trim_package(directory, manifest):
    package = manifest["package"]
    retained = CATALOG_FILES | IMPLICIT_TARGETS
    retained.update(Path(package[key]).as_posix() for key in ("build", "license-file") if isinstance(package.get(key), str))
    targets = [manifest.get("lib", {})]
    for kind in ("bin", "example", "test", "bench"):
        targets.extend(manifest.get(kind, ()))
    retained.update(Path(target["path"]).as_posix() for target in targets if "path" in target)
    for path in sorted(directory.rglob("*"), reverse=True):
        relative = path.relative_to(directory)
        if path.is_dir():
            if not any(path.iterdir()):
                path.rmdir()
        elif relative.as_posix() not in retained and not any(ATTRIBUTION.match(part) for part in relative.parts):
            path.unlink()

    checksum = directory / ".cargo-checksum.json"
    data = json.loads(checksum.read_text(encoding="utf-8"))
    data["files"] = {name: value for name, value in data["files"].items() if (directory / name).is_file()}
    checksum.write_text(json.dumps(data, separators=(",", ":")) + "\n", encoding="utf-8")


def inventory(vendor, graph):
    catalog = []
    for directory in sorted(vendor.iterdir()):
        manifest = tomllib.loads((directory / "Cargo.toml").read_text(encoding="utf-8"))
        package = manifest["package"]
        targets = sorted(graph.get((package["name"], package["version"]), ()))
        if not targets:
            trim_package(directory, manifest)
        data = json.loads((directory / ".cargo-checksum.json").read_text(encoding="utf-8"))
        catalog.append({
            "name": package["name"], "version": package["version"], "sha256": data["package"],
            "license": package.get("license") or package.get("license-file"), "targets": targets,
        })
    return catalog


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def locked_inventory(workspaces):
    lockfiles = {}
    packages = set()
    for manifest in workspaces:
        path = Path(manifest).with_name("Cargo.lock")
        data = (ROOT / path).read_bytes()
        lockfiles[path.as_posix()] = hashlib.sha256(data).hexdigest()
        for package in tomllib.loads(data.decode())["package"]:
            if package.get("source") == REGISTRY:
                packages.add((package["name"], package["version"], package["checksum"]))
    return lockfiles, packages


def export(scope, output):
    workspaces = WORKSPACES[scope]
    main, *others = workspaces
    extra = [argument for path in others for argument in ("--sync", path)]
    source = []
    if scope == "native":
        source = ["--config", ROOT / ".cargo/native-offline.toml", "--offline", "--respect-source-config"]
    lockfiles, packages = locked_inventory(workspaces)
    with tempfile.TemporaryDirectory(prefix=".vendor-build-", dir=output.parent) as temporary:
        bundle = Path(temporary) / "bundle"
        config = bundle / ".cargo/vendor.toml"
        config.parent.mkdir(parents=True)
        vendor = bundle / "vendor"
        cargo("vendor", "--quiet", "--locked", "--versioned-dirs", "--manifest-path", main, *extra, *source, vendor)
        config.write_text(
            '[source.crates-io]\nreplace-with = "trimmed-upstream"\n\n'
            '[source.trimmed-upstream]\ndirectory = "vendor"\n', encoding="utf-8",
        )
        graph = reachable(workspaces, config)
        catalog = inventory(vendor, graph)
        exported = {(item["name"], item["version"], item["sha256"]) for item in catalog}
        if exported != packages:
            raise ValueError("the exported package checksums differ from Cargo.lock")
        if reachable(workspaces, config) != graph:
            raise ValueError("the supported build graph changed after pruning")
        if any(digest(ROOT / path) != checksum for path, checksum in lockfiles.items()):
            raise ValueError("a Cargo lockfile changed while exporting dependencies")
        (bundle / "VENDOR.json").write_text(json.dumps({
            "lockfiles": lockfiles, "workspaces": workspaces, "packages": catalog,
        }, indent=2) + "\n", encoding="utf-8")
        with (bundle / "VENDOR.sha256").open("w", encoding="utf-8") as audit:
            files = [path for path in vendor.rglob("*") if path.is_file()]
            for path in sorted([*files, config, bundle / "VENDOR.json"]):
                audit.write(f"{digest(path)}  {path.relative_to(bundle).as_posix()}\n")
        bundle.rename(output)
    trimmed = sum(not item["targets"] for item in catalog)
    print(f"Exported {len(catalog)} locked packages for {scope}. Pruned {trimmed} packages outside the supported target graphs.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scope", choices=WORKSPACES)
    parser.add_argument("output", type=Path, help="destination directory to create")
    args = parser.parse_args()
    output = args.output.resolve()
    if output.exists():
        parser.error(f"destination already exists: {output}")
    output.parent.mkdir(parents=True, exist_ok=True)
    try:
        export(args.scope, output)
    except subprocess.CalledProcessError as error:
        parser.exit(error.returncode)
