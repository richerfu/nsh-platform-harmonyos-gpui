# nsh-platform-harmonyos-gpui

[简体中文](README.zh-CN.md) · [Development](docs/development.md) · [Embedding](docs/embedding.md)

Run [Native Shell](https://github.com/longbridge/nsh) apps on HarmonyOS and OpenHarmony
with GPUI Fast and [gpui-ohos](https://github.com/ohos-rs/gpui-ohos).
The standalone `harmonyos-gpui` target accepts TSX and Rust roots and can be
installed alongside `harmonyos`.

Select GPUI with `--target harmonyos-gpui`. Apps can use the same platform
checks as ArkUI with `platform.name === "harmonyos"` in TSX and
`platform_name() == "harmonyos"` in Rust.

| [TSX counter](examples/counter/App.tsx) | [Rust counter](examples/counter-rust/src/lib.rs) |
| --- | --- |
| ![TSX counter on the HarmonyOS 2in1 emulator](docs/screenshots/counter.jpeg) | ![Rust counter on the same emulator](docs/screenshots/counter-rust.jpeg) |

> Build the CLI from this checkout during development. Publication is blocked
> until a compatible gpui-ohos release is available on crates.io.

## Run an app

Install Rust, NSH CLI 0.11.0, DevEco Studio and its SDK. Set `OHOS_NDK_HOME`
to the SDK's `openharmony` directory containing `native/`. For a custom
DevEco installation set `DEVECO_STUDIO_HOME` to its root, the `Contents`
directory on macOS. The examples below use ARM64 and API 26.

```sh
rustup target add aarch64-unknown-linux-ohos
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --bin nsh-platform-harmonyos-gpui
export PATH="$CARGO_TARGET_DIR/debug:$PATH"
nsh run examples/counter --target harmonyos-gpui
nsh run examples/counter-rust --target harmonyos-gpui
```

Cargo and ohpm fetch dependencies on the first build. Reuse the same
absolute `CARGO_TARGET_DIR` across apps. If you move the checkout, point
`NSH_HARMONYOS_GPUI_SOURCE` at its new location.

## Development and device tests

```sh
nsh dev examples/counter --target harmonyos-gpui --port 8817
```

The CLI connects the device to the local NSH server with `hdc rport`.
Save a TSX change and select **Update ready · Reload**. Use
`nsh test examples/counter/App.test.tsx --attach=8817` from another terminal
to exercise that window. Ctrl+C stops the server and removes the mapping.
Rebuild a Rust root with `nsh run`.

To install a test host and open a fresh GPUI session per `open()`, run

```sh
nsh test examples/counter --target harmonyos-gpui
nsh test examples/testing --target harmonyos-gpui --junit target/device.xml
```

Select a device with `--device` and inspect steps with `--trace`.
Repeat `--filter` to match any of several name fragments. Use `--retry N`
for up to N additional attempts per failed test and `--bail [N]` to stop
after N failures across files (one by default). For example, run

```sh
nsh test examples/testing --target harmonyos-gpui --filter polygon --filter ArkWeb --retry 1 --bail 2
```

Failure screenshots go under the app's
`.nsh/harmonyos-gpui/test/artifacts/`. Run `nsh test examples/counter`
for headless tests.

## Native services

GPUI handles layout, painting, input and windows. The [ArkTS host](template/entry/src/main/ets/pages/NativeHost.ets)
and [Rust bridge](src/bridge.rs) attach native controls to the owning
Ability window. The generated entry module includes its ArkTS services and
N-API declarations.

| Example | Behavior |
| --- | --- |
| [WebView](examples/testing/WebEvaluate.tsx) | ArkWeb scripts, promises, messages and navigation policy. Declare `camera` or `microphone` in `capabilities.webview.media` for web capture. |
| [Video](examples/testing/Video.tsx) | Load local assets, play, seek and observe progress and completion. |
| [Child windows](examples/testing/Window.test.tsx) | Open and close a child window on desktop devices and capture its PNG through the test agent. |
| [Speech](examples/speech/nsh.json) | Enable the `speech` feature of `nsh-extra` and declare `capabilities.speech`. The CLI uses resolved Cargo features to include the provider and microphone permission. |

Run `nsh run examples/speech --target harmonyos-gpui` on a device with HMS
speech recognition. Select **Start / stop dictation** to request access on
the first call to `Speech.start()`. See the [permission dialog](docs/screenshots/speech-permission.jpeg).

Network requests follow system proxy settings. HarmonyOS also uses native
providers for sharing, tray items and trash. OpenHarmony generation
excludes HMS imports and selects fallback providers.

## Package and sign

```sh
nsh package examples/counter --target harmonyos-gpui --debug
nsh package examples/counter-rust --target harmonyos-gpui --debug
```

- `package` defaults to release. `run`, `dev` and `test` default to debug.
  Override the mode with `--debug` or `--release`.
- Find the DevEco project in `.nsh/out/harmonyos-gpui/` under the app.
  Device commands share `.nsh/harmonyos-gpui/project/`. Pick an empty or
  previously generated directory with `--out`.
- `--no-hap` stops after generating the project and native library.
  With DevEco tools installed, HAPs go to `entry/build/default/outputs/default/`.
- For a physical device, open the project in DevEco Studio and configure
  **Signing Configs** for the bundle ID. Regeneration preserves the signing
  configuration. Keep credentials and build output out of Git.
- Choose `--api 20`, `23` or `26` and `--arch arm64`, `armv7a` or `x86_64`.
  Install the matching Rust target. `--native-vsync` enables NativeVSync.
- `--runtime-os openharmony` generates an OpenHarmony project. When the SDK
  supplies debug keys, the CLI can sign an otherwise unsigned OpenHarmony
  HAP. Use `-v` for build logs.

## Following NSH

This crate targets NSH 0.11.0 and pins gpui-ohos to `e175e52d` for GPUI Fast
0.1.23. The renderer follows `nsh-platform-gpui`. SDK discovery, packaging,
services and device tests follow [nsh-platform-harmonyos](https://github.com/huacnlee/nsh-platform-harmonyos).
Neither upstream checkout is required. See [NOTICE](NOTICE) and
[architecture](docs/architecture.md).

## Verification

The [device suite](examples/testing) covers the platform name, polygon hit
testing, scoped text queries, the layout tree, native video, ArkWeb and
child-window screenshots on an API 26 ARM64 2in1 emulator. Debug HAPs
built for both counters and speech. The speech check stopped at the
microphone permission dialog.
Recording and recognition, OpenHarmony devices, other architectures,
production signing, release HAPs and HMS sharing, tray and trash still need
device verification. Clipboard reads can produce `READ_PASTEBOARD` warnings
on an emulator without permission.

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) for the host and device checks.
After changing the bridge, run `cargo run --locked -- typedefs` and commit
the generated declarations.

## License

[Apache License 2.0](LICENSE) · Copyright 2026 richerfu
