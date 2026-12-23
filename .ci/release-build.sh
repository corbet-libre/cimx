#!/usr/bin/env bash
# The files of a cimx release, made by the release run (`cidr release build`; the tests ran on the commit): the drive
# (immich-mount) and the command line (cimx) as static x86_64 Linux executables (musl, linked by the toolchain's own
# rust-lld), named <binary>-v<version>-x86_64-unknown-linux-musl. The TLS library (ring) compiles a little C, for which
# the build uses the machine's C compiler. The version and the output directory come from the release run; promotion
# adds SHA256SUMS.
set -euo pipefail
: "${CIDR_RELEASE_DIR:?run by cidr release build}"
: "${CIDR_RELEASE_VERSION:?run by cidr release build}"
target=x86_64-unknown-linux-musl
root=$(git rev-parse --show-toplevel)
# The released version is the one the commit history gives (ci/version.sh). It needs the whole history: a shallow
# checkout counts from 1.0.0 and cannot tell, so no release is built there.
[ "$(git -C "$root" rev-parse --is-shallow-repository)" = false ] || {
  echo "this checkout is shallow: the version $CIDR_RELEASE_VERSION cannot be held against the history; a release needs the whole history" >&2
  exit 1
}
[ "$(sh "$root/ci/version.sh")" = "$CIDR_RELEASE_VERSION" ] || {
  echo "Cargo.toml says $CIDR_RELEASE_VERSION, the history says $(sh "$root/ci/version.sh"): stamp it (ci/version.sh --stamp) in a commit marked !no-release" >&2
  exit 1
}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git -C "$root" archive HEAD | tar -x -C "$work"
cd "$work"
export CARGO_TARGET_DIR="$work/target"

sysroot=$(rustc --print sysroot)
host=$(rustc -vV | sed -n 's/^host: //p')
cargo_home=${CARGO_HOME:-$HOME/.cargo}
# Build paths end up in panic messages and C objects: map every local prefix to a neutral one, so the binaries name no machine.
remap=(--remap-path-prefix="$work=/src" --remap-path-prefix="$sysroot=/rustc")
for src in "$cargo_home"/registry/src/*/ "$cargo_home"/git/checkouts/; do
  [ -d "$src" ] && remap+=(--remap-path-prefix="${src%/}=/cargo")
done
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$sysroot/lib/rustlib/$host/bin/rust-lld"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C linker-flavor=ld.lld -C target-feature=+crt-static -C strip=symbols ${remap[*]}"
export CC_x86_64_unknown_linux_musl="${CC_x86_64_unknown_linux_musl:-cc}"
export CFLAGS_x86_64_unknown_linux_musl="-ffile-prefix-map=$work=/src -ffile-prefix-map=${cargo_home}=/cargo"
cargo build --locked --release --target "$target" --package immich-mount --package cimx

for bin in immich-mount cimx; do
  out="$CIDR_RELEASE_DIR/$bin-v${CIDR_RELEASE_VERSION}-$target"
  install -m 0755 "$CARGO_TARGET_DIR/$target/release/$bin" "$out"
  # Each release file must be a static binary that runs anywhere, and it must answer with the released version.
  file -b "$out" | grep -q 'static' || { echo "$bin is not statically linked: $(file -b "$out")" >&2; exit 1; }
  [ "$(env -i "$out" --version)" = "$bin $CIDR_RELEASE_VERSION" ] || { echo "$bin --version does not name $CIDR_RELEASE_VERSION" >&2; exit 1; }
  if grep -a -q -E "$work|$cargo_home|$sysroot" "$out"; then echo "a build path is left in $bin" >&2; exit 1; fi
done
