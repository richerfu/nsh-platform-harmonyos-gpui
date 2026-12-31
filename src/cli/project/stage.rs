//! Stage abilities, package dependencies and provider registrations.
use super::save as write_file;
use super::*;
use crate::cli::{
    module_meta::{
        OhpmDep, PlatformProviders, is_safe_locale_qualifier, provider_ohpm_package,
        split_provider_specifier,
    },
    paths::join_all,
};
use std::{collections::BTreeSet, io};

fn json_text(value: &str) -> String {
    let quoted = serde_json::to_string(value).unwrap_or_default();
    quoted[1..quoted.len() - 1].to_owned()
}

pub(super) fn ability_declares_action(ability: &Map<String, Value>, target_action: &str) -> bool {
    ability
        .get("skills")
        .and_then(Value::as_array)
        .is_some_and(|skills| {
            skills.iter().any(|skill| {
                skill
                    .get("actions")
                    .and_then(Value::as_array)
                    .is_some_and(|actions| {
                        actions
                            .iter()
                            .any(|action| action.as_str() == Some(target_action))
                    })
            })
        })
}

fn sanitize_dep_dir(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn fnv1a_32(input: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for b in input.bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn copy_ohpm_dir(from: &Path, to: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(
            name.to_str(),
            Some(
                "oh_modules"
                    | "node_modules"
                    | "oh-package-lock.json5"
                    | "build"
                    | ".hvigor"
                    | ".git"
                    | ".nsh"
                    | "target"
            )
        ) {
            continue;
        }
        let path = entry.path();
        let target = to.join(&name);
        if path.is_dir() {
            copy_ohpm_dir(&path, &target)?;
        } else {
            fs::copy(&path, target)?;
        }
    }
    Ok(())
}

fn read_existing_har_module_name(
    manifest: &Path,
    display_path: &Path,
    pkg: &str,
) -> anyhow::Result<Option<String>> {
    match fs::read_to_string(manifest) {
        Ok(text) => {
            let value = json5::from_str::<Value>(&text).map_err(|err| {
                anyhow::anyhow!(
                    "harmonyos.dependencies.{pkg}: invalid JSON5 in {}: {err}",
                    display_path.display()
                )
            })?;
            let module = value
                .get("module")
                .and_then(Value::as_object)
                .with_context(|| {
                    format!(
                        "harmonyos.dependencies.{pkg}: {} is missing object `module`",
                        display_path.display()
                    )
                })?;
            let name = module
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .with_context(|| {
                    format!(
                        "harmonyos.dependencies.{pkg}: {} has missing or empty `module.name`",
                        display_path.display()
                    )
                })?;
            Ok(Some(name.to_owned()))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| {
            format!(
                "harmonyos.dependencies.{pkg}: reading {}",
                display_path.display()
            )
        }),
    }
}

/// Pre-validates local ohpm dependencies (existence, HAR JSON5 `module.json5`
/// syntax/name, and module name collisions) before removing any generated files.
fn validate_ohpm_dependencies(harmonyos: &HarmonyMeta) -> anyhow::Result<()> {
    let mut seen_module_names: BTreeMap<String, String> = BTreeMap::from([
        ("entry".to_owned(), "built-in module `entry`".to_owned()),
        (
            "nsh_harmonyos".to_owned(),
            "built-in module `nsh_harmonyos`".to_owned(),
        ),
    ]);
    for (pkg, dep) in &harmonyos.dependencies {
        let OhpmDep::LocalPath(src) = dep else {
            continue;
        };
        if !src.exists() {
            bail!(
                "harmonyos.dependencies.{pkg}: local package not found at {}",
                src.display()
            );
        }
        if src.is_file() {
            continue;
        }
        if !src.is_dir() {
            bail!(
                "harmonyos.dependencies.{pkg}: {} is neither a file nor a directory",
                src.display()
            );
        }
        let hash = fnv1a_32(pkg);
        let default_mod_name = format!("nshm_{hash:08x}");
        let src_manifest = join_all(src, ["src", "main", "module.json5"]);
        let mod_name = read_existing_har_module_name(&src_manifest, &src_manifest, pkg)?
            .unwrap_or(default_mod_name);
        if let Some(other) = seen_module_names.get(&mod_name) {
            bail!(
                "harmonyos.dependencies.{pkg}: HAR module name `{mod_name}` collides with {other} in build-profile.json5"
            );
        }
        seen_module_names.insert(mod_name, format!("harmonyos.dependencies.{pkg}"));
    }
    Ok(())
}

/// Ensures ohpm packages referenced in `harmonyos.provider` / `harmonyos.providers`
/// are declared in `harmonyos.dependencies` (SDK/ROM kits such as `@ohos.*`,
/// `@kit.*`, `@hms.*`, or `@vendor.*` do not require an `oh-package.json5` entry),
/// and rejects `@hms.*` provider specifiers when targeting OpenHarmony.
fn validate_platform_providers(harmonyos: &HarmonyMeta, runtime_os: Runtime) -> anyhow::Result<()> {
    for slot in module_meta::PROVIDER_SLOTS {
        let Some(spec) = harmonyos.providers.get(slot) else {
            continue;
        };
        let key_path = if slot == "all" {
            "harmonyos.provider".to_owned()
        } else {
            format!("harmonyos.providers.{slot}")
        };
        let (module_path, _) = split_provider_specifier(spec);
        if runtime_os == Runtime::Openharmony && module_path.starts_with("@hms.") {
            bail!(
                "{key_path}: HMS kit specifier `{spec}` cannot be used with `--runtime-os openharmony`"
            );
        }
        if let Some(pkg) = provider_ohpm_package(module_path)
            && !harmonyos.dependencies.contains_key(&pkg)
        {
            bail!(
                "{key_path}: package `{pkg}` (from `{spec}`) is not declared in `harmonyos.dependencies`"
            );
        }
    }
    Ok(())
}

fn ensure_har_module_files(
    dest_root: &Path,
    src_root: &Path,
    pkg: &str,
    default_name: &str,
) -> anyhow::Result<String> {
    let build_profile = dest_root.join("build-profile.json5");
    if !build_profile.exists() {
        write_file(
            &build_profile,
            b"{ \"apiType\": \"stageMode\", \"buildOption\": {}, \"targets\": [{ \"name\": \"default\" }] }\n",
        )?;
    }
    let hvigorfile = dest_root.join("hvigorfile.ts");
    if !hvigorfile.exists() {
        write_file(
            &hvigorfile,
            b"import { harTasks } from \"@ohos/hvigor-ohos-plugin\";\nexport default { system: harTasks, plugins: [] };\n",
        )?;
    }
    let module_json = join_all(dest_root, ["src", "main", "module.json5"]);
    let display_manifest = join_all(src_root, ["src", "main", "module.json5"]);
    if let Some(existing) = read_existing_har_module_name(&module_json, &display_manifest, pkg)? {
        return Ok(existing);
    }
    let content = format!(
        "{{ \"module\": {{ \"name\": \"{}\", \"type\": \"har\", \"deviceTypes\": [\"default\", \"tablet\", \"2in1\"] }} }}\n",
        json_text(default_name),
    );
    write_file(&module_json, content.as_bytes())?;
    Ok(default_name.to_owned())
}

/// A source HAR copied out of an OHPM workspace loses its sibling package
/// resolver. Bind its workspace references to the same packages as entry.
pub(super) fn resolve_har_workspace(
    out: &Path,
    modules: &[Value],
    dependencies: &Map<String, Value>,
) -> Result<()> {
    for module in modules {
        let path = out
            .join(
                module["srcPath"]
                    .as_str()
                    .context("missing local HAR path")?,
            )
            .join("oh-package.json5");
        if !path.is_file() {
            continue;
        }
        let text = fs::read_to_string(&path)?;
        if !text.contains("workspace:") {
            continue;
        }
        let mut package = json5::from_str::<Value>(&text)
            .with_context(|| format!("reading {}", path.display()))?;
        let mut changed = false;
        for section in ["dependencies", "devDependencies", "dynamicDependencies"] {
            let Some(deps) = package.get_mut(section).and_then(Value::as_object_mut) else {
                continue;
            };
            for (name, spec) in deps {
                if !spec.as_str().is_some_and(|s| s.starts_with("workspace:")) {
                    continue;
                }
                let resolved = dependencies.get(name).and_then(Value::as_str)
                    .with_context(|| format!("{} requires workspace package {name}. Declare it in harmonyos.dependencies",path.display()))?;
                *spec = Value::String(
                    if let Some(sibling) = resolved.strip_prefix("file:../nshm-deps/") {
                        format!("file:../{sibling}")
                    } else if let Some(entry) = resolved.strip_prefix("file:./") {
                        format!("file:../../entry/{entry}")
                    } else {
                        resolved.to_owned()
                    },
                );
                changed = true;
            }
        }
        if changed {
            write_json(&path, package)?;
        }
    }
    Ok(())
}

fn stage_ohpm_dependencies(
    out: &Path,
    harmonyos: &HarmonyMeta,
) -> anyhow::Result<(Map<String, Value>, Vec<Value>)> {
    let mut deps = Map::new();
    let mut extra_modules = Vec::new();
    let mut seen_module_names: BTreeMap<String, String> = BTreeMap::from([
        ("entry".to_owned(), "built-in module `entry`".to_owned()),
        (
            "nsh_harmonyos".to_owned(),
            "built-in module `nsh_harmonyos`".to_owned(),
        ),
    ]);
    for (pkg, dep) in &harmonyos.dependencies {
        let spec = match dep {
            OhpmDep::Version(version) => version.clone(),
            OhpmDep::LocalPath(src) => {
                if !src.exists() {
                    bail!(
                        "harmonyos.dependencies.{pkg}: local package not found at {}",
                        src.display()
                    );
                }
                // Stage outside `entry/` (at project root `nshm-deps/`, parallel to `nsh/`)
                // and register directory HARs as project modules in root `build-profile.json5`
                // so Hvigor compiles them under their declared package name with
                // `useNormalizedOHMUrl: true`.
                let hash = fnv1a_32(pkg);
                let folder = format!("{}-{hash:08x}", sanitize_dep_dir(pkg));
                let dest_root = join_all(out, ["nshm-deps", &folder]);
                if src.is_file() {
                    let file_name = src
                        .file_name()
                        .context("local ohpm package has no file name")?
                        .to_string_lossy()
                        .into_owned();
                    fs::create_dir_all(&dest_root)?;
                    fs::copy(src, dest_root.join(&file_name)).with_context(|| {
                        format!(
                            "copying harmonyos.dependencies.{pkg} from {}",
                            src.display()
                        )
                    })?;
                    format!("file:../nshm-deps/{folder}/{file_name}")
                } else if src.is_dir() {
                    copy_ohpm_dir(src, &dest_root).with_context(|| {
                        format!(
                            "copying harmonyos.dependencies.{pkg} from {}",
                            src.display()
                        )
                    })?;
                    let default_mod_name = format!("nshm_{hash:08x}");
                    let mod_name =
                        ensure_har_module_files(&dest_root, src, pkg, &default_mod_name)?;
                    if let Some(other) = seen_module_names.get(&mod_name) {
                        bail!(
                            "harmonyos.dependencies.{pkg}: HAR module name `{mod_name}` collides with {other} in build-profile.json5"
                        );
                    }
                    seen_module_names
                        .insert(mod_name.clone(), format!("harmonyos.dependencies.{pkg}"));
                    extra_modules
                        .push(json!({"name":mod_name,"srcPath":format!("./nshm-deps/{folder}")}));
                    format!("file:../nshm-deps/{folder}")
                } else {
                    bail!(
                        "harmonyos.dependencies.{pkg}: {} is neither a file nor a directory",
                        src.display()
                    );
                }
            }
        };
        deps.insert(pkg.clone(), Value::String(spec));
    }
    Ok((deps, extra_modules))
}

const MANAGED_MANIFEST: &str = ".nsh-managed.json";
const MANAGED_MANIFEST_VERSION: u32 = 1;

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct ManagedManifest {
    version: u32,
    ability_sources: BTreeSet<String>,
    ohpm_dependencies: BTreeSet<String>,
    localized_strings: BTreeSet<String>,
}

fn read_managed_manifest(out: &Path) -> ManagedManifest {
    let path = out.join(MANAGED_MANIFEST);
    fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<ManagedManifest>(&text).ok())
        .unwrap_or_default()
}

