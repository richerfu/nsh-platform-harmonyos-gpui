# Contributing

This is a community [Native Shell](https://github.com/longbridge/nsh) platform.
Report GPUI integration, HarmonyOS packaging and device issues here. If you
can reproduce a problem on NSH's built-in platforms, report it to
[NSH](https://github.com/longbridge/nsh/issues) and link the issue here.

Read the [architecture](docs/architecture.md) and, for host integration,
the [embedding guide](docs/embedding.md). The development guide is available
in [English](docs/development.md) and [简体中文](docs/development.zh-CN.md).

## Scope

- Implement the behavior described by NSH core and `nsh/base`. Compare with
  `nsh-platform-gpui` for rendering and `nsh-platform-harmonyos` for platform
  services. Document any remaining platform differences in the PR.
- Use public NSH extension points. Propose shared elements, props, style keys,
  JS APIs or missing hooks upstream first. Keep system-specific behavior
  behind the device boundary here.
- Preserve released application and embedding APIs. Keep Linux desktop
  dependencies out of OHOS builds. Keep HMS imports out of OpenHarmony
  projects.
- Submit one focused change per PR. Reproduce the problem, include a
  regression test when practical and keep unrelated formatting out of the
  diff. For hot paths, include before and after `nsh test --trace` measurements.

## Commits and pull requests

Work on a topic branch. Send changes to `main` through a pull request,
including CI and release changes. Write issues, commits and PRs in English.

Use `<area>: <Imperative sentence>` for commit subjects and PR titles. Pick
one lowercase area, such as `app`, `render`, `text`, `input`, `media`, `services`,
`interop`, `cli`, `template`, `examples`, `docs` or `ci`. Start the sentence with
a capital letter, omit the final period and aim for 72 characters including
the area. Avoid `fix:`, `feat:` and `chore:`. Wrap the body at 72 columns
and explain the problem, approach and cost. Leave PR numbers to GitHub
when squash merging.

```text
media: Cancel pending scripts when a web view closes
cli: Keep signing settings when regenerating a project
```

List every added, changed or removed public item under **Public API**.
Give its signature and purpose, including Rust and ArkTS APIs, CLI commands
and flags, and `nsh.json` keys. For changes to existing items, also include
**Breaking Changes** with a diff of old and new usage.

AI-assisted contributions are welcome. The author is responsible for
reviewing and testing the complete result. Use the
[PR template](.github/pull_request_template.md) to record what you verified.

## Checks

Use stable Rust with rustfmt and Clippy, NSH CLI 0.10, and an OpenHarmony
7.0 SDK (API 26). Set `OHOS_NDK_HOME` to the SDK's `openharmony`
directory containing `native/`. Run these checks from the repository root.

```sh
rustup target add aarch64-unknown-linux-ohos
cargo fmt --all -- --check
cargo test --workspace --locked --all-features
cargo clippy --workspace --locked --all-targets --all-features -- -D warnings
scripts/check-ohos.sh
cargo run --locked -- typedefs
git diff --exit-code -- template/entry/src/main/cpp/types
scripts/check-package.sh
```

The library is compiled on OHOS. The [device checks](scripts/check-ohos.sh)
cover Rust roots, JS, the full runtime, development, speech, API 26 and
all features. Commit generated type changes with their N-API changes.
The [packaging smoke test](scripts/check-package.sh) builds Rust and TSX
projects in a temporary directory. [CI](.github/workflows/ci.yml) also
packages both apps with the OpenHarmony 6.0 SDK. To reproduce that
compatibility check, point `OHOS_NDK_HOME` at the API 20 SDK and run
`scripts/check-package.sh 20`.

For platform changes use DevEco Studio or its command-line tools, including
ohpm, hvigor and hdc. Run the relevant examples on an emulator or device.
For visual changes, exercise the corresponding NSH gallery demo when
available and attach before and after screenshots or recordings.

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --bin nsh-platform-harmonyos-gpui
export PATH="$CARGO_TARGET_DIR/debug:$PATH"
nsh run examples/counter --target harmonyos-gpui
nsh test examples/testing --target harmonyos-gpui
```

## Releases

Keep the version in `Cargo.toml`, `nsh.json` and the N-API package in sync.
Run `python3 scripts/release-version.py` with Python 3.11 or newer to check
them. The [release workflow](.github/workflows/release.yml) builds six host
archives and SHA-256 checksums. Run it without a tag to test the build.
A real release requires a matching `vX.Y.Z` tag, a published gpui-ohos
dependency and the repository's `CARGO_REGISTRY_TOKEN` secret. The current
Git pin blocks publication. Never commit signing material.
