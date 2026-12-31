# nsh-platform-harmonyos-gpui

[English](README.md)

通过 GPUI Fast 和 [gpui-ohos](https://github.com/ohos-rs/gpui-ohos)，在 **HarmonyOS**（鸿蒙）和 **OpenHarmony** 上运行 [Native Shell](https://github.com/longbridge/nsh)（NSH）应用。

<p>
  <img src="docs/screenshots/home.jpeg" width="19%" alt="NSH Gallery 首页">
  <img src="docs/screenshots/stocks.jpeg" width="19%" alt="自选股行情列表">
  <img src="docs/screenshots/stock-detail.jpeg" width="19%" alt="ORBX 一分钟 K 线图和买卖盘口">
  <img src="docs/screenshots/ai-chat-reply.jpeg" width="19%" alt="AI 聊天示例用表格和代码解释列表虚拟化">
  <img src="docs/screenshots/photos.jpeg" width="19%" alt="展示火箭发射缩略图的相册列表">
</p>

[NSH Gallery](https://github.com/longbridge/nsh/tree/v0.11.0/examples/gallery) 在华为 Mate 60 Pro 上的实机截图，使用 GPUI 渲染，系统为 HarmonyOS 7.0（API 26）。

> **社区维护的平台。** 本仓库基于 NSH 公开的平台扩展接口独立维护。相关 Issue 和 Pull Request 请提交到本仓库。
> 如需使用 ArkUI 原生视图，请参阅 [nsh-platform-harmonyos](https://github.com/huacnlee/nsh-platform-harmonyos)。

## 使用

通过 `--target harmonyos-gpui` 选择 GPUI 渲染，可与 ArkUI 目标 `harmonyos` 共存。
两个后端共用平台名，TSX 用 `platform.name === "harmonyos"`，Rust 用 `platform_name() == "harmonyos"`。
对于平台专属属性和 `platform.select`，手机、平板上的 `platform.os` 为 `"android"`，2in1 和 PC 上为 `"linux"`。

请使用 [NSH CLI](https://nsh.dev/docs/installation) 0.11.0 和稳定版 Rust。
在兼容的 `gpui-ohos` 正式版发布到 crates.io 之前，请从本仓库构建平台 CLI。

- 编译原生库需要 OpenHarmony NDK。可使用 DevEco Studio 自带的 NDK，也可将 `OHOS_NDK_HOME` 指向 SDK 中包含 `native/` 的 `openharmony` 目录。
- 构建和安装 HAP 需要 hvigor、ohpm 和 hdc。DevEco Studio 自带这些工具。自定义安装时，请设置 `DEVECO_STUDIO_HOME`，macOS 上指向应用内的 `Contents`。没有 hvigor 时，`package` 仍可生成工程。
- 独立构建 OpenHarmony 应用时，将 `OHOS_BASE_SDK_HOME` 指向按 API 版本分目录的 SDK 根目录，在 `HVIGOR_HOME` 下安装 `@ohos/hvigor` 和 `@ohos/hvigor-ohos-plugin`，并准备好 Node.js 和 Java。

在仓库根目录执行以下命令。示例使用 ARM64 和 API 26。首次在真机上执行 `nsh run` 前，请先按下文的「HarmonyOS 手机签名」配置调试签名。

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

已有 NSH 应用可以在应用目录执行 `nsh run --target harmonyos-gpui`。生成的 Cargo 工程会引用本仓库，请保留源码。
多个应用共用绝对路径的 `CARGO_TARGET_DIR` 可以复用编译缓存。

| 选项 | 作用 |
| --- | --- |
| `-o, --out DIR` | 指定空目录或本工具生成的工程目录。`package` 默认写入 `.nsh/out/harmonyos-gpui/`，`run`、`dev` 和 `test` 默认共用 `.nsh/harmonyos-gpui/project/`。 |
| `--runtime-os` | 选择 `harmonyos`（默认）或 `openharmony`。 |
| `--api` | 最低 API 可选 `20`、`23` 或 `26`。默认使用 `26`。工程和 Rust 后端会选择对应的 GPUI API 特性。 |
| `--arch` | 可选 `arm64`、`armv7a` 或 `x86_64`。`package` 默认使用 `arm64`，设备命令自动检测设备 ABI。 |
| `--device ID` | 连接多台设备时，从 `hdc list targets` 的输出中选择设备。 |
| `--port PORT` | 设置 `dev` 服务端口，默认从 8790 开始查找空闲端口。 |
| `--debug` / `--release` | 指定构建模式。`package` 默认使用 release，设备命令默认使用 debug。 |
| `--native-vsync` | 使用 NativeVSync 提供帧回调。 |
| `--no-hap` | 让 `package` 只生成原生库和工程。 |
| `-v, --verbose` | 输出构建日志。 |

## 设备测试

```sh
nsh test examples/counter --target harmonyos-gpui
nsh test examples/testing --target harmonyos-gpui --junit target/device.xml
nsh test examples/testing --target harmonyos-gpui --filter polygon --filter ArkWeb --retry 1 --bail 2
```

请保持设备解锁、应用位于前台。CLI 使用应用包名安装测试宿主，建议使用专用测试包名，避免覆盖已安装的应用。
每次 `open()` 都会新建 GPUI 会话。失败截图保存在应用目录的 `.nsh/harmonyos-gpui/test/artifacts/` 下。

可指定测试文件或目录。重复传入 `--filter` 时，用例名包含任意一个筛选词就会运行。
`--retry N` 允许失败用例最多再试 N 次，`--bail [N]` 在多个文件中累计失败 N 次后停止，省略 N 时首次失败即停止。
`--trace` 输出挂载批次。不指定目标的 `nsh test examples/counter` 在主机上运行无界面测试。

## 使用 nshm 与原生服务

TSX 应用可以通过 `nsh add` 安装 [nshm](https://nsh.dev/docs/nshm) 模块。生成的工程会链接 `nsh.lock` 锁定的 Rust 模块，
启用 `nsh.json` 声明的特性，并解析应用自身 Rust crate 依赖的模块。
Rust 应用在 [`nsh.json`](examples/counter-rust/nsh.json) 中用 `rust` 指定 crate，用 `root` 指定注册的根组件。

| 示例 | 功能 |
| --- | --- |
| [WebView](examples/testing/WebEvaluate.tsx) | ArkWeb 执行脚本、处理 Promise 和消息。网页采集音视频时需在 `capabilities.webview.media` 声明 `camera` 或 `microphone`。 |
| [视频](examples/testing/Video.tsx) | 播放本地资源，跳转到指定位置并监听播放进度。 |
| [子窗口](examples/testing/Window.test.tsx) | 在桌面设备上打开子窗口，截取 PNG 并关闭窗口。 |
| [语音识别](examples/speech/nsh.json) | 启用 `nsh-extra` 的 `speech` 特性并声明 `capabilities.speech`，将语音服务和麦克风权限加入工程。 |

在支持 HMS 的设备上运行 `nsh run examples/speech --target harmonyos-gpui`。
点击 **Start / stop dictation**，首次调用 `Speech.start()` 时会请求麦克风权限。[查看授权弹窗](docs/screenshots/speech-permission.jpeg)。

网络请求遵循系统代理设置。HarmonyOS 使用原生服务提供分享、回收站、托盘和语音识别能力。
`--runtime-os openharmony` 会选用后备实现并移除 HMS 导入。OpenHarmony 工程没有签名时，CLI 可使用 SDK 提供的调试密钥签名。

### 扩展服务和 ArkTS Provider

CLI 从目标平台的 Cargo 依赖图读取 `nsh-extra` 的 `speech`、`location`、`camera`、`photos`、`share` 和 `push` 特性。
在应用的 `nsh.json` 或 crate 的 `package.metadata.nsh.harmonyos` 中声明需要的权限和 HAR。
权限支持简写、`when` 和多语言 `reason`。以下配置在 `nsh.json` 中启用可选的账号和更新 HMS 实现。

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

- 生成器使用 `1.0.0-beta.13` 的 ArkTS Ability 和基础插件。HarmonyOS 默认接入独立的 Files 和 Statusbar HMS 包（`1.0.0-beta.12`），为回收站和托盘提供能力。OpenHarmony 不引入这些包，显式声明 HMS 伴生包会报错。
- 自定义 `files`、`statusbar`、`account` 或 `updater` 时，在 `dependencies` 中声明实现包，在 `harmonyos.providers` 中指定导出的实例，例如 `{"files":"@demo/providers#files"}`。省略 `#导出名` 时读取默认导出。生成器会自动补齐基础 HAR，保留显式指定的版本或本地路径，并跳过该项的默认 HMS 注入。`files` 和 `statusbar` 的实例也供 NSH 回收站和托盘使用。
- `harmonyos.provider` 可指定一整组 NSH 服务。`harmonyos.providers` 中的 `share`、`trash`、`speech`、`tray`、`push` 可分别覆盖服务。接口见 [PlatformProviderTypes.ets](template/entry/src/main/ets/providers/PlatformProviderTypes.ets)。
- 本地 HAR 目录中的 `workspace:*` 会按入口模块依赖解析。生成器在工程副本上处理依赖，保留原始目录。NSH 0.11.0 可能提示 `harmonyos` 是未知字段，平台 CLI 会单独读取此配置。

## HarmonyOS 手机签名

打包、签名和安装使用同一个输出目录。在仓库根目录生成工程。

```sh
project="$PWD/examples/counter/.nsh/harmonyos-gpui/project"
nsh package examples/counter --target harmonyos-gpui --debug --no-hap --out "$project"
```

在 DevEco Studio 中打开该工程，进入 **File → Project Structure → Signing Configs**，为 [nsh.json](examples/counter/nsh.json) 中的 `id` 配置调试签名。
再次生成工程时会保留签名配置。若使用 `.sign/sign-config.json5`，请将 `DEVECO_STUDIO_HOME` 指向签名时使用的 DevEco Studio 26.0.1 或更新版本。
同名配置优先读取 `.sign/sign-config.json5`，签名材料保留在原文件里。

用以下命令构建并安装已签名的 HAP。

```sh
nsh run examples/counter --target harmonyos-gpui --out "$project"
```

HAP 位于工程的 `entry/build/default/outputs/default/` 目录。请勿将签名材料提交到 Git。

## 工作原理

[CLI](src/cli/mod.rs) 调用 `nsh build`，将 [Rust 启动代码](template/runner/lib.rs) 编译成 `libnsh_platform_harmonyos_gpui.so`，并生成 Stage 模型工程。
Rust 根组件直接链接到原生库，TSX 应用从 HAP 加载应用包。
[EntryAbility](template/entry/src/main/ets/entryability/EntryAbility.ets) 启动宿主，[入口页面](template/entry/src/main/ets/pages/Index.ets) 创建 XComponent。
GPUI 绘制 NSH 视图树并处理输入。[NativeHost](template/entry/src/main/ets/pages/NativeHost.ets) 通过 [Rust 桥接层](src/bridge.rs) 将 ArkWeb 和视频组件挂载到所属窗口。

集成细节见[架构说明](docs/architecture.md)、[嵌入指南](docs/embedding.md)和[开发指南](docs/development.zh-CN.md)。

## 状态

- 上方截图来自已签名的 ARM64 调试版 Gallery。行情和聊天回复均为示例数据。
  在 NSH 0.11.0 源码根目录运行 `nsh run examples/gallery --target harmonyos-gpui` 可体验这些页面。
  手机未能加载远程缩略图，因此相册页截图使用了随 HAP 打包的 Gallery 原始缩略图。
- [设备测试](examples/testing)的 6 项用例均已在 API 26 ARM64 HarmonyOS 2in1 与手机真机上通过，覆盖平台名、多边形命中与裁剪、渐变文本、自定义着色器、模态与导航返回、对话框、局部文本查询、布局树、原生视频、ArkWeb 和子窗口。
- [TSX 计数器](docs/screenshots/counter.jpeg)和 [Rust 计数器](docs/screenshots/counter-rust.jpeg) 已在真机与模拟器上验证通过。语音示例已验证到授权弹窗。实际语音识别、HMS 分享、托盘和回收站、OpenHarmony 真机、其他架构及发布签名仍待验证。

## 跟进 NSH

渲染实现跟随 `nsh-platform-gpui` 0.11.0。打包和系统服务参考 [nsh-platform-harmonyos](https://github.com/huacnlee/nsh-platform-harmonyos)。
为匹配 GPUI Fast 0.1.23，当前固定使用 [gpui-ohos 的指定提交](https://github.com/ohos-rs/gpui-ohos/commit/7bf286ddff725b796417e00bf6ef37660c4fdf12)。
构建时无需在本地检出两个上游仓库。来源及修改说明见 [NOTICE](NOTICE)。

## 开发

```sh
nsh dev examples/counter --target harmonyos-gpui --port 8817
```

CLI 通过 `hdc rport` 连接设备。修改并保存 TSX 文件后，点击 **Update ready · Reload** 应用更新。
在另一终端执行 `nsh test examples/counter/App.test.tsx --attach=8817` 可以测试当前窗口。
按 Ctrl+C 停止服务并清理端口映射。修改 Rust 根组件后用 `nsh run` 重新编译。

```sh
cargo test --workspace --locked --all-features
scripts/check-ohos.sh
cargo run --locked -- typedefs
```

## 参与贡献

检查项、提交标题和 Pull Request 规范见[贡献指南](CONTRIBUTING.md)。

## 许可

[Apache License 2.0](LICENSE) · Copyright 2026 richerfu