fn write_managed_manifest(out: &Path, manifest: &ManagedManifest) -> anyhow::Result<()> {
    let path = out.join(MANAGED_MANIFEST);
    if manifest.ability_sources.is_empty()
        && manifest.ohpm_dependencies.is_empty()
        && manifest.localized_strings.is_empty()
    {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).with_context(|| format!("removing {}", path.display())),
        }
        return Ok(());
    }
    let mut json =
        serde_json::to_string_pretty(manifest).context("serializing .nsh-managed.json")?;
    json.push('\n');
    write_file_atomic(&path, json.as_bytes())
}

fn is_safe_managed_ability_path(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') {
        return false;
    }
    if !rel.starts_with("ets/") || !rel.ends_with(".ets") {
        return false;
    }
    let path = Path::new(rel);
    if path.is_absolute()
        || path.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return false;
    }
    !matches!(
        rel,
        "ets/entryability/EntryAbility.ets"
            | "ets/entryabilitystage/EntryAbilityStage.ets"
            | "ets/pages/Index.ets"
    )
}

fn cleanup_stale_ability_sources(
    out: &Path,
    previous: &BTreeSet<String>,
    current: &BTreeSet<String>,
) -> anyhow::Result<()> {
    let entry_main = join_all(out, ["entry", "src", "main"]);
    let ets_root = entry_main.join("ets");
    for stale_rel in previous.difference(current) {
        if !is_safe_managed_ability_path(stale_rel) {
            continue;
        }
        let path = join_relative(&entry_main, stale_rel);
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_dir() => {
                fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err).with_context(|| format!("inspecting {}", path.display()));
            }
        }
        let mut dir = path.parent();
        while let Some(parent) = dir {
            if parent == ets_root || !parent.starts_with(&ets_root) {
                break;
            }
            if fs::remove_dir(parent).is_err() {
                break;
            }
            dir = parent.parent();
        }
    }
    Ok(())
}

