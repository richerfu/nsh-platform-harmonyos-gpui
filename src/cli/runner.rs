//! Generate a cdylib for the app and locate Cargo's actual output, including
//! builds with a custom CARGO_TARGET_DIR.

use crate::cli::{
    Action, Options, nshm,
    sdk::{ApiLevel, Arch, Ndk},
};
use anyhow::{Context as _, Result, ensure};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(crate) const LIBRARY: &str = "libnsh_platform_harmonyos_gpui.so";

pub(crate) fn package_name(manifest: &str) -> Option<String> {
    let manifest: toml::Table = toml::from_str(manifest).ok()?;
    Some(manifest.get("package")?.get("name")?.as_str()?.to_owned())
}

pub(crate) fn toml_string(s: &str) -> String {
    toml::Value::String(s.to_owned()).to_string()
}

fn quoted_path(path: &Path) -> Result<String> {
    Ok(toml_string(
        path.to_str()
            .context("Cargo dependency paths must be UTF-8")?,
    ))
}

fn needs_speech(metadata: &serde_json::Value) -> bool {
    metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|package| package["name"] == "nsh-extra")
        .any(|package| {
            metadata["resolve"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|node| {
                    node["id"] == package["id"]
                        && node["features"]
                            .as_array()
                            .is_some_and(|f| f.iter().any(|f| f == "speech"))
                })
        })
}

// Resolve the app's own features before enabling the matching platform backend.
fn speech_enabled(dir: &Path, arch: Arch) -> Result<bool> {
    let output = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(dir)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--filter-platform",
            arch.triple(),
        ])
        .output()
        .context("resolving the runner's Cargo features")?;
    ensure!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(needs_speech(&serde_json::from_slice(&output.stdout)?))
}

fn backend_source(explicit: Option<&Path>, manifest: &Path) -> Result<Option<PathBuf>> {
    let source = explicit.unwrap_or(manifest);
    let valid = source.join("src/lib.rs").is_file() && source.join("Cargo.toml").is_file();
    if explicit.is_some() {
        ensure!(
            valid,
            "NSH_HARMONYOS_GPUI_SOURCE must point to a platform checkout"
        );
    } else if !valid || source.join(".cargo-ok").exists() {
        return Ok(None);
    }
    Ok(Some(source.canonicalize()?))
}

fn backend_dependency(source: Option<&Path>) -> Result<String> {
    match source {
        Some(dir) => Ok(format!("path = {}", quoted_path(dir)?)),
        None => Ok(format!("version = \"={}\"", env!("CARGO_PKG_VERSION"))),
    }
}

pub(crate) fn write(
    dir: &Path,
    app: &Path,
    arch: Arch,
    rust: bool,
    opts: &Options,
) -> Result<bool> {
    let explicit = env::var_os("NSH_HARMONYOS_GPUI_SOURCE").map(PathBuf::from);
    let source = backend_source(explicit.as_deref(), Path::new(env!("CARGO_MANIFEST_DIR")))?;
    let mut features = if rust {
        vec!["svg", "net"]
    } else {
        vec!["backend"]
    };
    if opts.api == ApiLevel::Api26 {
        features.push("api-26");
    }
    if opts.native_vsync {
        features.push("native-vsync");
    }
    if matches!(opts.action, Action::Dev | Action::Test) {
        features.push("dev");
    }
    let mut manifest = format!(
        r#"[package]
name = "nsh-harmonyos-gpui-runner"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]
resolver = "3"

[lib]
name = "nsh_platform_harmonyos_gpui"
path = "lib.rs"
crate-type = ["cdylib"]

[profile.dev]
debug = 0

[profile.release]
strip = "debuginfo"

[build-dependencies]
napi-build-ohos = "=1.2.0"

[dependencies]
napi-derive-ohos = "=1.2.0"
napi-ohos = "=1.2.0"
openharmony-ability = "=1.0.0-beta.8"
openharmony-ability-derive = "=1.0.0-beta.7"
log = "0.4"
backend = {{ package = "nsh-platform-harmonyos-gpui", {}, features = {features:?} }}
"#,
        backend_dependency(source.as_deref())?
    );
    let (sets, root, has_modules) = if rust {
        let generated = [".nsh/rust-describe/rust-app", ".nsh/rust/rust-app"]
            .into_iter()
            .map(|dir| app.join(dir))
            .find(|dir| dir.join("Cargo.toml").is_file())
            .context("nsh build produced no rust-app crate")?;
        let name = package_name(&fs::read_to_string(generated.join("Cargo.toml"))?)
            .context("Missing package name in rust-app/Cargo.toml")?;
        manifest.push_str(&format!(
            "rust_app = {{ package = {}, path = {} }}\n",
            toml_string(&name),
            quoted_path(&generated)?
        ));
        // NSH may have pinned local crate overrides in the generated workspace.
        let workspace = generated.parent().unwrap().join("Cargo.toml");
        let doc: toml::Table = toml::from_str(&fs::read_to_string(workspace)?)?;
        if let Some(patch) = doc.get("patch") {
            let table: toml::Table = [("patch".to_string(), patch.clone())].into_iter().collect();
            manifest.push_str(&toml::to_string(&table)?);
        }
        (
            "rust_app::ui_sets()".to_owned(),
            "Some(rust_app::root)",
            true,
        )
    } else {
        let linked = nshm::resolve_tsx_crates(app, arch.triple())?;
        let mut registries = vec!["nsh_base::registry()".to_owned()];
        manifest.push_str("nsh-base = { version = \"0.10\", default-features = false }\n");
        for (index, krate) in linked.crates.iter().enumerate() {
            let alias = format!("app_{index}");
            manifest.push_str(&krate.dependency_line(&alias));
            registries.push(format!("{alias}::registry()"));
        }
        let mut patches = BTreeMap::<_, String>::new();
        for entry in linked.patches {
            patches
                .entry(entry.table.header())
                .or_default()
                .push_str(&format!(
                    "{} = {{ path = {} }}\n",
                    toml_string(&entry.package),
                    quoted_path(&entry.path)?
                ));
        }
        for (header, entries) in patches {
            manifest.push_str(&format!("\n{header}\n{entries}"));
        }
        (
            format!("vec![{}]", registries.join(", ")),
            "None",
            !linked.crates.is_empty(),
        )
    };
    let code = include_str!("../../template/runner/lib.rs")
        .replace("{{REGISTRIES}}", &sets)
        .replace("{{ROOT}}", root);
    fs::create_dir_all(dir)?;
    let file = dir.join("Cargo.toml");
    fs::write(&file, &manifest)?;
    fs::write(dir.join("lib.rs"), code)?;
    fs::write(
        dir.join("build.rs"),
        include_str!("../../template/runner/build.rs"),
    )?;
    // Seed GPUI and the Ability plugin versions on first use. Subsequent
    // builds use the runner's own Cargo.lock, including app dependencies.
    if let Some(source) = source
        && !dir.join("Cargo.lock").exists()
        && source.join("Cargo.lock").is_file()
    {
        fs::copy(source.join("Cargo.lock"), dir.join("Cargo.lock"))?;
    }
    let speech = has_modules && speech_enabled(dir, arch)?;
    if speech {
        let mut doc: toml::Table = toml::from_str(&manifest)?;
        doc["dependencies"]["backend"]["features"]
            .as_array_mut()
            .unwrap()
            .push("speech".into());
        fs::write(file, toml::to_string(&doc)?)?;
    }
    Ok(speech)
}

