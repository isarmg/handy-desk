#!/usr/bin/env python3
"""Verify and optionally prune the offline registry for the native Cargo workspaces."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[2]
REGISTRY = ROOT / "vendor/cargo-registry"
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"


def index_file(name):
    name = name.lower()
    if len(name) < 3:
        parent = str(len(name))
    elif len(name) == 3:
        parent = f"3/{name[0]}"
    else:
        parent = f"{name[:2]}/{name[2:4]}"
    return REGISTRY / "index" / parent / name


def locked_packages():
    locks = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard",
         "--", "*Cargo.lock", ":(exclude)server/**"], cwd=ROOT
    ).decode().split("\0")
    packages = {}
    for lock in sorted(set(filter(None, locks))):
        for package in tomllib.loads((ROOT / lock).read_text("utf-8"))["package"]:
            source = package.get("source")
            if source is None:
                continue
            if source != CRATES_IO:
                raise ValueError(f"{lock}: unexpected external source {source}")
            key = package["name"], package["version"]
            checksum = package["checksum"]
            if packages.setdefault(key, checksum) != checksum:
                raise ValueError(f"{lock}: inconsistent checksum for {key}")
    if not packages:
        raise ValueError("no native Cargo registry packages found in the lockfiles")
    return packages


def check(prune):
    packages = locked_packages()
    archives = set()
    for (name, version), checksum in sorted(packages.items()):
        archive = REGISTRY / f"{name}-{version}.crate"
        archives.add(archive)
        with archive.open("rb") as data:
            actual = hashlib.file_digest(data, "sha256").hexdigest()
        if actual != checksum:
            raise ValueError(f"{archive.name}: archive checksum differs")

    verified = set()
    index_updates = {}
    for index in sorted(path for path in (REGISTRY / "index").rglob("*") if path.is_file()):
        lines = index.read_text("utf-8").splitlines()
        retained = []
        for line in lines:
            record = json.loads(line)
            name, version = record["name"], record["vers"]
            key = (name, version)
            if key not in packages:
                continue
            if index != index_file(name) or record["cksum"] != packages[key] or key in verified:
                raise ValueError(f"{name} {version}: invalid or duplicate local index entry")
            verified.add(key)
            retained.append(line)
        if retained != lines:
            index_updates[index] = retained
    if missing := packages.keys() - verified:
        raise ValueError(f"package versions missing from the local index: {sorted(missing)}")

    stale_archives = set(REGISTRY.glob("*.crate")) - archives
    if stale_archives or index_updates:
        if not prune:
            raise ValueError("unreferenced native Cargo packages found. Run this script with --prune")
        for archive in sorted(stale_archives):
            archive.unlink()
        for index, lines in index_updates.items():
            if lines:
                index.write_text("\n".join(lines) + "\n", encoding="utf-8")
            else:
                index.unlink()
        print(f"Pruned {len(stale_archives)} unused Cargo archives and updated {len(index_updates)} index files.")
    print(f"Verified {len(packages)} Cargo archives and their local index entries.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prune", action="store_true", help="remove versions absent from every native lockfile")
    check(parser.parse_args().prune)
