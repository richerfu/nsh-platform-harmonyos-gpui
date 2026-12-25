# How the HarmonyOS GPUI target works

The [platform manifest](../nsh.json) names the external target
`harmonyos-gpui`. NSH invokes the host executable
`nsh-platform-harmonyos-gpui`. The same package exports a Rust library
when the target environment is `ohos`. In the running app, TSX
`platform.name` and Rust `platform_name()` both return `"harmonyos"`,
the same value as the ArkUI backend.

## From an app to a window

| Stage | Responsibility |
| --- | --- |
| [CLI](../src/cli/mod.rs) | Read the app's `nsh.json`, choose the SDK and ABI, invoke NSH and prepare the output directory. |
| [Runner](../src/cli/runner.rs) | Generate a Cargo workspace with a cdylib, register UI sets and link the Rust root or native modules. |
| [Stage project](../src/cli/project.rs) | Select providers and permissions, copy the library and launch resources and keep the existing signing configuration when regenerating. |
| [EntryAbility](../template/entry/src/main/ets/entryability/EntryAbility.ets) | Register the native host and Ability plugins. The [entry page](../template/entry/src/main/ets/pages/Index.ets) creates the XComponent. |
| [Ability entry](../template/runner/lib.rs) | Register the app's UI sets, call `launch` and retain the GPUI application handle. |
| [OHOS runtime](../src/ohos.rs) | Attach the Ability and sandbox, start GPUI and open the root when its surface is available. |
| [AppView](../src/app.rs) | Bind the NSH engine to a GPUI view. Mount committed changes, paint the surface and route input back to the engine. |

The generated project stores `nsh-launch.json` in
`entry/src/main/resources/rawfile/`. A Rust root comes from the generated
`rust-app` crate. For TSX, the [loader](../src/hap/mod.rs) reads the packaged
entry (`bundle.js` or `bundle.nshc`), app metadata and chunks. It preloads
static dependencies and reads dynamic modules on demand. Packaged
`asset:/` URIs resolve under `rawfile/assets/`. Development uses the
`devUrl` from the launch configuration and a forwarded hdc port.

## Cargo features

| Selection | Effect |
| --- | --- |
| No default features | Embed a Rust root. The CLI adds `svg` and `net` for Rust apps. |
| `js` | Enable the JS engine and package APIs. |
| `backend` | Include the JS runtime, base UI features and network services for TSX apps. |
| `dev` | Add the development client, test agent and window plugin to `backend`. |
| `speech` | Link the speech integration when the app resolves `nsh-extra` with speech enabled. |
| `api-26` | Enable the GPUI API 26 path when the CLI selects API 26. API 20 and 23 use the baseline path. |
| `native-vsync` | Request NativeVSync with `--native-vsync`. XComponent frame callbacks are the default. |

## Native controls and services

GPUI draws the NSH tree. [NativeHost](../template/entry/src/main/ets/pages/NativeHost.ets)
places ArkWeb and video views in the corresponding Ability window. The
[bridge](../src/bridge.rs) sends requests through a nonblocking N-API
thread-safe function. ArkTS reports events and service responses with a
session and target identifier. Replacing a session retires the previous
speech session. Late events from a disconnected host are ignored.

GPUI, the Ability and the system window manager have separate window IDs.
The bridge matches live native window handles and refreshes the window
list if necessary. Child-window screenshots use the device test agent.
A host should never guess a window ID from creation order.

Project generation selects HarmonyOS or OpenHarmony providers, including
the fallback implementations for systems without HMS. Capability checks
and OS permission requests apply independently. The speech example
requests the microphone on first use.

## Maintaining compatibility

The renderer follows NSH's GPUI platform. The CLI, service adapters and
device tests follow the HarmonyOS platform. [NOTICE](../NOTICE) records
the revisions. Keep generic behavior in NSH's existing extension points.
Compare changes with both upstreams and run the
[contribution checks](../CONTRIBUTING.md) before submitting a PR.
