//! Generate a cdylib for the app and locate Cargo's actual output, including
//! builds with a custom CARGO_TARGET_DIR.

use crate::cli::{
    Action, Options,
    module_meta::ModuleMeta,
    nshm,
    paths::join_all,
    project::Config,
    sdk::{ApiLevel, Arch, Ndk},
};
use anyhow::{Context as _, Result, bail, ensure};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::Stdio,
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

const CAP_PRIMITIVES_LINUX_FS_MOD: [&str; 5] = ["src", "rustix", "linux", "fs", "mod.rs"];
const CAP_PRIMITIVES_OHOS_MARKER: &str = "target_env = \"ohos\"";
const CAP_PRIMITIVES_LINUX_GUARD: &str =
    "#[cfg(all(target_os = \"linux\", not(target_env = \"ohos\")))]";
const CAP_PRIMITIVES_ANDROID_OHOS_GUARD: &str =
    "#[cfg(any(target_os = \"android\", target_env = \"ohos\"))]";

/// Returns true when the resolved `cap-primitives` source still compiles
/// Linux `openat2` paths on OHOS (`cap-std/cap-std#435`), where HarmonyOS's
/// app seccomp filter kills the process with `SIGSYS` on `openat2`.
pub(crate) fn cap_primitives_needs_ohos_patch(dir: &Path) -> bool {
    let mod_path = join_all(dir, CAP_PRIMITIVES_LINUX_FS_MOD);
    match fs::read_to_string(&mod_path) {
        Ok(src) => !src.contains(CAP_PRIMITIVES_OHOS_MARKER),
        Err(err) => {
            eprintln!(
                "warning: could not inspect {} for HarmonyOS seccomp (`cap-std#435`): {err}",
                mod_path.display()
            );
            false
        }
    }
}

/// Applies the upstream `cap-std/cap-std#435` OHOS guard to
/// `cap-primitives/src/rustix/linux/fs/mod.rs`.
fn patch_cap_primitives_linux_fs_mod(src: &str) -> anyhow::Result<String> {
    if src.contains(CAP_PRIMITIVES_OHOS_MARKER) {
        return Ok(src.to_owned());
    }
    let mut out = String::with_capacity(src.len() + 512);
    let mut prev_was_cfg = false;
    let mut patched_open_mod = false;
    let mut patched_open_use = false;

    for raw_line in src.lines() {
        let trimmed = raw_line.trim();
        let indent_len = raw_line.len() - raw_line.trim_start().len();
        let indent = &raw_line[..indent_len];

        if trimmed == "#[cfg(target_os = \"linux\")]" {
            out.push_str(indent);
            out.push_str(CAP_PRIMITIVES_LINUX_GUARD);
            out.push('\n');
            prev_was_cfg = true;
            continue;
        }
        if trimmed == "#[cfg(target_os = \"android\")]" {
            out.push_str(indent);
            out.push_str(CAP_PRIMITIVES_ANDROID_OHOS_GUARD);
            out.push('\n');
            prev_was_cfg = true;
            continue;
        }
        if trimmed == "mod open_impl;" {
            if !prev_was_cfg {
                out.push_str(indent);
                out.push_str(CAP_PRIMITIVES_LINUX_GUARD);
                out.push('\n');
            }
            out.push_str(raw_line);
            out.push('\n');
            patched_open_mod = true;
            prev_was_cfg = false;
            continue;
        }
        if trimmed == "pub(crate) use open_impl::open_impl;" {
            if !prev_was_cfg {
                out.push_str(indent);
                out.push_str(CAP_PRIMITIVES_LINUX_GUARD);
                out.push('\n');
            }
            out.push_str(raw_line);
            out.push('\n');
            out.push_str(indent);
            out.push_str(CAP_PRIMITIVES_ANDROID_OHOS_GUARD);
            out.push('\n');
            out.push_str(indent);
            out.push_str("pub(crate) use crate::fs::manually::open as open_impl;\n");
            patched_open_use = true;
            prev_was_cfg = false;
            continue;
        }
        out.push_str(raw_line);
        out.push('\n');
        prev_was_cfg = trimmed.starts_with("#[cfg(");
    }

    let required = [
        "mod canonicalize_impl;",
        "mod file_metadata;",
        "mod open_entry_impl;",
        "mod open_impl;",
        "mod stat_impl;",
        "pub(crate) use crate::fs::manually::canonicalize as canonicalize_impl;",
        "pub(crate) use crate::fs::manually::open as open_impl;",
        "pub(crate) use crate::fs::manually::open_entry as open_entry_impl;",
        "pub(crate) use crate::fs::manually::stat as stat_impl;",
        "pub(crate) use open_impl::open_beneath;",
    ];
    if !patched_open_mod
        || !patched_open_use
        || !out.contains(CAP_PRIMITIVES_LINUX_GUARD)
        || !out.contains(CAP_PRIMITIVES_ANDROID_OHOS_GUARD)
        || !required.iter().all(|needle| out.contains(needle))
    {
        bail!(
            "cap-primitives/src/rustix/linux/fs/mod.rs has an unexpected layout and could not be \
             patched automatically for HarmonyOS seccomp (`cap-std#435`); add an explicit \
             `[patch.crates-io]` override for `cap-primitives`"
        );
    }
    Ok(out)
}

