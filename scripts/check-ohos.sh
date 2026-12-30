#!/usr/bin/env bash
# Run the same cross-target checks locally and on GitHub Actions.
set -euo pipefail
cd "$(dirname "$0")/.."
native="${OHOS_NDK_HOME:?Set OHOS_NDK_HOME to the SDK openharmony directory}/native"
bin="$native/llvm/bin"
target=aarch64-unknown-linux-ohos
export CC_aarch64_unknown_linux_ohos="$bin/$target-clang"
export CXX_aarch64_unknown_linux_ohos="$bin/$target-clang++"
export AR_aarch64_unknown_linux_ohos="$bin/llvm-ar"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_OHOS_LINKER="$CC_aarch64_unknown_linux_ohos"
export LIBCLANG_PATH="$native/llvm/lib"
export BINDGEN_EXTRA_CLANG_ARGS_aarch64_unknown_linux_ohos="--target=aarch64-linux-ohos --sysroot=\"$native/sysroot\" -D__MUSL__"

check() {
  echo "Checking ${*:-default}"
  cargo clippy --locked --lib --target "$target" "$@" -- -D warnings
}
check --no-default-features
for features in js backend dev backend,api-23 backend,speech backend,location,camera,photos,push,share dev,api-26; do
  check --features "$features"
done
check --all-features
