//! Preserve the selected DevEco signing configuration across project regeneration.
use crate::cli::paths::join_all;
use anyhow::{Context as _, bail};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, io, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Signing {
    Unsigned,
    Profile,
    ConfigFile,
}

pub(super) fn preserve(out: &Path, profile: &mut Value) -> anyhow::Result<Signing> {
    let saved = read_preserved_signing(out, "default")?;
    if let Some(name) = saved.product_signing_config {
        profile["app"]["products"][0]["signingConfig"] = json!(name);
    }
    profile["app"]["signingConfigs"] = Value::Array(saved.signing_configs);
    Ok(if saved.uses_sign_config_file {
        Signing::ConfigFile
    } else if saved.signed {
        Signing::Profile
    } else {
        Signing::Unsigned
    })
}

/// Signing settings resolved from an existing `.sign/sign-config.json5` and
/// `build-profile.json5`.
#[derive(Debug, Clone, Default, PartialEq)]
struct PreservedSigning {
    signing_configs: Vec<Value>,
    product_signing_config: Option<String>,
    signed: bool,
    uses_sign_config_file: bool,
}

/// Reads signing config names from `<project_dir>/.sign/sign-config.json5`
/// (DevEco Studio 26.0.1+) without copying credentials into
/// `build-profile.json5`.
fn read_sign_config_file_names(
    project_dir: &Path,
    target_product: &str,
) -> anyhow::Result<BTreeSet<String>> {
    let sign_config_path = join_all(project_dir, [".sign", "sign-config.json5"]);
    let text = match fs::read_to_string(&sign_config_path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(err) => {
            return Err(err).with_context(|| format!("reading {}", sign_config_path.display()));
        }
    };
    let root = json5::from_str::<Value>(&text)
        .map_err(|_| anyhow::anyhow!("invalid JSON5 in {}", sign_config_path.display()))?;
    let root_obj = root.as_object().with_context(|| {
        format!(
            "{}: root value must be an object (preserving signing config for product `{target_product}`)",
            sign_config_path.display()
        )
    })?;

    let mut names = BTreeSet::new();
    if let Some(raw_configs) = root_obj.get("signingConfigs") {
        let list = raw_configs.as_array().with_context(|| {
            format!(
                "{}: key `signingConfigs` must be an array (product `{target_product}`)",
                sign_config_path.display()
            )
        })?;
        for (idx, item) in list.iter().enumerate() {
            let obj = item.as_object().with_context(|| {
                format!(
                    "{}: key `signingConfigs[{idx}]` must be an object (product `{target_product}`)",
                    sign_config_path.display()
                )
            })?;
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.trim() == *s)
                .with_context(|| {
                    format!(
                        "{}: key `signingConfigs[{idx}].name` must be a non-empty string without leading or trailing whitespace (product `{target_product}`)",
                        sign_config_path.display()
                    )
                })?;
            if !names.insert(name.to_owned()) {
                bail!(
                    "{}: duplicate signing config `{name}` in `signingConfigs` (product `{target_product}`)",
                    sign_config_path.display()
                );
            }
        }
    }

    Ok(names)
}