fn cleanup_stale_localized_strings(
    out: &Path,
    previous: &BTreeSet<String>,
    current: &BTreeSet<String>,
) -> anyhow::Result<()> {
    let resources_root = join_all(out, ["entry", "src", "main", "resources"]);
    for stale_locale in previous.difference(current) {
        if !is_safe_locale_qualifier(stale_locale) {
            continue;
        }
        let path = join_all(
            &resources_root,
            [stale_locale.as_str(), "element", "string.json"],
        );
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_dir() => {
                fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err).with_context(|| format!("inspecting {}", path.display()));
            }
        }
        let mut dir = path.parent();
        while let Some(parent) = dir {
            if parent == resources_root || !parent.starts_with(&resources_root) {
                break;
            }
            if fs::remove_dir(parent).is_err() {
                break;
            }
            dir = parent.parent();
        }
    }
    Ok(())
}

fn is_safe_managed_ohpm_package(name: &str) -> bool {
    if name.is_empty()
        || matches!(name, "@nsh/harmonyos" | "libnsh_platform_harmonyos.so")
        || name.contains('\0')
        || name.contains('\\')
    {
        return false;
    }
    let valid_seg = |seg: &str| {
        !seg.is_empty()
            && seg != "."
            && seg != ".."
            && !seg.starts_with('.')
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if let Some(rest) = name.strip_prefix('@') {
        let Some((scope, pkg)) = rest.split_once('/') else {
            return false;
        };
        !pkg.contains('/') && valid_seg(scope) && valid_seg(pkg)
    } else {
        !name.contains('/') && valid_seg(name)
    }
}

fn remove_path_entry(path: &Path) -> anyhow::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
        }
        Ok(_) => {
            fs::remove_dir_all(path).with_context(|| format!("removing {}", path.display()))?;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| format!("inspecting {}", path.display()));
        }
    }
    Ok(())
}

