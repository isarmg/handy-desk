#!/usr/bin/env bash
set -euo pipefail
[[ $# == 3 ]] || { echo 'Usage: packaging/gpui-linux/package.sh VERSION EXECUTABLE OUTPUT_DIR' >&2; exit 2; }
version=$1
executable=$2
output=$3
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-beta\.[0-9]+)?$ ]] || { echo 'Expected version major.minor.patch or major.minor.patch-beta.revision' >&2; exit 2; }
if [[ $version != *-beta.* && ${XSCC_PACKAGE_MODE:-managed} != managed ]]; then
  echo 'Expected version major.minor.patch-beta.revision for test-only packages' >&2; exit 2
fi
[[ -f $executable && -x $executable ]] || { echo 'Executable is missing or not executable' >&2; exit 1; }
file "$executable" | grep -Eq 'ELF 64-bit LSB.*x86-64' || { echo 'Expected a Linux x86_64 ELF executable' >&2; exit 1; }
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
mkdir -p -- "$output"
output=$(cd -- "$output" && pwd)
name="xscc-desktop-$version-linux-x86_64"
archive="$name.tar.gz"
[[ ! -e $output/$archive && ! -e $output/$archive.sha256 ]] || { echo 'Refusing to overwrite an existing package' >&2; exit 1; }
staging=$(mktemp -d -- "$output/.xscc-package.XXXXXXXX")
trap 'rm -rf -- "$staging"' EXIT
mkdir -- "$staging/$name"
python3 "$root/.github/scripts/check-gpui-package-mode.py" "$executable" --output "$staging/$name/build-capabilities.json"
sunshine=${XSCC_SUNSHINE_STAGE:?Set XSCC_SUNSHINE_STAGE to the staged Sunshine engine}
[[ -x $sunshine/sunshine && -f $sunshine/assets/shaders/opengl/Scene.frag ]] || { echo 'Incomplete staged Sunshine engine' >&2; exit 1; }
file -b "$sunshine/sunshine" | grep -Eq 'ELF 64-bit LSB.*x86-64' || { echo 'Expected the x86_64 Sunshine engine' >&2; exit 1; }
cp -R -- "$sunshine" "$staging/$name/sunshine"
install -m 755 -- "$executable" "$staging/$name/xscc-desktop"
install -m 755 -- "$root/packaging/gpui-linux/launch.sh" "$staging/$name/launch.sh"
cp -- "$root/packaging/gpui-linux/README.txt" "$staging/$name/README.txt"
cp -- "$root/LICENCE" "$staging/$name/LICENCE"
cp -- "$root/packaging/gpui-windows/GPUI-LICENSE-APACHE.txt" "$staging/$name/GPUI-LICENSE-APACHE.txt"
cp -- "$root/crates/native-ui/assets/fonts/OFL.txt" "$staging/$name/MAPLE-FONT-OFL.txt"
cp -- "$root/packaging/gpui-windows/THIRD_PARTY_NOTICES.txt" "$staging/$name/THIRD_PARTY_NOTICES.txt"
tar -czf "$staging/$archive" -C "$staging" "$name"
(cd -- "$staging" && sha256sum "$archive" > "$archive.sha256")
ln -T -- "$staging/$archive.sha256" "$output/$archive.sha256"
if ! ln -T -- "$staging/$archive" "$output/$archive"; then
  rm -f -- "$output/$archive.sha256"
  exit 1
fi
echo "$output/$archive"
