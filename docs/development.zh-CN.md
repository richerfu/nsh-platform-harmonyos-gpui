# 开发 HarmonyOS GPUI 应用

[English](development.md) · [架构](architecture.md) · [嵌入指南](embedding.md)

## 环境准备

安装稳定版 Rust、NSH CLI 0.11.0、DevEco Studio、SDK、ohpm、hvigor 和 hdc。将 `OHOS_NDK_HOME` 指向 SDK 下包含 `native/` 的 `openharmony` 目录。自定义安装路径时，将 `DEVECO_STUDIO_HOME` 指向安装根目录，macOS 下为应用内的 `Contents`。以下示例使用 Bash 或 Zsh、API 26 和 ARM64。

在平台仓库根目录执行以下命令。平台和 gpui-ohos 发布兼容版本前，请保留本地源码。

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

## 新建应用

下面的命令在平台仓库旁新建应用目录，复制 TSX 计数器和测试用例，并在设备上运行。

```sh
mkdir ../my-app
cp examples/counter/{App.tsx,App.test.tsx,nsh.json,tsconfig.json} ../my-app/
cd ../my-app
nsh run . --target harmonyos-gpui
```

- **TSX 应用**以 [App.tsx](../examples/counter/App.tsx) 为入口。修改 [nsh.json](../examples/counter/nsh.json) 中的名称和包名，使应用 ID 与签名配置一致。
- **Rust 应用**在空目录中按示例结构放置 [Cargo.toml](../examples/counter-rust/Cargo.toml)、[src/lib.rs](../examples/counter-rust/src/lib.rs) 和 [nsh.json](../examples/counter-rust/nsh.json)。`"rust": "."` 指定 crate 所在目录，`"root": "App"` 指定已注册的根组件。修改 Rust 代码后通过 `nsh run` 重新编译。
- **TSX 调用 Rust 原生模块**时保留 TSX 入口，省略 `root`，用 `rust` 指向本地 crate 或在 `dependencies` 中声明 nshm。将 `nsh.lock` 一并提交。[语音示例](../examples/speech/nsh.json) 同时启用了 `nsh-extra` 的 `speech` feature 和 `capabilities.speech`。HarmonyOS 首次使用麦克风且仍需授权时会显示系统弹窗。

## 运行和测试

多台设备同时连接时用 `--device <hdc-id>` 选择设备。开发 TSX 应用时，保持第一个命令运行，在另一个终端的应用目录中执行第二个命令。

```sh
nsh dev . --target harmonyos-gpui --port 8817
nsh test App.test.tsx --attach=8817
```

保存 TSX 改动后，在应用里点击 **Update ready · Reload**。按 Ctrl+C 退出服务并清理 hdc 端口映射。用 `nsh test . --target harmonyos-gpui --junit results.xml` 启动独立设备测试。失败截图保存在 `.nsh/harmonyos-gpui/test/artifacts/` 下。无界面测试可执行 `nsh test .`。

## 打包和签名

```sh
nsh package . --target harmonyos-gpui --debug --arch arm64 --api 26
```

用 DevEco Studio 打开 `.nsh/out/harmonyos-gpui/`。真机调试时，在 **Signing Configs** 中为默认产品配置签名。重复生成到同一目录可保留签名配置，其他工程文件会重新生成。请勿将签名材料加入版本库。

- 指定 `--no-hap` 可跳过 hvigor，仅生成工程和原生库。构建好的 HAP 位于 `entry/build/default/outputs/default/`。
- `package` 默认构建 release。`run`、`dev` 和 `test` 默认构建 debug，共用 `.nsh/harmonyos-gpui/project/`。要复用已配置签名的工程，请在各命令中指定同一个 `--out` 目录。
- API 可选 20、23、26。请为 `arm64`、`armv7a` 或 `x86_64` 安装匹配的 Rust target。用 `--runtime-os openharmony` 生成 OpenHarmony 对应的服务实现。用 `-v` 查看构建日志。

## 接入已有 Stage 工程

先用 `package --no-hap` 在单独的目录中生成参考工程。选择与已有应用相同的系统、API、ABI 和包名。请勿将 `--out` 指向手动维护的工程。

1. 复制生成的 `entry/libs/<abi>/libnsh_platform_harmonyos_gpui.so`、`entry/src/main/cpp/types/libnsh_platform_harmonyos_gpui/` 和 `entry/src/main/resources/rawfile/` 下的启动资源。保留分包和资源的相对路径。
2. 合并 `entry/oh-package.json5` 的依赖、`module.json5` 的权限和 `resources/base/element/string.json` 中的权限用途说明，使用 ohpm 安装依赖。
3. 引入生成的 `entry/src/main/ets/` 下的服务实现和原生宿主，按 [Ability 和页面配置](embedding.md#integrate-the-arkts-host) 注册插件并挂载 XComponent。
4. 原生代码变更后重新构建并同步生成文件。`nsh dev` 默认启动生成的工程。已有 GPUI 宿主可通过 `dev` feature 和 `AppSource::DevServer` 连接设备可访问的开发服务器。

如需修改平台本身，请参阅[贡献指南](../CONTRIBUTING.md)。