fn target_points_to_nshm_deps(target: &Path) -> bool {
    target
        .components()
        .any(|c| matches!(c, std::path::Component::Normal(seg) if seg == "nshm-deps"))
}

fn cleanup_stale_entry_oh_modules(out: &Path, removed_deps: &BTreeSet<&str>) -> anyhow::Result<()> {
    let oh_modules = join_all(out, ["entry", "oh_modules"]);
    if !oh_modules.is_dir() {
        return Ok(());
    }
    for pkg in removed_deps {
        let mut path = oh_modules.clone();
        for seg in pkg.split('/') {
            path.push(seg);
        }
        remove_path_entry(&path)?;
        if pkg.starts_with('@')
            && let Some(scope_dir) = path.parent()
            && scope_dir != oh_modules
        {
            let _ = fs::remove_dir(scope_dir);
        }
    }
    // Also prune any dangling symlink in `entry/oh_modules` pointing into a
    // removed `nshm-deps/` directory (e.g. when upgrading from an older CLI
    // before `.nsh-managed.json` existed).
    let prune_if_dangling_nshm = |entry_path: &Path| -> anyhow::Result<bool> {
        let Ok(meta) = fs::symlink_metadata(entry_path) else {
            return Ok(false);
        };
        if !meta.file_type().is_symlink() || entry_path.exists() {
            return Ok(false);
        }
        let Ok(target) = fs::read_link(entry_path) else {
            return Ok(false);
        };
        if target_points_to_nshm_deps(&target) {
            fs::remove_file(entry_path)
                .with_context(|| format!("removing dangling link {}", entry_path.display()))?;
            return Ok(true);
        }
        Ok(false)
    };
    for entry in fs::read_dir(&oh_modules)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if name_str.starts_with('@') && !entry.file_type()?.is_symlink() && path.is_dir() {
            let mut pruned_any = false;
            for child in fs::read_dir(&path)? {
                let child = child?;
                if prune_if_dangling_nshm(&child.path())? {
                    pruned_any = true;
                }
            }
            if pruned_any {
                let _ = fs::remove_dir(&path);
            }
        } else {
            prune_if_dangling_nshm(&path)?;
        }
    }
    Ok(())
}