fn copy_crate_tree(from: &Path, to: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(
            name.to_str(),
            Some(".cargo-ok" | "Cargo.toml.orig" | "target" | ".git")
        ) {
            continue;
        }
        let src_path = entry.path();
        let dst_path = to.join(&name);
        if src_path.is_dir() {
            copy_crate_tree(&src_path, &dst_path)?;
        } else {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

/// Copies `cap-primitives` into `retarget_root/cap-primitives` with the OHOS
/// `openat2` seccomp guard applied when needed, returning `None` once upstream
/// `cap-primitives` already ships `cap-std#435`.
fn stage_ohos_cap_primitives(
    retarget_root: &Path,
    src_dir: &Path,
) -> anyhow::Result<Option<PathBuf>> {
    let mod_src_path = join_all(src_dir, CAP_PRIMITIVES_LINUX_FS_MOD);
    let mod_src = match fs::read_to_string(&mod_src_path) {
        Ok(src) => src,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("reading {}", mod_src_path.display()));
        }
    };
    if mod_src.contains(CAP_PRIMITIVES_OHOS_MARKER) {
        return Ok(None);
    }
    let patched = patch_cap_primitives_linux_fs_mod(&mod_src)?;
    let canonical_src = fs::canonicalize(src_dir).unwrap_or_else(|_| src_dir.to_path_buf());
    let dest = retarget_root.join("cap-primitives");
    let marker_path = dest.join(".nsh-source-dir");
    let dest_mod_path = join_all(&dest, CAP_PRIMITIVES_LINUX_FS_MOD);

    // Avoid rewriting identical staged files so Cargo incremental builds stay warm.
    let already_staged = fs::read_to_string(&marker_path)
        .ok()
        .is_some_and(|recorded| Path::new(recorded.trim()) == canonical_src)
        && fs::read_to_string(&dest_mod_path)
            .ok()
            .is_some_and(|existing| existing == patched);
    if already_staged {
        return Ok(Some(dest));
    }

    if dest.exists() {
        fs::remove_dir_all(&dest).with_context(|| format!("clearing stale {}", dest.display()))?;
    }
    copy_crate_tree(&canonical_src, &dest).with_context(|| {
        format!(
            "staging OHOS-patched cap-primitives from {}",
            canonical_src.display()
        )
    })?;
    fs::write(&dest_mod_path, patched)
        .with_context(|| format!("writing patched {}", dest_mod_path.display()))?;
    fs::write(&marker_path, canonical_src.to_string_lossy().as_bytes())
        .with_context(|| format!("writing {}", marker_path.display()))?;
    Ok(Some(dest))
}

fn set_patch(doc: &mut toml::Table, name: &str, path: &Path) -> Result<()> {
    let patch = doc
        .entry("patch")
        .or_insert_with(|| toml::Value::Table(Default::default()))
        .as_table_mut()
        .context("invalid patch table")?
        .entry("crates-io")
        .or_insert_with(|| toml::Value::Table(Default::default()))
        .as_table_mut()
        .context("invalid crates-io patches")?;
    let mut entry = toml::Table::new();
    entry.insert(
        "path".into(),
        path.to_str().context("non-UTF8 dependency path")?.into(),
    );
    patch.entry(name).or_insert(entry.into());
    Ok(())
}