/// Reads `.sign/sign-config.json5` (DevEco Studio 26.0.1+) and
/// `build-profile.json5` to resolve `app.signingConfigs`, the target product's
/// `signingConfig` reference, and whether the target product is signed:
/// 1. First-time generation (`build-profile.json5` missing) or single-product
///    upgrade (`products.len() <= 1`) -> defaults product `signingConfig` to
///    `"default"` (matching DevEco Studio's template) unless only non-default
///    configs are defined.
/// 2. Valid existing profile -> preserves `app.signingConfigs` from
///    `build-profile.json5` only (never copying `.sign/sign-config.json5`
///    entries), preserves an intentionally omitted `signingConfig` on
///    `target_product` in multi-product profiles (`products.len() > 1`), and
///    resolves `target_product`'s `signingConfig` across both sources.
/// 3. Unparseable files, schema violations, duplicate names, or dangling
///    signing references -> returns an error naming the file, key, and product
///    so existing files stay intact.
fn read_preserved_signing(
    project_dir: &Path,
    target_product: &str,
) -> anyhow::Result<PreservedSigning> {
    let sign_file_names = read_sign_config_file_names(project_dir, target_product)?;
    let profile_path = project_dir.join("build-profile.json5");

    let mut signing_configs = Vec::new();
    let mut profile_names = BTreeSet::new();
    let mut product_signing_config = None;
    let mut preserve_omitted_product_signing = false;

    let profile_text = match fs::read_to_string(&profile_path) {
        Ok(text) => Some(text),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => {
            return Err(err).with_context(|| format!("reading {}", profile_path.display()));
        }
    };

    if let Some(text) = profile_text {
        let root = json5::from_str::<Value>(&text)
            .map_err(|_| anyhow::anyhow!("invalid JSON5 in {}", profile_path.display()))?;
        let root_obj = root.as_object().with_context(|| {
            format!(
                "{}: root value must be an object (preserving signing config for product `{target_product}`)",
                profile_path.display()
            )
        })?;
        if let Some(app_val) = root_obj.get("app") {
            let app = app_val.as_object().with_context(|| {
                format!(
                    "{}: key `app` must be an object (product `{target_product}`)",
                    profile_path.display()
                )
            })?;

            if let Some(raw_configs) = app.get("signingConfigs") {
                let list = raw_configs.as_array().with_context(|| {
                    format!(
                        "{}: key `app.signingConfigs` must be an array (product `{target_product}`)",
                        profile_path.display()
                    )
                })?;
                for (idx, item) in list.iter().enumerate() {
                    let obj = item.as_object().with_context(|| {
                        format!(
                            "{}: key `app.signingConfigs[{idx}]` must be an object (product `{target_product}`)",
                            profile_path.display()
                        )
                    })?;
                    let name = obj
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty() && s.trim() == *s)
                        .with_context(|| {
                            format!(
                                "{}: key `app.signingConfigs[{idx}].name` must be a non-empty string without leading or trailing whitespace (product `{target_product}`)",
                                profile_path.display()
                            )
                        })?;
                    if !profile_names.insert(name.to_owned()) {
                        bail!(
                            "{}: duplicate signing config `{name}` in `app.signingConfigs` (product `{target_product}`)",
                            profile_path.display()
                        );
                    }
                    signing_configs.push(item.clone());
                }
            }

            let has_config =
                |name: &str| sign_file_names.contains(name) || profile_names.contains(name);
            let any_configs = !sign_file_names.is_empty() || !profile_names.is_empty();

            if let Some(raw_products) = app.get("products") {
                let products = raw_products.as_array().with_context(|| {
                    format!(
                        "{}: key `app.products` must be an array (product `{target_product}`)",
                        profile_path.display()
                    )
                })?;
                for (idx, item) in products.iter().enumerate() {
                    let obj = item.as_object().with_context(|| {
                        format!(
                            "{}: key `app.products[{idx}]` must be an object (product `{target_product}`)",
                            profile_path.display()
                        )
                    })?;
                    if obj.get("name").and_then(Value::as_str) != Some(target_product) {
                        continue;
                    }
                    if let Some(raw_ref) = obj.get("signingConfig") {
                        let name = raw_ref
                            .as_str()
                            .filter(|s| !s.is_empty() && s.trim() == *s)
                            .with_context(|| {
                                format!(
                                    "{}: key `app.products[name=\"{target_product}\"].signingConfig` must be a non-empty string without leading or trailing whitespace",
                                    profile_path.display()
                                )
                            })?;
                        if has_config(name) || (name == "default" && !any_configs) {
                            product_signing_config = Some(name.to_owned());
                        } else {
                            bail!(
                                "{}: product `{target_product}` references `app.products[name=\"{target_product}\"].signingConfig` = `{name}`, which is not defined in `app.signingConfigs` or `.sign/sign-config.json5`",
                                profile_path.display()
                            );
                        }
                    } else if products.len() > 1 {
                        preserve_omitted_product_signing = true;
                    }
                    break;
                }
            }
        }
    }

    let any_configs = !sign_file_names.is_empty() || !profile_names.is_empty();
    if product_signing_config.is_none()
        && !preserve_omitted_product_signing
        && (sign_file_names.contains("default") || !any_configs)
    {
        product_signing_config = Some("default".to_owned());
    }

    let signed = product_signing_config
        .as_deref()
        .is_some_and(|name| sign_file_names.contains(name) || profile_names.contains(name));
    let uses_sign_config_file = product_signing_config
        .as_deref()
        .is_some_and(|name| sign_file_names.contains(name));

    Ok(PreservedSigning {
        signing_configs,
        product_signing_config,
        signed,
        uses_sign_config_file,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separate_config_takes_precedence_and_stays_out_of_the_profile() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::create_dir(root.join(".sign"))?;
        let file = root.join(".sign/sign-config.json5");
        let config = r#"{signingConfigs: [{name: 'local', material: {value: 'external-only'}}, {name:'default'}]}"#;
        fs::write(&file, config)?;
        let mut profile = json!({"app":{"products":[{"name":"default"}]}});
        assert_eq!(preserve(root, &mut profile)?, Signing::ConfigFile);
        assert_eq!(profile["app"]["products"][0]["signingConfig"], "default");
        assert_eq!(profile["app"]["signingConfigs"], json!([]));
        let old = root.join("build-profile.json5");
        fs::write(
            &old,
            r#"{app:{signingConfigs:[{name:'local'}],products:[{name:'default',signingConfig:'local'}]}}"#,
        )?;
        assert_eq!(preserve(root, &mut profile)?, Signing::ConfigFile);
        assert_eq!(profile["app"]["products"][0]["signingConfig"], "local");
        assert_eq!(profile["app"]["signingConfigs"], json!([{"name":"local"}]));
        assert!(!profile.to_string().contains("external-only"));
        assert_eq!(fs::read_to_string(file)?, config);
        Ok(())
    }

    #[test]
    fn invalid_or_ambiguous_signing_never_rewrites_the_original() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::create_dir(root.join(".sign"))?;
        let file = root.join(".sign/sign-config.json5");
        let old = root.join("build-profile.json5");
        let missing = r#"{app:{products:[{name:'default',signingConfig:'missing'}]}}"#;
        fs::write(&old, missing)?;
        let mut profile = json!({"app":{"products":[{"name":"default"}]}});
        for config in [
            "{",
            "{signingConfigs: {}}",
            "{signingConfigs:[{name:'x'},{name:'x'}]}",
            "{signingConfigs:[{name:' x'}]}",
            "{signingConfigs:[{name:'default'}]}",
        ] {
            fs::write(&file, config)?;
            assert!(preserve(root, &mut profile).is_err());
            assert_eq!(fs::read_to_string(&file)?, config);
            assert_eq!(fs::read_to_string(&old)?, missing);
        }
        fs::write(
            &old,
            "{app:{products:[{name:'default'},{name:'other',signingConfig:'default'}]}}",
        )?;
        assert_eq!(preserve(root, &mut profile)?, Signing::Unsigned);
        assert!(profile["app"]["products"][0].get("signingConfig").is_none());
        Ok(())
    }
}