fn split_ohpm_lock_key(key: &str) -> Option<(&str, &str)> {
    let sep = if key.starts_with('@') {
        let slash = key.find('/')?;
        slash + 1 + key[slash + 1..].find('@')?
    } else {
        key.find('@')?
    };
    let name = &key[..sep];
    let spec = &key[sep + 1..];
    (!name.is_empty() && !spec.is_empty()).then_some((name, spec))
}

fn is_missing_nshm_deps_path(lock_dir: &Path, raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains("://") {
        return false;
    }
    let rel = trimmed.strip_prefix("file:").unwrap_or(trimmed);
    let normalized = rel.replace('\\', "/");
    let without_dot = normalized.strip_prefix("./").unwrap_or(&normalized);
    let is_nshm_dep = without_dot.starts_with("../nshm-deps/")
        || without_dot.starts_with("nshm-deps/")
        || without_dot.starts_with("entry/nshm-deps/");
    is_nshm_dep && !join_relative(lock_dir, rel).exists()
}

fn reconcile_ohpm_lockfile(lock_path: &Path, removed_deps: &BTreeSet<&str>) -> anyhow::Result<()> {
    if !lock_path.is_file() {
        return Ok(());
    }
    let text = match fs::read_to_string(lock_path) {
        Ok(text) => text,
        Err(_) => return Ok(()),
    };
    let Ok(mut root) = json5::from_str::<Value>(&text) else {
        return Ok(());
    };
    let Some(obj) = root.as_object_mut() else {
        return Ok(());
    };
    let lock_dir = lock_path.parent().unwrap_or_else(|| Path::new("."));
    let mut stale_packages = BTreeSet::new();
    if let Some(packages) = obj.get("packages").and_then(Value::as_object) {
        for (key, entry) in packages {
            let by_name = entry
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| removed_deps.contains(name));
            let by_key = split_ohpm_lock_key(key).is_some_and(|(name, spec)| {
                removed_deps.contains(name) || is_missing_nshm_deps_path(lock_dir, spec)
            });
            let by_resolved = entry
                .get("resolved")
                .and_then(Value::as_str)
                .is_some_and(|resolved| is_missing_nshm_deps_path(lock_dir, resolved));
            if by_name || by_key || by_resolved {
                stale_packages.insert(key.clone());
            }
        }
    }
    let mut stale_specifiers = BTreeSet::new();
    if let Some(specifiers) = obj.get("specifiers").and_then(Value::as_object) {
        for (key, value) in specifiers {
            let points_to_stale = value
                .as_str()
                .is_some_and(|target| stale_packages.contains(target));
            let by_key = split_ohpm_lock_key(key).is_some_and(|(name, spec)| {
                removed_deps.contains(name) || is_missing_nshm_deps_path(lock_dir, spec)
            });
            if points_to_stale || by_key {
                stale_specifiers.insert(key.clone());
            }
        }
    }
    if stale_packages.is_empty() && stale_specifiers.is_empty() {
        return Ok(());
    }
    if let Some(packages) = obj.get_mut("packages").and_then(Value::as_object_mut) {
        for key in &stale_packages {
            packages.remove(key);
        }
    }
    if let Some(specifiers) = obj.get_mut("specifiers").and_then(Value::as_object_mut) {
        for key in &stale_specifiers {
            specifiers.remove(key);
        }
    }
    let mut updated = serde_json::to_string_pretty(&root)
        .with_context(|| format!("serializing {}", lock_path.display()))?;
    updated.push('\n');
    write_file_atomic(lock_path, updated.as_bytes())
}