// Backend globals and service registrations must be shared with the app.
fn check_single_backend_in_lock(lock_path: &Path) -> Result<()> {
    let lock: toml::Table = toml::from_str(&fs::read_to_string(lock_path)?)?;
    for name in ["nsh-platform-harmonyos-gpui", "nsh-extra"] {
        let copies = lock["package"]
            .as_array()
            .context("invalid Cargo.lock")?
            .iter()
            .filter(|pkg| pkg["name"].as_str() == Some(name))
            .count();
        ensure!(
            copies <= 1,
            "runner resolved {copies} copies of `{name}` in {}. Align versions and sources to share backend registrations.",
            lock_path.display()
        );
    }
    Ok(())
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
    config: &mut Config,
    opts: &Options,
) -> Result<()> {
    let rust = config.rust();
    let explicit = env::var_os("NSH_HARMONYOS_GPUI_SOURCE").map(PathBuf::from);
    let source = backend_source(explicit.as_deref(), Path::new(env!("CARGO_MANIFEST_DIR")))?;
    let mut features = if rust {
        vec!["svg", "net"]
    } else {
        vec!["backend"]
    };
    if rust {
        for feature in ["shader", "websocket", "updater"] {
            if config.has_feature(feature) && !features.contains(&feature) {
                features.push(feature);
            }
        }
        if config.has_updater() && !features.contains(&"updater") {
            features.push("updater");
        }
    }
    if opts.api == ApiLevel::Api23 {
        features.push("api-23");
    }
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

[profile.dev.package.quickjs-jit-sys]
opt-level = 3

[profile.dev.package.taffy]
opt-level = 3

[profile.release]
opt-level = 3
lto = "fat"
codegen-units = 1
strip = "debuginfo"

[build-dependencies]
napi-build-ohos = "=1.2.0"

[dependencies]
napi-derive-ohos = "=1.2.0"
napi-ohos = "=1.2.0"
openharmony-ability = "=1.0.0-beta.11"
openharmony-ability-derive = "=1.0.0-beta.7"
log = "0.4"
backend = {{ package = "nsh-platform-harmonyos-gpui", {}, features = {features:?} }}
"#,
        backend_dependency(source.as_deref())?
    );
    let (sets, root) = if rust {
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
        ("rust_app::ui_sets()".to_owned(), "Some(rust_app::root)")
    } else {
        let linked = nshm::resolve_tsx_crates(app, arch.triple())?;
        let mut registries = vec!["nsh_base::registry()".to_owned()];
        manifest.push_str("nsh-base = { version = \"0.11\", default-features = false }\n");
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
        (format!("vec![{}]", registries.join(", ")), "None")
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

    // Resolve the application's graph first, without activating an independent
    // crates.io copy of nsh-extra through the backend.
    let meta = ModuleMeta::of_manifest(&file, arch.triple())?;
    let mut doc: toml::Table = toml::from_str(&manifest)?;
    if let Some(path) = &meta.extra_local_dir {
        set_patch(&mut doc, "nsh-extra", path)?;
    }
    if let Some(path) = &meta.cap_primitives_dir
        && let Some(staged) = stage_ohos_cap_primitives(&dir.join("ohos-patches"), path)?
    {
        set_patch(&mut doc, "cap-primitives", &staged)?;
    }
    let f = &meta.crate_features;
    let list = doc["dependencies"]["backend"]["features"]
        .as_array_mut()
        .unwrap();
    for (name, enabled) in [
        ("speech", meta.speech_enabled),
        ("location", meta.location_enabled),
        ("camera", meta.camera_enabled),
        ("photos", meta.photos_enabled),
        ("share", meta.share_enabled),
        ("push", meta.push_enabled),
        ("gpu", f.gpu || config.has_feature("gpu")),
        ("shader", f.shader),
        ("websocket", f.websocket),
        ("updater", f.updater),
        ("editor", f.editor),
        ("rich-editor", f.rich_editor),
        ("plot", f.plot),
        ("term", f.term),
        ("highlight", f.highlight),
        ("math", f.math),
        ("emoji-picker", f.emoji_picker),
    ] {
        if enabled && !list.iter().any(|item| item.as_str() == Some(name)) {
            list.push(name.into());
        }
    }
    fs::write(&file, toml::to_string(&doc)?)?;
    let resolved = ModuleMeta::of_manifest(&file, arch.triple())?;
    check_single_backend_in_lock(&dir.join("Cargo.lock"))?;
    resolved.apply(&mut config.harmonyos)?;
    config.speech = resolved.speech_enabled;
    config.push = resolved.push_enabled;
    config.location = resolved.location_enabled;
    config.camera = resolved.camera_enabled;
    config.photos = resolved.photos_enabled;
    Ok(())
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
    fn patches_cap_primitives_for_ohos_seccomp_and_keeps_version_pinned() {
        const UNPATCHED_MOD: &str = r#"#[cfg(target_os = "linux")]
mod canonicalize_impl;
#[cfg(target_os = "linux")]
mod file_metadata;
mod file_path;
#[cfg(target_os = "linux")]
mod open_entry_impl;
mod open_impl;
mod procfs;
mod set_permissions_impl;
mod set_times_impl;
#[cfg(target_os = "linux")]
mod stat_impl;

#[cfg(target_os = "android")]
pub(crate) use crate::fs::manually::canonicalize as canonicalize_impl;
#[cfg(target_os = "android")]
pub(crate) use crate::fs::manually::open_entry as open_entry_impl;
#[cfg(target_os = "android")]
pub(crate) use crate::fs::manually::stat as stat_impl;
pub(crate) use crate::fs::via_parent::set_times_nofollow as set_times_nofollow_impl;
#[cfg(target_os = "linux")]
pub(crate) use canonicalize_impl::canonicalize_impl;
pub(crate) use file_path::file_path;
#[cfg(target_os = "linux")]
pub(crate) use open_entry_impl::open_entry_impl;
#[cfg(target_os = "linux")]
pub(crate) use open_impl::open_beneath;
pub(crate) use open_impl::open_impl;
pub(crate) use set_permissions_impl::set_permissions_impl;
pub(crate) use set_times_impl::set_times_impl;
#[cfg(target_os = "linux")]
pub(crate) use stat_impl::stat_impl;
"#;

        let patched = patch_cap_primitives_linux_fs_mod(UNPATCHED_MOD).unwrap();
        assert!(patched.contains(&format!(
            "{CAP_PRIMITIVES_LINUX_GUARD}\nmod canonicalize_impl;"
        )));
        assert!(patched.contains(&format!("{CAP_PRIMITIVES_LINUX_GUARD}\nmod file_metadata;")));
        assert!(patched.contains(&format!(
            "{CAP_PRIMITIVES_LINUX_GUARD}\nmod open_entry_impl;"
        )));
        assert!(patched.contains(&format!("{CAP_PRIMITIVES_LINUX_GUARD}\nmod open_impl;")));
        assert!(patched.contains(&format!("{CAP_PRIMITIVES_LINUX_GUARD}\nmod stat_impl;")));
        assert!(patched.contains(&format!(
            "{CAP_PRIMITIVES_LINUX_GUARD}\npub(crate) use open_impl::open_beneath;"
        )));
        assert!(patched.contains(&format!(
            "{CAP_PRIMITIVES_LINUX_GUARD}\npub(crate) use open_impl::open_impl;"
        )));
        assert!(patched.contains(&format!(
            "{CAP_PRIMITIVES_ANDROID_OHOS_GUARD}\npub(crate) use crate::fs::manually::open as open_impl;"
        )));
        assert!(patched.contains(&format!(
            "{CAP_PRIMITIVES_ANDROID_OHOS_GUARD}\npub(crate) use crate::fs::manually::canonicalize as canonicalize_impl;"
        )));
        assert!(patched.contains(&format!(
            "{CAP_PRIMITIVES_ANDROID_OHOS_GUARD}\npub(crate) use crate::fs::manually::open_entry as open_entry_impl;"
        )));
        assert!(patched.contains(&format!(
            "{CAP_PRIMITIVES_ANDROID_OHOS_GUARD}\npub(crate) use crate::fs::manually::stat as stat_impl;"
        )));
        assert!(!patched.contains("#[cfg(target_os = \"linux\")]"));
        assert!(!patched.contains("#[cfg(target_os = \"android\")]"));
        assert_eq!(
            patch_cap_primitives_linux_fs_mod(&patched).unwrap(),
            patched
        );

        let root = std::env::temp_dir().join(format!(
            "nsh-hm-cap-primitives-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cap_src = root.join("cap-primitives-4.0.3");
        let cap_mod = join_all(&cap_src, CAP_PRIMITIVES_LINUX_FS_MOD);
        fs::create_dir_all(cap_mod.parent().unwrap()).unwrap();
        fs::write(
            cap_src.join("Cargo.toml"),
            "[package]\nname = \"cap-primitives\"\nversion = \"4.0.3\"\n",
        )
        .unwrap();
        fs::write(&cap_mod, UNPATCHED_MOD).unwrap();
        fs::write(cap_src.join(".cargo-ok"), r#"{"v":1}"#).unwrap();

        assert!(cap_primitives_needs_ohos_patch(&cap_src));

        let staged = stage_ohos_cap_primitives(&root.join("runner"), &cap_src)
            .unwrap()
            .unwrap();
        assert!(!cap_primitives_needs_ohos_patch(&staged));
        assert_eq!(fs::read_to_string(cap_mod).unwrap(), UNPATCHED_MOD);
        assert_eq!(
            stage_ohos_cap_primitives(&root.join("runner"), &cap_src).unwrap(),
            Some(staged.clone())
        );
        assert!(stage_ohos_cap_primitives(&root, &staged).unwrap().is_none());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn rejects_split_backend_registries() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("Cargo.lock");
        for name in ["nsh-extra", "nsh-platform-harmonyos-gpui"] {
            let package = format!("[[package]]\nname='{name}'\nversion='0.11.0'\n");
            fs::write(&path, &package)?;
            check_single_backend_in_lock(&path)?;
            fs::write(&path, package.repeat(2))?;
            assert!(check_single_backend_in_lock(&path).is_err());
        }
        Ok(())
    }
}
