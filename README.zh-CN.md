# nsh-platform-harmonyos-gpui

[English](README.md) · [开发指南](docs/development.zh-CN.md) · [嵌入指南](docs/embedding.md)

通过 [gpui-ohos](https://github.com/ohos-rs/gpui-ohos) 在 HarmonyOS 上运行 [NSH](https://github.com/longbridge/nsh) 的 TSX 和 Rust 应用。NSH 的外部目标名是 `harmonyos-gpui`，可与 `harmonyos` 目标共存。

通过 `--target harmonyos-gpui` 选择 GPUI 渲染。应用内可与 ArkUI 共用平台判断，TSX 用 `platform.name === "harmonyos"`，Rust 用 `platform_name() == "harmonyos"`。

| [TSX 计数器](examples/counter/App.tsx) | [Rust 计数器](examples/counter-rust/src/lib.rs) |
| --- | --- |
| ![在 HarmonyOS 2in1 模拟器上点击 Add one 后计数为 1](docs/screenshots/counter.jpeg) | ![在同一模拟器上点击 Tap 后计数为 1](docs/screenshots/counter-rust.jpeg) |

> 目前使用 NSH 0.11.0 和固定提交的 `gpui-ohos`。正式发布前需要切换到兼容的 crates.io 版本。开发时请从本仓库构建 CLI。

## 快速运行

准备好 Rust、NSH CLI 0.11.0、DevEco Studio 和 HarmonyOS SDK。示例使用 API 26 和 ARM64。首次构建需要通过 Cargo 和 ohpm 下载依赖。自定义安装时，设置 `DEVECO_STUDIO_HOME` 指向 DevEco Studio 安装目录（macOS 上是应用内的 `Contents`），`OHOS_NDK_HOME` 指向包含 `native/` 的 `openharmony/` 目录。

在仓库根目录执行以下命令。示例使用 POSIX shell，设置绝对路径的 `CARGO_TARGET_DIR` 可让各示例复用编译缓存。

```sh
rustup target add aarch64-unknown-linux-ohos
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --bin nsh-platform-harmonyos-gpui
export PATH="$CARGO_TARGET_DIR/debug:$PATH"
hdc list targets
nsh run examples/counter --target harmonyos-gpui
nsh run examples/counter-rust --target harmonyos-gpui
```

有多台设备时加上 `--device <hdc 设备 ID>`。也可以用 `cargo install --locked --path .` 安装 CLI。生成的应用会把本仓库作为 Cargo 路径依赖，请保留源码。移动仓库后可以设置 `NSH_HARMONYOS_GPUI_SOURCE` 指向新目录。

## 开发与测试

```sh
nsh dev examples/counter --target harmonyos-gpui --port 8817
```

CLI 用 `hdc rport` 把设备的端口映射到本地 NSH 开发服务。保存 TSX 文件后，点击窗口顶部的 **Update ready · Reload** 应用更新。开发日志会转发到终端。结束时按 Ctrl+C 关闭服务并清理映射。Rust 根组件需要重新编译，请使用 `nsh run`。

要复用运行中的开发窗口，在另一个终端执行 `nsh test examples/counter/App.test.tsx --attach=8817`。要在设备上从头运行用例，使用独立目标。

```sh
nsh test examples/counter --target harmonyos-gpui
nsh test examples/testing --target harmonyos-gpui --junit target/device.xml
```

设备测试会安装测试 HAP，为每次 `open()` 新建开发会话。可以用 `--device` 选择设备，`--trace` 输出跟踪信息。重复传入 `--filter` 可匹配任一名称片段。`--retry N` 允许每个失败用例再试 N 次，`--bail [N]` 在多个文件中累计失败 N 次后停止，省略 N 时默认一次。

```sh
nsh test examples/testing --target harmonyos-gpui --filter polygon --filter ArkWeb --retry 1 --bail 2
```

失败截图保存在应用的 `.nsh/harmonyos-gpui/test/artifacts/`。在主机运行无界面计数器测试用 `nsh test examples/counter`，检查 CLI 和平台逻辑用 `cargo test --locked --all-features`。

## 原生能力

GPUI 负责 NSH 布局、绘制、输入和窗口管理。[NativeHost](template/entry/src/main/ets/pages/NativeHost.ets) 通过 [Rust 桥接层](src/bridge.rs) 在对应的 Ability 窗口挂载原生控件。生成的工程直接包含 ArkTS 服务和 N-API 类型声明。

| 能力 | 接入与验证 |
| --- | --- |
| [WebView](examples/testing/WebEvaluate.tsx) | 使用 ArkWeb，支持脚本执行、Promise、消息和导航策略。网页访问相机或麦克风时需在 `capabilities.webview.media` 声明 `camera` 或 `microphone`。 |
| [视频](examples/testing/Video.tsx) | 使用系统 Video 组件，支持资源加载、播放、跳转、进度与结束事件。 |
| [窗口](examples/testing/Window.test.tsx) | 在 2in1 设备上打开和关闭子窗口，测试代理可以按窗口 ID 截取 PNG。 |
| 平台服务 | 通过系统代理执行网络请求，支持原生分享、托盘和回收站。HarmonyOS 使用 HMS 提供相应服务，OpenHarmony 工程不导入 HMS 模块。 |

### 语音识别

[语音示例](examples/speech/nsh.json) 同时声明 `nsh-extra` 的 `speech` feature 和 `capabilities.speech`。CLI 从 Cargo 的依赖解析结果启用平台 `speech` feature，并将麦克风权限和用途写进 HAP。

```sh
nsh run examples/speech --target harmonyos-gpui
```

在支持 HMS 语音识别的设备上点击 **Start / stop dictation**，首次调用 `Speech.start()` 时才会请求麦克风权限。已授权的应用不会重复弹窗。[查看模拟器上的授权弹窗](docs/screenshots/speech-permission.jpeg)。

## 打包与签名

```sh
nsh package examples/counter --target harmonyos-gpui --debug
nsh package examples/counter-rust --target harmonyos-gpui --debug
```

- `package` 默认构建 release，`run`、`dev` 和 `test` 默认构建 debug。可用 `--debug` 或 `--release` 指定模式。
- `package` 写入应用目录下的 `.nsh/out/harmonyos-gpui/`。`run`、`dev` 和 `test` 共用 `.nsh/harmonyos-gpui/project/`。指定 `--out <目录>` 可以复用同一个工程。请使用空目录或本工具生成的目录。
- `--no-hap` 只生成包含原生库的 DevEco 工程。检测不到 DevEco 构建工具时，`package` 也会保留工程。HAP 位于工程的 `entry/build/default/outputs/default/`。
- HarmonyOS 真机需要匹配应用 `id` 的签名。用 DevEco Studio 打开生成的工程，在 **Signing Configs** 中设置默认产品的签名。再次使用同一输出目录时会保留签名配置，其他生成文件可能被覆盖。请勿提交私钥、签名配置或生成目录。
- `--api` 可选 `20`、`23`、`26`，默认 `26`。`--arch` 可选 `arm64`、`armv7a`、`x86_64`，需要安装相应的 Rust OHOS target。`run` 和 `dev` 会尝试读取设备 ABI。`--native-vsync` 使用 GPUI 的 NativeVSync 帧回调。
- `--runtime-os openharmony` 生成 OpenHarmony 工程。未配置签名且 SDK 提供调试密钥时会尝试使用 SDK 工具签名。使用 `-v` 查看完整的 Cargo、ohpm 和 hvigor 输出。

## 实现

[CLI](src/cli/mod.rs) 调用 `nsh build`，为应用生成独立的 Rust cdylib 工程。TSX 应用链接基础 UI 集与声明的 Rust nshm 模块，Rust 应用链接 NSH 生成的 `rust-app`。构建时把原生库、启动配置、应用清单、能力声明、JS 入口、拆分模块和资源打入 HAP。运行时预加载静态依赖，按需读取动态模块。开发模式从服务加载应用。

[EntryAbility](template/entry/src/main/ets/entryability/EntryAbility.ets) 注册桥接插件，[Index](template/entry/src/main/ets/pages/Index.ets) 提供主窗口的 XComponent。[原生入口](template/runner/lib.rs) 保存 GPUI 的 `ApplicationHandle`，由 [OHOS 适配层](src/ohos.rs) 启动应用。NSH 根组件直接挂载到主窗口，绘制与输入由 GPUI Fast 处理。资源从 HAP 的 `rawfile/assets` 读取，存储和缓存使用 Ability 沙箱。

已有 GPUI 应用可以使用库导出的 `gpui`、`AppView`、`AppOptions::for_ability`、`AppSource` 和 `run_app`。库仅在 OHOS target 上导出这些接口。独立启动时需要在 Ability 生命周期内持有 `run_app` 返回的句柄。默认支持 Rust 根组件，TSX 可启用 `backend`，连接开发服务器还需启用 `dev`。

渲染代码移植自 `nsh-platform-gpui` 0.11.0，避免在 OHOS 上引入桌面 Linux 的 X11 和 Wayland 依赖。SDK 发现、工程生成、原生服务和设备测试参考了 [nsh-platform-harmonyos](https://github.com/huacnlee/nsh-platform-harmonyos)。为匹配 GPUI Fast 0.1.23，依赖固定在 gpui-ohos 的 `e175e52d` 提交。两个上游仓库都不需要放在本地。来源与修改说明见 [NOTICE](NOTICE)。

## 验证范围

在 HarmonyOS API 26 ARM64 2in1 模拟器上，[设备测试](examples/testing)覆盖平台名、多边形命中、局部文本查询、布局树、原生视频、ArkWeb 和子窗口截图。TSX 计数器、Rust 计数器与语音示例均已生成 debug HAP。语音示例已验证到系统弹出授权请求，尚未验证实际录音和识别结果。

OpenHarmony 设备、其他架构、真机签名、release HAP 和 HMS 分享、托盘、回收站仍需分别验证。系统剪贴板读取依赖设备权限和签名，未授权时模拟器可能输出 `READ_PASTEBOARD` 警告。

## 贡献

请先阅读[贡献规范](CONTRIBUTING.md)和[架构说明](docs/architecture.md)。修改桥接函数后运行 `cargo run --locked -- typedefs`，同时提交生成的类型声明。提交标题与 PR 标题使用英文，格式为 `<area>: <Imperative sentence>`。

## 许可

[Apache License 2.0](LICENSE) · Copyright 2026 richerfu