fn reconcile_ohpm_state(
    out: &Path,
    previous: &BTreeSet<String>,
    current: &BTreeSet<String>,
) -> anyhow::Result<()> {
    let removed_deps: BTreeSet<&str> = previous
        .difference(current)
        .map(String::as_str)
        .filter(|pkg| is_safe_managed_ohpm_package(pkg))
        .collect();
    cleanup_stale_entry_oh_modules(out, &removed_deps)?;
    reconcile_ohpm_lockfile(
        &join_all(out, ["entry", "oh-package-lock.json5"]),
        &removed_deps,
    )?;
    reconcile_ohpm_lockfile(&out.join("oh-package-lock.json5"), &removed_deps)?;
    Ok(())
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("json5.tmp.{}", std::process::id()));
    fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

fn format_provider_import(local_ident: &str, spec: &str) -> String {
    let (module_path, export_name) = split_provider_specifier(spec);
    let escaped = json_text(module_path);
    match export_name {
        Some(export) => format!("import {{ {export} as {local_ident} }} from \"{escaped}\";\n"),
        None => format!("import {local_ident} from \"{escaped}\";\n"),
    }
}

/// Renders `entry/src/main/ets/entryabilitystage/EntryAbilityStage.ets` when
/// any active (non-pruned) `harmonyos.provider` / `harmonyos.providers` slot is
/// configured or desktop system quit interception
/// (`AbilityStage.onPrepareTerminationAsync`) is enabled.
///
/// Running registration inside `AbilityStage.onCreate()` guarantees providers
/// are installed once per module load before `EntryAbility` or any custom
/// `harmonyos.abilities` / `extensionAbilities` run, while keeping external HAR
/// imports in `entry` (rather than `nsh`) so provider HARs can depend on
/// `@nsh/harmonyos` without creating an `ohpm` dependency cycle.
fn render_entry_ability_stage(providers: &PlatformProviders, system_quit: bool) -> Option<String> {
    let has_providers = !providers.service_slots_empty();
    if !has_providers && !system_quit {
        return None;
    }
    let ability_kit_imports = if system_quit {
        "AbilityConstant, AbilityStage"
    } else {
        "AbilityStage"
    };
    let mut imports = format!("import {{ {ability_kit_imports} }} from \"@kit.AbilityKit\";\n");
    if has_providers {
        imports.push_str(
            "import { registerPlatformProviders } from \"../providers/PlatformProviders\";\n",
        );
    }
    if system_quit {
        imports
            .push_str("import { onNativePrepareToTerminateAsync } from \"../pages/NativeHost\";\n");
    }
    let mut methods = Vec::new();
    if has_providers {
        let mut calls = String::new();
        let all_from_crate = providers.crate_slots.contains("all");
        let mut crate_slot_fields = String::new();
        let mut app_slot_fields = String::new();
        for (slot, class) in [
            ("share", "Share"),
            ("trash", "Trash"),
            ("speech", "Speech"),
            ("tray", "Tray"),
            ("push", "Push"),
        ] {
            if let Some(spec) = providers.get(slot) {
                let local_ident = format!("provider_{slot}");
                imports.push_str(&format_provider_import(&local_ident, spec));
                // Source HARs declare their own ArkTS interfaces. ArkTS requires
                // explicit conversion across these nominal type boundaries.
                imports.push_str(&format!(
                    "import {{ Nsh{class}Provider }} from \"../providers/PlatformProviderTypes\";\n"
                ));
                let line = format!("      {slot}: {local_ident} as Nsh{class}Provider,\n");
                if providers.crate_slots.contains(slot) {
                    crate_slot_fields.push_str(&line);
                } else {
                    app_slot_fields.push_str(&line);
                }
            }
        }
        if let Some(spec) = providers.all.as_deref() {
            imports.push_str(&format_provider_import("provider_all", spec));
            imports.push_str(
                "import { NshPlatformProviders } from \"../providers/PlatformProviderTypes\";\n",
            );
            if all_from_crate {
                calls.push_str(
                    "    registerPlatformProviders(provider_all as NshPlatformProviders);\n",
                );
            }
        }
        if !crate_slot_fields.is_empty() {
            calls.push_str(&format!(
                "    registerPlatformProviders({{\n{crate_slot_fields}    }});\n"
            ));
        }
        if providers.all.is_some() && !all_from_crate {
            calls
                .push_str("    registerPlatformProviders(provider_all as NshPlatformProviders);\n");
        }
        if !app_slot_fields.is_empty() {
            calls.push_str(&format!(
                "    registerPlatformProviders({{\n{app_slot_fields}    }});\n"
            ));
        }
        methods.push(format!("  onCreate(): void {{\n{calls}  }}"));
    }
    if system_quit {
        methods.push(
            "  onPrepareTerminationAsync(): Promise<AbilityConstant.PrepareTermination> {\n    const pending = onNativePrepareToTerminateAsync();\n    if (pending === null) {\n      return Promise.resolve(AbilityConstant.PrepareTermination.TERMINATE_IMMEDIATELY);\n    }\n    return pending.then((cancel: boolean) => cancel ? AbilityConstant.PrepareTermination.CANCEL : AbilityConstant.PrepareTermination.TERMINATE_IMMEDIATELY);\n  }"
                .to_owned(),
        );
    }
    Some(format!(
        "{imports}\nexport default class EntryAbilityStage extends AbilityStage {{\n{}\n}}\n",
        methods.join("\n\n")
    ))
}