pub(crate) fn build(
    dir: &Path,
    ndk: &Ndk,
    arch: Arch,
    release: bool,
    verbose: bool,
) -> Result<PathBuf> {
    let mut cargo = ndk.cargo(arch);
    cargo.current_dir(dir).args([
        "build",
        "--target",
        arch.triple(),
        "--message-format=json-render-diagnostics",
    ]);
    if release {
        cargo.arg("--release");
    }
    if verbose {
        cargo.arg("--verbose");
    }
    let mut process = cargo
        .stdout(Stdio::piped())
        .spawn()
        .context("running cargo build")?;
    let mut library = None;
    for line in BufReader::new(process.stdout.take().unwrap()).lines() {
        let line = line?;
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if msg["reason"] == "compiler-artifact"
            && msg["target"]["name"] == "nsh_platform_harmonyos_gpui"
            && let Some(files) = msg["filenames"].as_array()
            && let Some(file) = files
                .iter()
                .filter_map(|f| f.as_str())
                .map(PathBuf::from)
                .find(|f| f.file_name().is_some_and(|name| name == LIBRARY))
        {
            library = Some(file);
        }
    }
    ensure!(
        process.wait()?.success(),
        "Cargo failed to build the {} runner",
        arch.abi()
    );
    library.context("Cargo built no GPUI shared library")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prebuilt_runners_use_the_matching_version_unless_a_checkout_is_selected() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        assert_eq!(backend_source(None, dir)?, None);
        assert!(backend_source(Some(dir), dir).is_err());
        assert_eq!(
            backend_dependency(None)?,
            concat!("version = \"=", env!("CARGO_PKG_VERSION"), "\"")
        );
        fs::create_dir(dir.join("src"))?;
        fs::write(dir.join("src/lib.rs"), "")?;
        fs::write(dir.join("Cargo.toml"), "")?;
        let checkout = Some(dir.canonicalize()?);
        assert_eq!(backend_source(None, dir)?, checkout);
        fs::write(dir.join(".cargo-ok"), "")?;
        assert_eq!(backend_source(None, dir)?, None);
        assert_eq!(backend_source(Some(dir), dir)?, checkout);
        Ok(())
    }

    #[test]
    fn speech_feature_must_be_resolved_on_nsh_extra() {
        let mut metadata = json!({
            "packages": [{"name":"nsh-extra","id":"extra"}, {"name":"other","id":"other"}],
            "resolve": {"nodes":[{"id":"extra","features":[]},{"id":"other","features":["speech"]}]}
        });
        assert!(!needs_speech(&metadata));
        metadata["resolve"]["nodes"][0]["features"] = json!(["speech"]);
        assert!(needs_speech(&metadata));
    }
}
