//! Write the Stage application around the generated native runner.

use crate::cli::{
    Options, Runtime, clear_generated,
    paths::join_relative,
    runner,
    sdk::{self, Arch, Ndk},
};
use anyhow::{Context as _, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
pub(crate) struct Config {
    pub(crate) id: String,
    name: String,
    #[serde(default = "default_version")]
    version: String,
    #[serde(default = "default_build")]
    build: u32,
    root: Option<String>,
    appearance: Option<String>,
    icon: Option<Value>,
    #[serde(default)]
    capabilities: Value,
    #[serde(skip)]
    pub(crate) speech: bool,
    #[serde(skip)]
    directory: PathBuf,
}

fn default_version() -> String {
    "1.0.0".into()
}
fn default_build() -> u32 {
    1
}

impl Config {
    pub(crate) fn read(app: &Path) -> Result<Self> {
        let mut manifest: Value = serde_json::from_slice(
            &fs::read(app.join("nsh.json")).context("Cannot read nsh.json in the app directory")?,
        )
        .context("Invalid nsh.json")?;
        let fields = manifest
            .as_object_mut()
            .context("Expected an object in nsh.json")?;
        let directory = app.file_name().and_then(|n| n.to_str()).unwrap_or("app");
        fields.entry("name").or_insert_with(|| json!(directory));
        fields.entry("id").or_insert_with(|| {
            let segment = directory
                .to_ascii_lowercase()
                .replace(|c: char| !c.is_ascii_alphanumeric(), "_");
            let segment = segment.trim_matches('_');
            let segment = match segment.as_bytes().first() {
                None => "app".to_owned(),
                Some(c) if c.is_ascii_digit() => format!("app_{segment}"),
                _ => segment.to_owned(),
            };
            json!(format!("com.example.{segment}"))
        });
        if let Some(Value::String(build)) = fields.get("build") {
            let number = build
                .parse::<u32>()
                .context("Invalid build number in nsh.json")?;
            fields.insert("build".into(), json!(number));
        }
        let mut config: Self = serde_json::from_value(manifest).context("Invalid nsh.json")?;
        ensure!(
            config.id.split('.').count() >= 2
                && config.id.split('.').all(|part| !part.is_empty()
                    && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')),
            "nsh.json id must be a HarmonyOS bundle name"
        );
        ensure!(
            !config.name.trim().is_empty() && config.build > 0,
            "Invalid app name or build number"
        );
        config.directory = app.to_path_buf();
        Ok(config)
    }

    pub(crate) fn rust(&self) -> bool {
        self.root.is_some()
    }

    fn icon(&self) -> Option<PathBuf> {
        let icon = self.icon.as_ref()?;
        let file = icon
            .as_str()
            .or_else(|| icon["harmonyos"].as_str())
            .or_else(|| icon["default"].as_str())?;
        Some(join_relative(&self.directory, file))
    }
}

fn save(file: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    fs::create_dir_all(file.parent().unwrap())?;
    fs::write(file, data).with_context(|| format!("writing {}", file.display()))
}

fn write_json(file: &Path, value: Value) -> Result<()> {
    save(file, serde_json::to_vec_pretty(&value)?)
}

fn profile(out: &Path, opts: &Options, ndk: &Ndk) -> Result<bool> {
    let file = out.join("build-profile.json5");
    let mut profile: Value =
        serde_json::from_str(include_str!("../../template/build-profile.json5"))?;
    let product = &mut profile["app"]["products"][0];
    match opts.runtime_os {
        Runtime::Harmonyos => {
            product["compatibleSdkVersion"] = json!(opts.api.harmonyos_version());
            product["targetSdkVersion"] = json!(opts.api.harmonyos_version());
        }
        Runtime::Openharmony => {
            let version = |level: u32| {
                if level >= 26 {
                    json!(format!("{level}.0.0"))
                } else {
                    json!(level)
                }
            };
            let api = sdk::BaseSdk::find()
                .map(|sdk| sdk.api)
                .or_else(|| ndk.api_version())
                .unwrap_or(opts.api.number());
            ensure!(
                api >= opts.api.number(),
                "OpenHarmony SDK is older than the requested API"
            );
            product["runtimeOS"] = json!("OpenHarmony");
            product["compatibleSdkVersion"] = version(opts.api.number());
            product["targetSdkVersion"] = version(api);
            product["compileSdkVersion"] = version(api);
        }
    }
    let mut signed = false;
    if file.is_file() {
        let old: Value = json5::from_str(&fs::read_to_string(&file)?).context(
            "Cannot parse existing build-profile.json5. Signing settings were left intact",
        )?;
        if let Some(configs) = old["app"]["signingConfigs"].as_array() {
            let name = old["app"]["products"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["name"] == "default")
                .and_then(|p| p["signingConfig"].as_str());
            if let Some(name) = name {
                product["signingConfig"] = json!(name);
                signed = configs.iter().any(|c| c["name"] == name);
            }
            profile["app"]["signingConfigs"] = json!(configs);
        }
    }
    write_json(&file, profile)?;
    Ok(signed)
}

fn copy_assets(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for file in fs::read_dir(from)? {
        let file = file?;
        let dest = to.join(file.file_name());
        let kind = file.file_type()?;
        if kind.is_dir() {
            copy_assets(&file.path(), &dest)?;
        } else {
            ensure!(
                kind.is_file(),
                "Unexpected asset type at {}",
                file.path().display()
            );
            fs::copy(file.path(), dest)?;
        }
    }
    Ok(())
}

fn resources(
    raw: &Path,
    config: &Config,
    build: &Path,
    port: Option<u16>,
    capabilities: Option<Value>,
    release: bool,
) -> Result<()> {
    let mut launch = json!({
        "name": config.name, "id": config.id, "appearance": config.appearance
    });
    clear_generated(raw)?;
    fs::create_dir_all(raw)?;
    if let Some(port) = port {
        launch["devUrl"] = json!(format!("ws://127.0.0.1:{port}/ws"));
    } else if !config.rust() {
        fs::copy(build.join("app.json"), raw.join("app.json"))?;
        if let Some(caps) = capabilities {
            write_json(&raw.join("capabilities.json"), caps)?;
        }
        // Source is portable between compatible QuickJS builds.
        let entry = "bundle.js";
        launch["entry"] = json!(entry);
        fs::copy(build.join(entry), raw.join(entry))?;
        for file in fs::read_dir(build)? {
            let file = file?;
            let name = file.file_name();
            let Some(name) = name.to_str() else { continue };
            if name != entry
                && (name.ends_with(".js") || (!release && name.ends_with(".js.map")))
                && file.file_type()?.is_file()
            {
                fs::copy(file.path(), raw.join(name))?;
            }
        }
    }
    if build.join("assets").is_dir() {
        copy_assets(&build.join("assets"), &raw.join("assets"))?;
    }
    write_json(&raw.join("nsh-launch.json"), launch)
}

fn permissions(config: &Config, caps: Option<&Value>, dev: bool) -> (Value, Value) {
    let mut permissions = Vec::new();
    let mut reasons = Vec::new();
    if dev || caps.is_none_or(|c| c.get("network").is_some() || c.get("webview").is_some()) {
        permissions.push(json!({"name":"ohos.permission.INTERNET"}));
        permissions.push(json!({"name":"ohos.permission.GET_NETWORK_INFO"}));
    }
    let media = |kind: &str| {
        config
            .capabilities
            .pointer("/webview/media")
            .or_else(|| caps?.pointer("/webview/media"))
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().any(|v| v == kind))
    };
    for (requested, name, reason) in [
        (
            config.speech || media("microphone"),
            "MICROPHONE",
            if config.speech {
                "The app uses the microphone for speech recognition."
            } else {
                "The app's web pages use the microphone."
            },
        ),
        (
            media("camera"),
            "CAMERA",
            "The app's web pages use the camera.",
        ),
    ] {
        if !requested {
            continue;
        }
        let key = format!("nsh_{}_reason", name.to_ascii_lowercase());
        reasons.push(json!({"name":key, "value":reason}));
        permissions.push(json!({
            "name":format!("ohos.permission.{name}"), "reason":format!("$string:{key}"),
            "usedScene":{"abilities":["EntryAbility"],"when":"inuse"}
        }));
    }
    (json!(permissions), json!({"string": reasons}))
}

fn providers(out: &Path, runtime: Runtime, speech: bool) -> Result<()> {
    let directory = out.join("entry/src/main/ets/providers");
    let mut source =
        include_str!("../../template/entry/src/main/ets/providers/PlatformProviders.ets")
            .to_owned();
    macro_rules! provider {
        ($name:literal, $enabled:expr) => {{
            let class = concat!("Hms", $name, "Provider");
            let file = directory.join(format!("{class}.ets"));
            if runtime == Runtime::Harmonyos && $enabled {
                save(
                    &file,
                    include_bytes!(concat!(
                        "../../template/entry/src/main/ets/providers/Hms",
                        $name,
                        "Provider.ets"
                    )),
                )?;
            } else {
                clear_generated(&file)?;
                source = source
                    .replace(&format!("import {{ {class} }} from \"./{class}\";\n"), "")
                    .replace(class, concat!("Unsupported", $name, "Provider"));
            }
        }};
    }
    provider!("Share", true);
    provider!("Trash", true);
    provider!("Tray", true);
    provider!("Speech", speech);
    save(&directory.join("PlatformProviders.ets"), source)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn generate(
    out: &Path,
    config: &Config,
    build: &Path,
    port: Option<u16>,
    opts: &Options,
    ndk: &Ndk,
    arch: Arch,
    library: &Path,
) -> Result<bool> {
    let marker = out.join(".nsh-harmonyos-gpui");
    ensure!(
        !out.exists() || marker.is_file() || fs::read_dir(out)?.next().is_none(),
        "Choose an empty output directory. {} contains another project",
        out.display()
    );
    save(&marker, b"Generated by nsh-platform-harmonyos-gpui\n")?;
    let signed = profile(out, opts, ndk)?;
    macro_rules! files {
        ($($file:literal),+) => { $(save(&out.join($file), include_bytes!(concat!("../../template/", $file)))?;)+ };
    }
    files!(
        "hvigorfile.ts",
        "oh-package.json5",
        "hvigor/hvigor-config.json5",
        "entry/hvigorfile.ts",
        "entry/oh-package.json5",
        "entry/build-profile.json5",
        "entry/src/main/cpp/types/libnsh_platform_harmonyos_gpui/Index.d.ts",
        "entry/src/main/cpp/types/libnsh_platform_harmonyos_gpui/oh-package.json5",
        "entry/src/main/ets/core/NshRuntimeTypes.ets",
        "entry/src/main/ets/desktop/DesktopMenuUtils.ets",
        "entry/src/main/ets/entryability/EntryAbility.ets",
        "entry/src/main/ets/features/NativeShare.ets",
        "entry/src/main/ets/features/NativeSpeech.ets",
        "entry/src/main/ets/features/NativeTray.ets",
        "entry/src/main/ets/features/NativeWebViews.ets",
        "entry/src/main/ets/pages/Index.ets",
        "entry/src/main/ets/pages/NativeHost.ets",
        "entry/src/main/ets/providers/NativeTrash.ets",
        "entry/src/main/ets/providers/PlatformProviderTypes.ets",
        "entry/src/main/resources/base/profile/main_pages.json",
        "entry/src/main/resources/base/element/color.json"
    );
    let mut module: Value =
        serde_json::from_str(include_str!("../../template/entry/src/main/module.json5"))?;
    let caps = build.join("capabilities.json");
    let capabilities = if caps.try_exists()? {
        let value: Value = serde_json::from_slice(&fs::read(caps)?)?;
        ensure!(value.is_object(), "Invalid capabilities.json");
        Some(value)
    } else {
        None
    };
    providers(out, opts.runtime_os, config.speech)?;
    let (permissions, reasons) = permissions(config, capabilities.as_ref(), port.is_some());
    if permissions != json!([]) {
        module["module"]["requestPermissions"] = permissions;
    }
    let strings = out.join("entry/src/main/resources/base/element/string.json");
    if reasons["string"] == json!([]) {
        clear_generated(&strings)?;
    } else {
        write_json(&strings, reasons)?;
    }
    write_json(&out.join("entry/src/main/module.json5"), module)?;
    write_json(
        &out.join("AppScope/app.json5"),
        json!({"app":{
            "bundleName":config.id, "versionCode":config.build, "versionName":config.version,
            "icon":"$media:app_icon", "label":"$string:app_name"
        }}),
    )?;
    write_json(
        &out.join("AppScope/resources/base/element/string.json"),
        json!({"string":[{"name":"app_name","value":config.name}]}),
    )?;
    let media = out.join("AppScope/resources/base/media");
    clear_generated(&media)?;
    if let Some(icon) = config.icon() {
        let extension = icon.extension().and_then(|e| e.to_str()).unwrap_or("");
        ensure!(
            matches!(extension, "svg" | "png" | "jpg" | "webp"),
            "Unsupported icon format"
        );
        save(
            &media.join(format!("app_icon.{extension}")),
            fs::read(&icon).with_context(|| format!("reading {}", icon.display()))?,
        )?;
    } else {
        save(
            &media.join("app_icon.svg"),
            include_bytes!("../../template/app_icon.svg"),
        )?;
    }
    resources(
        &out.join("entry/src/main/resources/rawfile"),
        config,
        build,
        port,
        capabilities,
        opts.is_release(),
    )?;
    let libs = out.join("entry/libs");
    clear_generated(&libs)?;
    let abi = libs.join(arch.abi());
    fs::create_dir_all(&abi)?;
    fs::copy(library, abi.join(runner::LIBRARY))?;
    let cpp = ndk
        .native
        .join("llvm/lib")
        .join(arch.clang_target())
        .join("libc++_shared.so");
    fs::copy(&cpp, abi.join("libc++_shared.so"))
        .with_context(|| format!("copying {}", cpp.display()))?;
    Ok(signed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn read(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn app_metadata_matches_harmonyos_defaults() -> Result<()> {
        let root = tempfile::tempdir()?;
        let app = root.path().join("3D-Demo");
        let file = app.join("nsh.json");
        write_json(&file, json!({"build":"7"}))?;
        let cfg = Config::read(&app)?;
        assert_eq!(cfg.name, "3D-Demo");
        assert_eq!(cfg.id, "com.example.app_3d_demo");
        assert_eq!(cfg.build, 7);
        assert!(!cfg.rust());
        write_json(&file, json!({"id":"bad/filename"}))?;
        assert!(Config::read(&app).is_err());
        Ok(())
    }

    #[test]
    fn stage_project_regenerates_resources_and_keeps_signing() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let app = tmp.path();
        let out = app.join("project");
        let build = app.join("build");
        let raw = out.join("entry/src/main/resources/rawfile");
        let profile = out.join("build-profile.json5");
        let module = out.join("entry/src/main/module.json5");
        let ndk = Ndk {
            native: app.join("native"),
        };
        let arch = Arch::Arm64;
        let library = app.join(runner::LIBRARY);
        let cpp = ndk
            .native
            .join("llvm/lib")
            .join(arch.clang_target())
            .join("libc++_shared.so");
        save(&cpp, "cpp")?;
        save(&library, "runner")?;
        write_json(
            &app.join("nsh.json"),
            json!({"id":"com.example.counter","name":"Counter"}),
        )?;
        write_json(&build.join("app.json"), json!({"window":{"title":"Test"}}))?;
        write_json(&build.join("capabilities.json"), json!({"clipboard":true}))?;
        save(&build.join("bundle.js"), "mount(Counter)")?;
        save(&build.join("bundle.js.map"), "{}")?;
        save(&build.join("lazy.js"), "export default 42")?;
        save(&build.join("lazy.js.map"), "{}")?;
        save(&build.join("assets/fonts/a.ttf"), "font")?;
        let cfg = Config::read(app)?;
        let render = |args: &[&str], port| {
            let opts = Options::try_parse_from(args)?;
            generate(&out, &cfg, &build, port, &opts, &ndk, arch, &library)
        };

        save(&out.join("user.txt"), "keep")?;
        assert!(render(&["cli", "package"], None).is_err());
        assert_eq!(fs::read_to_string(out.join("user.txt"))?, "keep");
        fs::remove_file(out.join("user.txt"))?;
        assert!(!render(&["cli", "package", "--debug"], None)?);
        assert_eq!(
            read(&out.join("AppScope/app.json5"))["app"]["bundleName"],
            cfg.id
        );
        let launch = read(&raw.join("nsh-launch.json"));
        assert_eq!(launch["entry"], "bundle.js");
        assert_eq!(read(&raw.join("app.json"))["window"]["title"], "Test");
        assert_eq!(read(&raw.join("capabilities.json"))["clipboard"], true);
        assert!(read(&module)["module"]["requestPermissions"].is_null());
        assert!(raw.join("bundle.js.map").is_file());
        assert!(raw.join("lazy.js").is_file());
        assert!(raw.join("lazy.js.map").is_file());
        let ets = out.join("entry/src/main/ets");
        let host = fs::read_to_string(ets.join("pages/NativeHost.ets"))?;
        assert!(host.contains(r#"from "libnsh_platform_harmonyos_gpui.so""#));
        assert!(host.contains("native.gpuiConnect("));
        assert!(ets.join("features/NativeWebViews.ets").exists());
        assert!(ets.join("providers/HmsShareProvider.ets").exists());
        assert!(!ets.join("providers/HmsSpeechProvider.ets").exists());
        assert!(raw.join("assets/fonts/a.ttf").is_file());
        let libs = out.join("entry/libs/arm64-v8a");
        assert_eq!(fs::read_to_string(libs.join(runner::LIBRARY))?, "runner");
        assert_eq!(fs::read_to_string(libs.join("libc++_shared.so"))?, "cpp");

        let mut signed = read(&profile);
        signed["app"]["signingConfigs"] = json!([{"name":"local"}]);
        signed["app"]["products"][0]["signingConfig"] = json!("local");
        write_json(&profile, signed)?;
        fs::remove_dir_all(build.join("assets"))?;
        assert!(render(&["cli", "package"], None)?);
        assert_eq!(read(&profile)["app"]["signingConfigs"][0]["name"], "local");
        assert!(!raw.join("assets").exists());
        assert!(raw.join("bundle.js").is_file());
        assert!(!raw.join("bundle.js.map").exists());
        assert!(raw.join("lazy.js").is_file());
        assert!(!raw.join("lazy.js.map").exists());

        assert!(render(&["cli", "dev"], Some(8817))?);
        assert_eq!(
            read(&raw.join("nsh-launch.json"))["devUrl"],
            "ws://127.0.0.1:8817/ws"
        );
        assert!(!raw.join("bundle.js").exists());
        assert!(!raw.join("lazy.js").exists());
        assert!(!raw.join("capabilities.json").exists());
        assert_eq!(
            read(&module)["module"]["requestPermissions"][0]["name"],
            "ohos.permission.INTERNET"
        );
        Ok(())
    }

    #[test]
    fn media_permissions_and_hms_providers_follow_the_app() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let out = tmp.path();
        write_json(&out.join("nsh.json"), json!({"id":"com.example.speech"}))?;
        let mut config = Config::read(out)?;
        let caps = json!({"webview":{"media":["camera", "microphone"]}});
        let (web, _) = permissions(&config, Some(&caps), false);
        assert!(
            web.as_array()
                .unwrap()
                .iter()
                .any(|p| p["name"] == "ohos.permission.CAMERA")
        );
        config.speech = true;
        let (speech, reasons) = permissions(&config, Some(&json!({})), false);
        assert_eq!(speech.as_array().unwrap().len(), 1);
        assert_eq!(speech[0]["name"], "ohos.permission.MICROPHONE");
        assert_eq!(speech[0]["usedScene"]["abilities"][0], "EntryAbility");
        assert_eq!(
            speech[0]["reason"],
            format!("$string:{}", reasons["string"][0]["name"].as_str().unwrap())
        );
        let (both, _) = permissions(&config, Some(&caps), false);
        assert_eq!(both, web);
        let dir = out.join("entry/src/main/ets/providers");
        providers(out, Runtime::Harmonyos, true)?;
        assert!(dir.join("HmsSpeechProvider.ets").is_file());
        providers(out, Runtime::Openharmony, true)?;
        assert!(!dir.join("HmsSpeechProvider.ets").exists());
        let source = fs::read_to_string(dir.join("PlatformProviders.ets"))?;
        assert!(!source.contains("Hms"));
        assert!(source.contains("new UnsupportedSpeechProvider()"));
        Ok(())
    }
}