pub(super) fn validate(h: &HarmonyMeta, runtime: Runtime) -> Result<()> {
    validate_ohpm_dependencies(h)?;
    validate_platform_providers(h, runtime)?;
    for (dest, src) in &h.ability_sources {
        ensure!(
            is_safe_managed_ability_path(dest)
                && !matches!(
                    dest.split('/').nth(1),
                    Some("pages" | "features" | "providers" | "core" | "desktop")
                ),
            "Reserved platform source {dest}"
        );
        ensure!(src.is_file(), "missing ability source {}", src.display());
    }
    Ok(())
}

pub(super) fn stage(
    out: &Path,
    h: &HarmonyMeta,
    module: &mut Value,
    system_quit: bool,
) -> Result<()> {
    let main = out.join("entry/src/main");
    let previous = read_managed_manifest(out);
    let mut localized = h.localized_strings.clone();
    for permission in &h.permissions {
        for (locale, value) in &permission.localized_reasons {
            localized
                .entry(locale.clone())
                .or_default()
                .entry(permission_reason_key(&permission.name))
                .or_insert_with(|| value.clone());
        }
    }
    let current = ManagedManifest {
        version: MANAGED_MANIFEST_VERSION,
        ability_sources: h.ability_sources.keys().cloned().collect(),
        localized_strings: localized.keys().cloned().collect(),
        ohpm_dependencies: h.dependencies.keys().cloned().collect(),
    };
    cleanup_stale_ability_sources(out, &previous.ability_sources, &current.ability_sources)?;
    cleanup_stale_localized_strings(out, &previous.localized_strings, &current.localized_strings)?;
    for (locale, strings) in localized {
        let items: Vec<_> = strings
            .into_iter()
            .map(|(name, value)| json!({"name":name,"value":value}))
            .collect();
        write_json(
            &main
                .join("resources")
                .join(locale)
                .join("element/string.json"),
            json!({"string":items}),
        )?;
    }
    for (dest, src) in &h.ability_sources {
        save(&join_relative(&main, dest), fs::read(src)?)?;
    }
    let abilities = module["abilities"].as_array_mut().unwrap();
    for custom in &h.abilities {
        let mut fields = custom.clone();
        for key in ["icon", "label", "startWindowIcon", "startWindowBackground"] {
            fields
                .entry(key.to_owned())
                .or_insert_with(|| abilities[0][key].clone());
        }
        abilities.push(Value::Object(fields));
    }
    if !h.extension_abilities.is_empty() {
        module["extensionAbilities"] = json!(h.extension_abilities);
    }
    let stage = main.join("ets/entryabilitystage/EntryAbilityStage.ets");
    if let Some(contents) = render_entry_ability_stage(&h.providers, system_quit) {
        module["srcEntry"] = json!("./ets/entryabilitystage/EntryAbilityStage.ets");
        save(&stage, contents)?;
    } else {
        clear_generated(&stage)?;
    }
    clear_generated(&out.join("nshm-deps"))?;
    let (deps, modules) = stage_ohpm_dependencies(out, h)?;
    if !deps.is_empty() {
        let package = out.join("entry/oh-package.json5");
        let mut pkg: Value = serde_json::from_slice(&fs::read(&package)?)?;
        pkg["dependencies"].as_object_mut().unwrap().extend(deps);
        resolve_har_workspace(
            out,
            &modules,
            pkg["dependencies"]
                .as_object()
                .context("missing entry dependencies")?,
        )?;
        write_json(&package, pkg)?;
        let entry = out.join("entry/build-profile.json5");
        let mut profile: Value = serde_json::from_slice(&fs::read(&entry)?)?;
        profile["buildOption"] = json!({"arkOptions":{"runtimeOnly":{"packages":h.dependencies.keys().collect::<Vec<_>>()}}});
        write_json(&entry, profile)?;
    }
    if !modules.is_empty() {
        let root = out.join("build-profile.json5");
        let mut profile: Value = serde_json::from_slice(&fs::read(&root)?)?;
        profile["modules"].as_array_mut().unwrap().extend(modules);
        write_json(&root, profile)?;
    }
    reconcile_ohpm_state(out, &previous.ohpm_dependencies, &current.ohpm_dependencies)?;
    write_managed_manifest(out, &current)
}

