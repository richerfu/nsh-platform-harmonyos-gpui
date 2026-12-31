#!/usr/bin/env bash
# Verify the loadable libraries and launch resources without signing a HAP.
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
export NSH_HARMONYOS_GPUI_SOURCE="$PWD"
cargo build --locked --bin nsh-platform-harmonyos-gpui
export PATH="$CARGO_TARGET_DIR/debug:$PATH"
sample=$(mktemp -d)
trap 'rm -rf "$sample"' EXIT
for app in counter counter-rust; do
  mkdir "$sample/$app"
  tar -C "examples/$app" --exclude=.nsh --exclude=target -cf - . | tar -C "$sample/$app" -xf -
  nsh package "$sample/$app" --target harmonyos-gpui --api 26 --arch arm64 --no-hap --debug
  runner="$sample/$app/.nsh/harmonyos-gpui/runner"
  entry="$sample/$app/.nsh/out/harmonyos-gpui/entry"
  raw="$entry/src/main/resources/rawfile"
  test -s "$entry/libs/arm64-v8a/libnsh_platform_harmonyos_gpui.so"
  test -s "$entry/src/main/ets/pages/NativeHost.ets"
  ability="$entry/src/main/ets/entryability/EntryAbility.ets"
  grep -Fq '"@ohos-rs/ability-plugin-files-hms"' "$entry/oh-package.json5"
  grep -Fq '"@ohos-rs/ability-plugin-statusbar-hms"' "$entry/oh-package.json5"
  grep -Fq 'new FilesPlugin(abilityFiles)' "$ability"
  grep -Fq 'new StatusbarPlugin(abilityStatusbar)' "$ability"
  test -s "$entry/src/main/cpp/types/libnsh_platform_harmonyos_gpui/Index.d.ts"
  test -s "$raw/nsh-launch.json"
  grep -Fq '"api-26"' "$runner/Cargo.toml"
  grep -Fq '[patch.crates-io.cap-primitives]' "$runner/Cargo.toml"
  test -f "$runner/ohos-patches/cap-primitives/src/rustix/linux/fs/mod.rs"
  grep -Fq 'function nshRunUiTask' "$entry/src/main/cpp/types/libnsh_platform_harmonyos_gpui/Index.d.ts"
  if [[ "$app" == counter-rust ]]; then
    test -s "$sample/$app/.nsh/rust-describe/rust-app/Cargo.toml"
    grep -F 'rust_app::root' "$runner/lib.rs"
    test ! -e "$raw/bundle.js"
  else
    grep -F 'backend::launch(app, None)' "$runner/lib.rs"
    test -s "$raw/app.json"
    test -s "$raw/bundle.js"
    # A cdylib can link successfully with unresolved EGL symbols but fail to load.
    "$OHOS_NDK_HOME/native/llvm/bin/llvm-readelf" -d "$entry/libs/arm64-v8a/libnsh_platform_harmonyos_gpui.so" > "$runner/needed.txt"
    grep -Fq '[libEGL.so]' "$runner/needed.txt"
  fi
done
