# Develop a HarmonyOS GPUI app

[简体中文](development.zh-CN.md) · [Architecture](architecture.md) · [Embedding](embedding.md)

## Prepare the host

Use stable Rust, NSH CLI 0.11.0 and DevEco Studio with the SDK, ohpm,
hvigor and hdc. Set `OHOS_NDK_HOME` to the SDK's `openharmony` directory
containing `native/`. For a custom DevEco installation, set
`DEVECO_STUDIO_HOME` to the installation root (`Contents` on macOS).
The commands below use Bash or Zsh, API 26 and ARM64.

Run these commands from the platform checkout. Keep it available until
the platform and its gpui-ohos dependency have compatible releases.

```sh
rustup target add aarch64-unknown-linux-ohos
export NSH_HARMONYOS_GPUI_SOURCE="$PWD"
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --bin nsh-platform-harmonyos-gpui
export PATH="$CARGO_TARGET_DIR/debug:$PATH"
nsh -V
nsh-platform-harmonyos-gpui --version
hdc list targets
```

## Start a new app

Create an empty directory for your app. The following commands copy the
minimum TSX example into a new directory next to this repository.

```sh
mkdir ../my-app
cp examples/counter/{App.tsx,App.test.tsx,nsh.json,tsconfig.json} ../my-app/
cd ../my-app
nsh run . --target harmonyos-gpui
```

- **TSX** uses [App.tsx](../examples/counter/App.tsx) as its entry point.
  Change the name and bundle ID in [nsh.json](../examples/counter/nsh.json).
  Match the ID to the signing profile.
- **Rust** uses [this Cargo manifest](../examples/counter-rust/Cargo.toml)
  and [root component](../examples/counter-rust/src/lib.rs). Copy those
  files with the same layout and [the Rust manifest](../examples/counter-rust/nsh.json)
  into an empty app directory. `"rust": "."` locates the crate and
  `"root": "App"` selects the registered component. Rebuild with `nsh run`
  after changing Rust code.
- **TSX with native Rust modules** keeps the TSX entry. Omit `root` and
  reference the local crate with `rust` or declare an nshm in
  `dependencies`. Keep `nsh.lock` with the project. The
  [speech example](../examples/speech/nsh.json) enables the `speech`
  feature of `nsh-extra` and declares `capabilities.speech`. On HarmonyOS
  the microphone prompt appears on first use when permission is pending.

## Run and test

Pass `--device <hdc-id>` to choose among connected devices. For TSX
development, keep the first command running and use another terminal
in the app directory for the second command.

```sh
nsh dev . --target harmonyos-gpui --port 8817
nsh test App.test.tsx --attach=8817
```

Save a TSX change and select **Update ready · Reload** in the app.
Ctrl+C stops the server and removes the hdc port mapping. Use
`nsh test . --target harmonyos-gpui --junit results.xml` for a fresh
device test run. The test agent saves failure screenshots under
`.nsh/harmonyos-gpui/test/artifacts/`. Use `nsh test .` for a headless run.

## Package and sign

```sh
nsh package . --target harmonyos-gpui --debug --arch arm64 --api 26
```

Open `.nsh/out/harmonyos-gpui/` in DevEco Studio. Configure the default
product under **Signing Configs** for a physical device. Reuse the same
output directory to preserve signing. The CLI regenerates the other
project files. Keep signing material outside source control.

- Use `--no-hap` to generate the project and library without hvigor.
  HAP files go to `entry/build/default/outputs/default/`.
- `package` defaults to release. `run`, `dev` and `test` default to debug
  and share `.nsh/harmonyos-gpui/project/`. Use the same `--out` directory
  on each command if you want to share a signed project.
- Select API 20, 23 or 26 and the matching Rust target for `arm64`,
  `armv7a` or `x86_64`. Use `--runtime-os openharmony` to generate the
  OpenHarmony providers. Use `-v` to diagnose a build.

## Integrate into an existing Stage project

Generate a reference project with `package --no-hap` in a separate
directory. Use the same OS, API, ABI and bundle ID as the existing app.
Never point `--out` at a hand-maintained project.

1. Copy the generated `entry/libs/<abi>/libnsh_platform_harmonyos_gpui.so`,
   `entry/src/main/cpp/types/libnsh_platform_harmonyos_gpui/` and the
   launch resources under `entry/src/main/resources/rawfile/`. Preserve
   the relative paths of chunks and assets.
2. Merge `entry/oh-package.json5` dependencies, `module.json5` permissions
   and the corresponding reason strings in `resources/base/element/string.json`.
   Install dependencies with ohpm.
3. Bring in the generated `entry/src/main/ets/` providers and native host.
   Follow the [Ability and page setup](embedding.md#integrate-the-arkts-host)
   to register plugins and mount the XComponent.
4. After a native change rebuild and sync the generated files. For TSX
   development, `nsh dev` launches its generated project. An existing
   GPUI host can use `AppSource::DevServer` with a reachable development
   server and the `dev` feature.

See [CONTRIBUTING](../CONTRIBUTING.md) to change the platform itself.