/// Resolve the split HARs together with their imports and constructor arguments.
/// Only Files and Statusbar back built-in services. Account and Updater are opt-in.
pub(super) fn entry_ability(h: &mut HarmonyMeta, runtime: Runtime, push: bool) -> Result<String> {
    const BASE_VERSION: &str = "1.0.0-beta.13";
    const HMS_VERSION: &str = "1.0.0-beta.12";
    let mut entry =
        include_str!("../../../template/entry/src/main/ets/entryability/EntryAbility.ets")
            .replace("FEATURE_PUSH", &push.to_string());
    let mut imports = String::new();
    let mut declarations = String::new();
    let (mut trash, mut tray) = ("undefined", "undefined");
    let mut plugins = String::new();
    for (slot, name, default_hms) in [
        ("files", "Files", h.providers.trash.is_none()),
        ("statusbar", "Statusbar", h.providers.tray.is_none()),
        ("account", "Account", false),
        ("updater", "Updater", false),
    ] {
        let base = format!("@ohos-rs/ability-plugin-{slot}");
        let hms = format!("{base}-hms");
        let ident = format!("ability{name}");
        let custom = h.providers.get(slot);
        ensure!(
            runtime == Runtime::Harmonyos || !h.dependencies.contains_key(&hms),
            "{hms} requires HarmonyOS"
        );
        if let Some(spec) = custom {
            imports.push_str(&format_provider_import(&ident, spec));
        } else {
            if runtime == Runtime::Harmonyos && default_hms {
                h.dependencies
                    .entry(hms.clone())
                    .or_insert_with(|| OhpmDep::Version(HMS_VERSION.into()));
            } else if !h.dependencies.contains_key(&hms) {
                continue;
            }
            imports.push_str(&format!("import {{ Hms{name}Provider }} from \"{hms}\";\n"));
            declarations.push_str(&format!("const {ident} = new Hms{name}Provider();\n"));
        }
        if slot == "files" {
            entry = entry.replace("new FilesPlugin()", "new FilesPlugin(abilityFiles)");
            trash = "abilityFiles as NshTrashProvider";
        } else {
            h.dependencies
                .entry(base.clone())
                .or_insert_with(|| OhpmDep::Version(BASE_VERSION.into()));
            imports.push_str(&format!("import {{ {name}Plugin }} from \"{base}\";\n"));
            plugins.push_str(&format!(
                "    new LazyPlugin(() => new {name}Plugin({ident})),\n"
            ));
            if slot == "statusbar" {
                tray = "abilityStatusbar as NshTrayProvider";
            }
        }
    }
    if trash != "undefined" || tray != "undefined" {
        imports.push_str(
            "import { setAbilityProviderDefaults } from \"../providers/PlatformProviders\";\nimport { NshTrashProvider, NshTrayProvider } from \"../providers/PlatformProviderTypes\";\n",
        );
        declarations.push_str(&format!("setAbilityProviderDefaults({trash}, {tray});\n"));
    }
    entry = entry.replace(
        "    new LazyPlugin(() => new WindowPlugin()),",
        &format!("{plugins}    new LazyPlugin(() => new WindowPlugin()),"),
    );
    entry = entry.replace(
        "export default class EntryAbility",
        &format!("{declarations}export default class EntryAbility"),
    );
    Ok(imports + &entry)
}
