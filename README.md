# nsh-platform-harmonyos-gpui

[简体中文](README.zh-CN.md)

Run [Native Shell](https://github.com/longbridge/nsh) (NSH) apps on **HarmonyOS** and **OpenHarmony**
with GPUI Fast and [gpui-ohos](https://github.com/ohos-rs/gpui-ohos).

<p>
  <img src="docs/screenshots/home.jpeg" width="19%" alt="NSH Gallery home">
  <img src="docs/screenshots/stocks.jpeg" width="19%" alt="Stocks watchlist">
  <img src="docs/screenshots/stock-detail.jpeg" width="19%" alt="One-minute candlestick chart and order book for ORBX">
  <img src="docs/screenshots/ai-chat-reply.jpeg" width="19%" alt="AI Chat explaining list virtualization with a table and code">
  <img src="docs/screenshots/photos.jpeg" width="19%" alt="Photo stream with rocket launch thumbnails">
</p>

[NSH Gallery](https://github.com/longbridge/nsh/tree/v0.11.0/examples/gallery) running on a Huawei Mate 60 Pro with HarmonyOS 7.0 (API 26) and GPUI.

> **Community platform.** This repository uses NSH's public platform extension points and is maintained independently.
> Please open issues and pull requests here. For native ArkUI views, see
> [nsh-platform-harmonyos](https://github.com/huacnlee/nsh-platform-harmonyos).

## Usage

Select `--target harmonyos-gpui` to use GPUI. It can coexist with the ArkUI target `harmonyos`.
Both report `platform.name === "harmonyos"` in TSX and `platform_name() == "harmonyos"` in Rust.
For platform-specific props and `platform.select`, `platform.os` is `"android"` on phones and tablets
and `"linux"` on 2in1 devices and PCs.

Use [NSH CLI](https://nsh.dev/docs/installation) 0.11.0 and stable Rust. Build the platform CLI from this
checkout while we wait for a compatible release of `gpui-ohos` on crates.io.

- **Building the native library** requires the OpenHarmony NDK. Use the one in DevEco Studio or set
  `OHOS_NDK_HOME` to the SDK's `openharmony` directory containing `native/`.
- **Building and installing a HAP** requires hvigor, ohpm and hdc. DevEco Studio supplies these tools.
  Set `DEVECO_STUDIO_HOME` for a custom installation (`Contents` on macOS). Without hvigor,
  `package` can still generate the project.
- **Building for OpenHarmony without DevEco** requires `OHOS_BASE_SDK_HOME` to point to the SDK root
  with one directory per API. Install `@ohos/hvigor` and `@ohos/hvigor-ohos-plugin` under `HVIGOR_HOME`
  and provide Node.js and Java.

Run these commands from the repository root for ARM64 and API 26. On a phone,
[configure signing](#signing-for-harmonyos-phones) before the first `nsh run`.

```sh
rustup target add aarch64-unknown-linux-ohos
export NSH_HARMONYOS_GPUI_SOURCE="$PWD"
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --bin nsh-platform-harmonyos-gpui
export PATH="$CARGO_TARGET_DIR/debug:$PATH"
hdc list targets
nsh run examples/counter --target harmonyos-gpui
nsh run examples/counter-rust --target harmonyos-gpui
```

For an existing NSH app, run `nsh run --target harmonyos-gpui` in its directory. Keep this checkout
available to the generated Cargo runner. Sharing an absolute `CARGO_TARGET_DIR` lets apps reuse compiled
dependencies.

| Option | Behavior |
| --- | --- |
| `-o, --out DIR` | Choose an empty or previously generated project directory. Defaults to `.nsh/out/harmonyos-gpui/` for `package` and `.nsh/harmonyos-gpui/project/` for `run`, `dev` and `test`. |
| `--runtime-os` | Choose `harmonyos` (default) or `openharmony`. |
| `--api` | Choose a minimum API of `20`, `23` or `26`. The default is `26`. The project and Rust backend use the same API level. |
| `--arch` | Choose `arm64`, `armv7a` or `x86_64`. `package` defaults to `arm64`. Device commands detect the device ABI. |
| `--device ID` | Select a target from `hdc list targets` when multiple devices are connected. |
| `--port PORT` | Set the `dev` server port. The CLI looks for a free port starting at 8790. |
| `--debug` / `--release` | Override the default mode. `package` uses release and device commands use debug. |
| `--native-vsync` | Use NativeVSync for frame callbacks. |
| `--no-hap` | Stop `package` after generating the native library and project. |
| `-v, --verbose` | Print build logs. |

## Device tests

```sh
nsh test examples/counter --target harmonyos-gpui
nsh test examples/testing --target harmonyos-gpui --junit target/device.xml
nsh test examples/testing --target harmonyos-gpui --filter polygon --filter ArkWeb --retry 1 --bail 2
```

Keep the selected device unlocked and the app in the foreground. The CLI installs a test host under
the app's bundle ID, so use a test ID to avoid replacing an existing app. Each `open()` starts a fresh
GPUI session. The test agent captures failure screenshots in `.nsh/harmonyos-gpui/test/artifacts/`.

Pass a test file or directory. Repeat `--filter` to match any of several test name fragments.
`--retry N` allows N additional attempts per failed test. `--bail [N]` stops after N failures across
files, or one if N is omitted. Use `--trace` to inspect mount batches. Run `nsh test examples/counter`
without a target for a headless test.

## Using nshm and native services

Use [nshm](https://nsh.dev/docs/nshm) packages in TSX apps with `nsh add`. The runner links Rust modules
from `nsh.lock`, honors features in `nsh.json` and resolves modules from the app's own Rust crates.
A Rust app selects its crate with `rust` and its registered component with `root` in
[`nsh.json`](examples/counter-rust/nsh.json).

| Example | Behavior |
| --- | --- |
| [WebView](examples/testing/WebEvaluate.tsx) | ArkWeb runs scripts, resolves promises and exchanges messages. Declare `camera` or `microphone` in `capabilities.webview.media` for web capture. |
| [Video](examples/testing/Video.tsx) | Play a local asset, seek and observe playback progress. |
| [Child windows](examples/testing/Window.test.tsx) | On desktop devices, open a window, capture its PNG and close it. |
| [Speech](examples/speech/nsh.json) | Enable the `speech` feature of `nsh-extra` and declare `capabilities.speech` to include the provider and microphone permission. |

Run `nsh run examples/speech --target harmonyos-gpui` on an HMS device. Select **Start / stop dictation**
to call `Speech.start()` and request microphone access. See the [permission dialog](docs/screenshots/speech-permission.jpeg).

Network requests follow system proxy settings. HarmonyOS uses native providers for sharing, trash,
tray items and speech recognition. `--runtime-os openharmony` selects fallback providers and omits HMS
imports. The CLI can sign an OpenHarmony HAP with the SDK's debug keys when the project has no signature.

### Extra services and ArkTS providers

The CLI reads the `speech`, `location`, `camera`, `photos`, `share` and `push` features of `nsh-extra`
from the target's Cargo graph. Declare the required permissions and HARs in `nsh.json` or your
crate's `package.metadata.nsh.harmonyos`. Permissions accept short names, `when` and localized
`reason` values. The example below enables the optional Account and Updater HMS providers.

```json
{
  "harmonyos": {
    "dependencies": {
      "@ohos-rs/ability-plugin-account-hms": "1.0.0-beta.12",
      "@ohos-rs/ability-plugin-updater-hms": "1.0.0-beta.12"
    }
  }
}
```

- The generator uses ArkTS Ability and base plugins `1.0.0-beta.13`. HarmonyOS adds the separate Files and Statusbar HMS packages (`1.0.0-beta.12`) by default for trash and tray. OpenHarmony omits those packages and rejects explicit HMS companions.
- To supply a custom `files`, `statusbar`, `account` or `updater` provider, declare its package in `dependencies` and select the exported instance in `harmonyos.providers`, for example `{"files":"@demo/providers#files"}`. Omit `#name` for the default export. The generator adds the base HAR automatically, honors explicit versions and local paths, and skips automatic HMS injection for that slot. Files and Statusbar instances also serve NSH trash and tray.
- `harmonyos.provider` selects a group of NSH services. Override individual `share`, `trash`, `speech`, `tray` and `push` slots in `harmonyos.providers`. See [PlatformProviderTypes.ets](template/entry/src/main/ets/providers/PlatformProviderTypes.ets).
- Local HAR directories can reference sibling packages with `workspace:*`. The generator resolves these against the entry dependencies in the staged copy. NSH 0.11.0 may warn about the `harmonyos` key. The platform CLI reads it separately.

## Signing for HarmonyOS phones

Use the same output directory for packaging, signing and installation. From the repository root, run

```sh
project="$PWD/examples/counter/.nsh/harmonyos-gpui/project"
nsh package examples/counter --target harmonyos-gpui --debug --no-hap --out "$project"
```

Open that project in DevEco Studio. Under **File → Project Structure → Signing Configs**, configure a
debug signature for the `id` in [nsh.json](examples/counter/nsh.json). Regeneration keeps the signing
configuration. If the project uses `.sign/sign-config.json5`, set `DEVECO_STUDIO_HOME` to the
DevEco Studio 26.0.1+ installation used for signing. This file takes precedence over a matching
name in `build-profile.json5`. The CLI preserves the reference and leaves signing material in place.

Run the following command to build and install the signed HAP.

```sh
nsh run examples/counter --target harmonyos-gpui --out "$project"
```

Find HAPs in `entry/build/default/outputs/default/` under the project. Keep signing material out of Git.

## How it works

The [CLI](src/cli/mod.rs) calls `nsh build`, compiles a [Rust runner](template/runner/lib.rs) into
`libnsh_platform_harmonyos_gpui.so` and generates a Stage project. The runner links a Rust root or
loads a TSX bundle from the HAP. [EntryAbility](template/entry/src/main/ets/entryability/EntryAbility.ets)
starts the host and the [entry page](template/entry/src/main/ets/pages/Index.ets) creates an XComponent.
GPUI draws the NSH tree and handles input. [NativeHost](template/entry/src/main/ets/pages/NativeHost.ets)
attaches ArkWeb and video to the owning window through the [Rust bridge](src/bridge.rs).

See [Architecture](docs/architecture.md), [Embedding](docs/embedding.md) and the
[development guide](docs/development.md) for integration details.

## Status

- The screenshots above show a signed ARM64 debug HAP. The stock quotes and chat replies are demo data.
  To try the same screens, run `nsh run examples/gallery --target harmonyos-gpui` from an NSH 0.11.0 checkout.
  The phone could not load the remote thumbnails, so the Photos screenshot uses the same Gallery images bundled in the HAP.
- All six [device tests](examples/testing) passed on API 26 ARM64 HarmonyOS 2in1 and phone devices. They cover
  platform identity, polygon hit testing and clipping, gradient text, custom shaders, modal and navigation back
  handling, dialogs, scoped text queries, the layout tree, video, ArkWeb and child windows.
- The [TSX counter](docs/screenshots/counter.jpeg) and [Rust counter](docs/screenshots/counter-rust.jpeg)
  run on both devices and the emulator. Speech verification reached the permission dialog. Live recognition, HMS sharing,
  tray and trash, OpenHarmony hardware, other architectures and release signing still need verification.

## Following NSH

The renderer follows `nsh-platform-gpui` 0.11.0. Packaging and system services follow
[nsh-platform-harmonyos](https://github.com/huacnlee/nsh-platform-harmonyos).
This checkout pins [gpui-ohos](https://github.com/ohos-rs/gpui-ohos/commit/7bf286ddff725b796417e00bf6ef37660c4fdf12)
for GPUI Fast 0.1.23. Neither upstream checkout is required. See [NOTICE](NOTICE).

## Development

```sh
nsh dev examples/counter --target harmonyos-gpui --port 8817
```

The CLI uses `hdc rport` to connect the device. Save a TSX file and select **Update ready · Reload**.
From another terminal, run `nsh test examples/counter/App.test.tsx --attach=8817` to test the live window.
Ctrl+C stops the server and removes the mapping. Rebuild Rust roots with `nsh run`.

```sh
cargo test --workspace --locked --all-features
scripts/check-ohos.sh
cargo run --locked -- typedefs
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for checks, commit titles and pull requests.

## License

[Apache License 2.0](LICENSE) · Copyright 2026 richerfu
