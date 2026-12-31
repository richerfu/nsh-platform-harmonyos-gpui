//! Write the Stage application around the generated native runner.

mod signing;
mod stage;
use crate::cli::{
    Options, Runtime, clear_generated,
    paths::join_relative,
    runner,
    sdk::{self, Arch, Ndk},
};
use anyhow::{Context as _, Result, bail, ensure};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::Deserialize;
use serde_json::{Map, Value, json};
pub(crate) use signing::Signing;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const LAYERED_IMAGE_JSON: &str = "{\n  \"layered-image\": {\n    \"background\": \"$media:app_icon_background\",\n    \"foreground\": \"$media:app_icon_foreground\"\n  }\n}\n";

const LINK_PATH_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}')
    .add(b'^')
    .add(b'|')
    .add(b'\\')
    .add(b'[')
    .add(b']');

const MAX_LINK_FEATURES: usize = 150;

#[derive(Debug, Clone, PartialEq, Eq)]
enum IconBackground {
    Image(PathBuf),
    Color([u8; 4]),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AppIcon {
    Single(PathBuf),
    Layered {
        foreground: PathBuf,
        background: IconBackground,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Themed<T> {
    Both(T),
    Each { light: T, dark: T },
}

impl<T> Themed<T> {
    fn light(&self) -> &T {
        match self {
            Self::Both(v) => v,
            Self::Each { light, .. } => light,
        }
    }

    fn dark(&self) -> &T {
        match self {
            Self::Both(v) => v,
            Self::Each { dark, .. } => dark,
        }
    }

    fn dark_if_separate(&self) -> Option<&T> {
        match self {
            Self::Both(_) => None,
            Self::Each { dark, .. } => Some(dark),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct LaunchScreen {
    background: Option<Themed<[u8; 4]>>,
    image: Option<Themed<PathBuf>>,
}

use super::module_meta::{
    self, HarmonyMeta, Permission as HarmonyPermission, UsedScene as HarmonyUsedScene,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdaterPackagesInput {
    roots: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdaterInput {
    github: Option<String>,
    url: Option<String>,
    #[serde(default)]
    channels: BTreeMap<String, String>,
    public_key: Option<String>,
    packages: Option<UpdaterPackagesInput>,
}

pub(crate) struct Config {
    pub(crate) id: String,
    name: String,
    version: String,
    build: u32,
    root: Option<String>,
    appearance: Option<String>,
    icon: Option<AppIcon>,
    launch_screen: Option<LaunchScreen>,
    schemes: Vec<String>,
    links: Vec<nsh_core::url_scheme::WebLink>,
    file_types: Vec<nsh_core::file_type::FileType>,
    features: Vec<String>,
    updater_json: Option<Vec<u8>>,
    capabilities: Value,
    pub(crate) harmonyos: HarmonyMeta,
    pub(crate) push: bool,
    pub(crate) camera: bool,
    pub(crate) location: bool,
    pub(crate) photos: bool,
    pub(crate) speech: bool,
}

impl Config {
    pub(crate) fn read(app: &Path) -> Result<Self> {
        let manifest_path = app.join("nsh.json");
        let mut manifest: Value = serde_json::from_slice(
            &fs::read(&manifest_path).context("Cannot read nsh.json in the app directory")?,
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

        let id = manifest["id"]
            .as_str()
            .context("Invalid nsh.json id")?
            .to_owned();
        let name = manifest["name"]
            .as_str()
            .context("Invalid nsh.json name")?
            .to_owned();
        let version = manifest["version"].as_str().unwrap_or("1.0.0").to_owned();
        let build = match &manifest["build"] {
            Value::Null => 1,
            Value::Number(n) => n
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .context("Invalid build number in nsh.json")?,
            _ => bail!("Invalid build number in nsh.json"),
        };
        ensure!(
            id.split('.').count() >= 2
                && id.split('.').all(|part| !part.is_empty()
                    && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')),
            "nsh.json id must be a HarmonyOS bundle name"
        );
        ensure!(
            !name.trim().is_empty() && build > 0,
            "Invalid app name or build number"
        );

        let root = manifest
            .get("root")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let appearance = match manifest.get("appearance").and_then(Value::as_str) {
            Some(mode @ ("light" | "dark" | "system")) => Some(mode.to_owned()),
            Some(other) => bail!("Invalid appearance `{other}` in nsh.json"),
            None => None,
        };
        let capabilities = manifest.get("capabilities").cloned().unwrap_or(Value::Null);
        let icon = parse_app_icon(app, manifest.get("icon"))?;
        let launch_screen = parse_launch_screen(app, &manifest)?;
        let app_links = nsh_core::url_scheme::AppLinks::from_json(&manifest);
        let schemes = app_links.schemes().to_vec();
        let links = app_links.web().to_vec();
        let file_types = match manifest.get("fileTypes") {
            Some(raw) if !raw.is_null() => {
                let (parsed, ignored) = nsh_core::file_type::parse_file_types(raw);
                for warning in ignored {
                    eprintln!("warning: {warning}");
                }
                parsed
            }
            _ => Vec::new(),
        };
        let features = match manifest.get("features") {
            Some(Value::Array(items)) => items
                .iter()
                .enumerate()
                .map(|(idx, item)| {
                    item.as_str().map(str::to_owned).with_context(|| {
                        format!(
                            "{}: `features[{idx}]` must be a string",
                            manifest_path.display()
                        )
                    })
                })
                .collect::<Result<Vec<String>>>()?,
            Some(Value::Null) | None => Vec::new(),
            Some(_) => bail!(
                "{}: `features` must be an array of strings",
                manifest_path.display()
            ),
        };
        let updater_json = build_updater_config_bytes(&manifest, &id, &name, &version, build)?;
        let harmonyos = HarmonyMeta::from_app_json(app, &manifest)?;

        Ok(Self {
            id,
            name,
            version,
            build,
            root,
            appearance,
            icon,
            launch_screen,
            schemes,
            links,
            file_types,
            features,
            updater_json,
            capabilities,
            harmonyos,
            speech: false,
            push: false,
            camera: false,
            location: false,
            photos: false,
        })
    }

    pub(crate) fn rust(&self) -> bool {
        self.root.is_some()
    }

    pub(crate) fn has_feature(&self, name: &str) -> bool {
        self.features.iter().any(|f| f == name)
    }

    pub(crate) fn has_updater(&self) -> bool {
        self.updater_json.is_some()
    }
}

fn build_updater_config_bytes(
    json: &Value,
    id: &str,
    name: &str,
    version: &str,
    build: u32,
) -> Result<Option<Vec<u8>>> {
    let Some(raw) = json.get("updater").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let parsed: UpdaterInput = serde_json::from_value(raw.clone()).context("nsh.json updater")?;
    let mut runtime = nsh_updater::Config::default();
    runtime.id = id.to_owned();
    runtime.version = version.to_owned();
    runtime.name = Some(name.to_owned());
    runtime.github = parsed.github;
    runtime.url = parsed.url;
    runtime.channels = parsed.channels;
    runtime.public_key = parsed.public_key;
    runtime.build = Some(u64::from(build));
    runtime.packages = parsed.packages.map(|pkgs| {
        let mut out = nsh_updater::Packages::default();
        out.roots = pkgs.roots.iter().map(|r| r.trim().to_owned()).collect();
        out
    });
    runtime.validate().context("nsh.json")?;
    Ok(Some(serde_json::to_vec(&runtime)?))
}

fn parse_hex_rgba(raw: &str) -> Option<[u8; 4]> {
    let hex = raw.trim().strip_prefix('#')?;
    if !hex.is_ascii() {
        return None;
    }
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some([r, g, b, 255])
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some([r, g, b, a])
        }
        _ => None,
    }
}

fn format_harmony_color(rgba: [u8; 4]) -> String {
    let [r, g, b, a] = rgba;
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        // HarmonyOS color.json uses #AARRGGBB for 8-digit hex colors.
        format!("#{a:02x}{r:02x}{g:02x}{b:02x}")
    }
}

fn png_path(app: &Path, raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = join_relative(app, trimmed);
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"))
        .then_some(path)
}

fn parse_themed_value<T>(
    value: &Value,
    field: &str,
    nsh_json: &Path,
    mut parse_one: impl FnMut(&str, &str) -> Result<T>,
) -> Result<Themed<T>> {
    if let Some(s) = value.as_str() {
        return Ok(Themed::Both(parse_one(s, field)?));
    }
    let obj = value.as_object().with_context(|| {
        format!(
            "{}: `{field}` must be a string or `{{ light, dark }}` object",
            nsh_json.display()
        )
    })?;
    for key in obj.keys() {
        if !matches!(key.as_str(), "light" | "dark") {
            bail!(
                "{}: `{field}` only accepts `light` and `dark`, got `{key}`",
                nsh_json.display()
            );
        }
    }
    let light_raw = obj
        .get("light")
        .and_then(Value::as_str)
        .with_context(|| format!("{}: `{field}.light` must be a string", nsh_json.display()))?;
    let dark_raw = obj
        .get("dark")
        .and_then(Value::as_str)
        .with_context(|| format!("{}: `{field}.dark` must be a string", nsh_json.display()))?;
    Ok(Themed::Each {
        light: parse_one(light_raw, &format!("{field}.light"))?,
        dark: parse_one(dark_raw, &format!("{field}.dark"))?,
    })
}

fn parse_launch_screen(app: &Path, json: &Value) -> Result<Option<LaunchScreen>> {
    let Some(raw) = json
        .pointer("/harmonyos/launchScreen")
        .filter(|v| !v.is_null())
    else {
        return Ok(None);
    };
    let nsh_json = app.join("nsh.json");
    let obj = raw.as_object().with_context(|| {
        format!(
            "{}: `harmonyos.launchScreen` must be an object",
            nsh_json.display()
        )
    })?;
    for key in obj.keys() {
        if !matches!(key.as_str(), "background" | "image") {
            bail!(
                "{}: unknown key `harmonyos.launchScreen.{key}` (expected `background` or `image`)",
                nsh_json.display()
            );
        }
    }
    let background = match obj.get("background").filter(|v| !v.is_null()) {
        Some(val) => Some(parse_themed_value(
            val,
            "harmonyos.launchScreen.background",
            &nsh_json,
            |raw_hex, field| {
                parse_hex_rgba(raw_hex).with_context(|| {
                    format!(
                        "{}: `{field}` (`{raw_hex}`) must be `#RRGGBB` or `#RRGGBBAA`",
                        nsh_json.display()
                    )
                })
            },
        )?),
        None => None,
    };
    let image = match obj.get("image").filter(|v| !v.is_null()) {
        Some(val) => Some(parse_themed_value(
            val,
            "harmonyos.launchScreen.image",
            &nsh_json,
            |raw_path, field| {
                png_path(app, raw_path).with_context(|| {
                    format!(
                        "{}: `{field}` (`{raw_path}`) must be a `.png` file",
                        nsh_json.display()
                    )
                })
            },
        )?),
        None => None,
    };
    if background.is_none() && image.is_none() {
        return Ok(None);
    }
    Ok(Some(LaunchScreen { background, image }))
}

fn parse_app_icon(app: &Path, raw: Option<&Value>) -> Result<Option<AppIcon>> {
    let Some(raw) = raw.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    if let Some(path_str) = raw.as_str() {
        let trimmed = path_str.trim();
        return Ok((!trimmed.is_empty()).then(|| AppIcon::Single(join_relative(app, trimmed))));
    }
    let Some(map) = raw.as_object() else {
        return Ok(None);
    };
    let Some(entry) = map
        .get("harmonyos")
        .or_else(|| map.get("default"))
        .filter(|v| !v.is_null())
    else {
        return Ok(None);
    };
    if let Some(path_str) = entry.as_str() {
        let trimmed = path_str.trim();
        return Ok((!trimmed.is_empty()).then(|| AppIcon::Single(join_relative(app, trimmed))));
    }
    let nsh_json = app.join("nsh.json");
    let obj = entry.as_object().with_context(|| {
        format!(
            "{}: `icon.harmonyos` must be an icon path or `{{ foreground, background }}` object",
            nsh_json.display()
        )
    })?;
    let fg_raw = obj
        .get("foreground")
        .and_then(Value::as_str)
        .with_context(|| {
            format!(
                "{}: `icon.harmonyos.foreground` must be a `.png` path string",
                nsh_json.display()
            )
        })?;
    let foreground = png_path(app, fg_raw).with_context(|| {
        format!(
            "{}: `icon.harmonyos.foreground` (`{fg_raw}`) must be a `.png` file",
            nsh_json.display()
        )
    })?;
    let bg_raw = obj
        .get("background")
        .and_then(Value::as_str)
        .with_context(|| {
            format!(
                "{}: `icon.harmonyos.background` must be a `.png` path or `#RRGGBB` color",
                nsh_json.display()
            )
        })?;
    let background = if bg_raw.trim_start().starts_with('#') {
        let rgba = parse_hex_rgba(bg_raw).with_context(|| {
            format!(
                "{}: `icon.harmonyos.background` (`{bg_raw}`) must be `#RRGGBB` or `#RRGGBBAA`",
                nsh_json.display()
            )
        })?;
        IconBackground::Color(rgba)
    } else {
        let bg_path = png_path(app, bg_raw).with_context(|| {
            format!(
                "{}: `icon.harmonyos.background` (`{bg_raw}`) must be a `.png` file or `#RRGGBB` color",
                nsh_json.display()
            )
        })?;
        IconBackground::Image(bg_path)
    };
    Ok(Some(AppIcon::Layered {
        foreground,
        background,
    }))
}

fn encode_png(img: &image::RgbaImage) -> Result<Vec<u8>> {
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png)
        .context("encoding generated HarmonyOS icon PNG")?;
    Ok(buf.into_inner())
}

fn opaque_corner_dimensions(png_bytes: &[u8]) -> Option<(u32, u32)> {
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)]
        .into_iter()
        .all(|(x, y)| img.get_pixel(x, y).0[3] == 255)
        .then_some((w, h))
}

fn resize_premultiplied(source: &image::RgbaImage, width: u32, height: u32) -> image::RgbaImage {
    let mut premultiplied = image::DynamicImage::ImageRgba8(source.clone()).into_rgba32f();
    for pixel in premultiplied.pixels_mut() {
        let a = pixel[3];
        pixel[0] *= a;
        pixel[1] *= a;
        pixel[2] *= a;
    }
    let resized = image::imageops::resize(
        &premultiplied,
        width,
        height,
        image::imageops::FilterType::Lanczos3,
    );
    let mut out = image::RgbaImage::new(width, height);
    for (src, dst) in resized.pixels().zip(out.pixels_mut()) {
        let a = src[3].clamp(0.0, 1.0);
        let channel = |c: f32| {
            let v = if a > 0.0 { c / a } else { 0.0 };
            (v.clamp(0.0, 1.0) * 255.0).round() as u8
        };
        *dst = image::Rgba([
            channel(src[0]),
            channel(src[1]),
            channel(src[2]),
            (a * 255.0).round() as u8,
        ]);
    }
    out
}

struct StagedIcon {
    app_icon_ref: &'static str,
    files: Vec<(String, Vec<u8>)>,
}

fn stage_app_icon(icon: Option<&AppIcon>) -> Result<StagedIcon> {
    let Some(icon) = icon else {
        return Ok(StagedIcon {
            app_icon_ref: "$media:app_icon",
            files: vec![(
                "app_icon.svg".to_owned(),
                include_bytes!("../../template/app_icon.svg").to_vec(),
            )],
        });
    };
    match icon {
        AppIcon::Single(path) => {
            let extension = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            ensure!(
                matches!(extension.as_str(), "svg" | "png" | "jpg" | "webp"),
                "Unsupported icon format"
            );
            let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
            if extension == "png"
                && let Some((w, h)) = opaque_corner_dimensions(&bytes)
            {
                let transparent_fg = encode_png(&image::RgbaImage::new(w, h))?;
                return Ok(StagedIcon {
                    app_icon_ref: "$media:layered_image",
                    files: vec![
                        ("app_icon.png".to_owned(), bytes.clone()),
                        ("app_icon_background.png".to_owned(), bytes),
                        ("app_icon_foreground.png".to_owned(), transparent_fg),
                        (
                            "layered_image.json".to_owned(),
                            LAYERED_IMAGE_JSON.as_bytes().to_vec(),
                        ),
                    ],
                });
            }
            Ok(StagedIcon {
                app_icon_ref: "$media:app_icon",
                files: vec![(format!("app_icon.{extension}"), bytes)],
            })
        }
        AppIcon::Layered {
            foreground,
            background,
        } => {
            let fg_bytes = fs::read(foreground)
                .with_context(|| format!("reading foreground icon {}", foreground.display()))?;
            let fg_img = image::load_from_memory_with_format(&fg_bytes, image::ImageFormat::Png)
                .with_context(|| format!("decoding foreground icon {}", foreground.display()))?
                .into_rgba8();
            let (fw, fh) = fg_img.dimensions();
            ensure!(
                fw > 0 && fh > 0,
                "foreground icon {} has zero dimensions",
                foreground.display()
            );
            let (bg_bytes, mut flat) = match background {
                IconBackground::Image(bg_path) => {
                    let bytes = fs::read(bg_path).with_context(|| {
                        format!("reading background icon {}", bg_path.display())
                    })?;
                    let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
                        .with_context(|| format!("decoding background icon {}", bg_path.display()))?
                        .into_rgba8();
                    ensure!(
                        img.width() > 0 && img.height() > 0,
                        "background icon {} has zero dimensions",
                        bg_path.display()
                    );
                    (bytes, img)
                }
                IconBackground::Color(rgba) => {
                    let img = image::RgbaImage::from_pixel(fw, fh, image::Rgba(*rgba));
                    let bytes = encode_png(&img)?;
                    (bytes, img)
                }
            };
            if flat.dimensions() == (fw, fh) {
                image::imageops::overlay(&mut flat, &fg_img, 0, 0);
            } else {
                let resized = resize_premultiplied(&fg_img, flat.width(), flat.height());
                image::imageops::overlay(&mut flat, &resized, 0, 0);
            }
            let start_bytes = encode_png(&flat)?;
            Ok(StagedIcon {
                app_icon_ref: "$media:layered_image",
                files: vec![
                    ("app_icon.png".to_owned(), start_bytes),
                    ("app_icon_background.png".to_owned(), bg_bytes),
                    ("app_icon_foreground.png".to_owned(), fg_bytes),
                    (
                        "layered_image.json".to_owned(),
                        LAYERED_IMAGE_JSON.as_bytes().to_vec(),
                    ),
                ],
            })
        }
    }
}

struct StagedLaunchScreen {
    start_window_icon_ref: &'static str,
    base_background: String,
    dark_background: Option<String>,
    base_icon: Option<Vec<u8>>,
    dark_icon: Option<Vec<u8>>,
}

fn read_validated_png(path: &Path, label: &str) -> Result<Vec<u8>> {
    let bytes = fs::read(path).with_context(|| format!("reading {label} {}", path.display()))?;
    let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .with_context(|| format!("decoding {label} {} as PNG", path.display()))?;
    ensure!(
        img.width() > 0 && img.height() > 0,
        "{label} {} has zero dimensions",
        path.display()
    );
    Ok(bytes)
}

fn stage_launch_screen(
    screen: Option<&LaunchScreen>,
    appearance: Option<&str>,
) -> Result<StagedLaunchScreen> {
    let (light_bg, dark_bg) = match screen.and_then(|s| s.background.as_ref()) {
        Some(bg) => (
            format_harmony_color(*bg.light()),
            format_harmony_color(*bg.dark()),
        ),
        None => ("#ffffff".to_owned(), "#000000".to_owned()),
    };
    let (base_background, dark_background) = match appearance {
        Some("dark") => (dark_bg.clone(), Some(dark_bg)),
        Some("light") => (light_bg, None),
        _ => (light_bg, Some(dark_bg)),
    };

    let Some(img) = screen.and_then(|s| s.image.as_ref()) else {
        return Ok(StagedLaunchScreen {
            start_window_icon_ref: "$media:app_icon",
            base_background,
            dark_background,
            base_icon: None,
            dark_icon: None,
        });
    };

    let (base_icon, dark_icon) = match appearance {
        Some("dark") => (
            Some(read_validated_png(
                img.dark(),
                "harmonyos.launchScreen.image",
            )?),
            None,
        ),
        Some("light") => (
            Some(read_validated_png(
                img.light(),
                "harmonyos.launchScreen.image",
            )?),
            None,
        ),
        _ => {
            let light_bytes =
                read_validated_png(img.light(), "harmonyos.launchScreen.image.light")?;
            let dark_bytes = match img.dark_if_separate() {
                Some(dark_path) if dark_path != img.light() => Some(read_validated_png(
                    dark_path,
                    "harmonyos.launchScreen.image.dark",
                )?),
                _ => None,
            };
            (Some(light_bytes), dark_bytes)
        }
    };

    Ok(StagedLaunchScreen {
        start_window_icon_ref: "$media:start_window_icon",
        base_background,
        dark_background,
        base_icon,
        dark_icon,
    })
}

fn push_unique_value(list: &mut Vec<Value>, value: Value) {
    if !list.contains(&value) {
        list.push(value);
    }
}

fn push_unique_string(list: &mut Vec<String>, value: String) {
    if !list.contains(&value) {
        list.push(value);
    }
}

fn web_link_uris(link: &nsh_core::url_scheme::WebLink) -> Result<Vec<Value>> {
    let host = link.host();
    if host.starts_with("*.") {
        bail!(
            "nsh.json links: HarmonyOS App Linking does not support wildcard subdomain host `{host}`; list each explicit subdomain host instead"
        );
    }
    if link.paths().is_empty() || link.paths().iter().any(|p| p == "/*") {
        return Ok(vec![json!({
            "scheme": "https",
            "host": host,
        })]);
    }
    let mut uris = Vec::new();
    for path in link.paths() {
        if path == "/" {
            push_unique_value(
                &mut uris,
                json!({
                    "scheme": "https",
                    "host": host,
                    "pathRegex": "$",
                }),
            );
            continue;
        }
        let (field, raw_rel) = if let Some(prefix) = path.strip_suffix('*') {
            ("pathStartWith", prefix.strip_prefix('/').unwrap_or(prefix))
        } else {
            ("path", path.strip_prefix('/').unwrap_or(path))
        };
        let encoded = utf8_percent_encode(raw_rel, LINK_PATH_ENCODE_SET).to_string();
        push_unique_value(
            &mut uris,
            json!({
                "scheme": "https",
                "host": host,
                field: encoded,
            }),
        );
        if encoded != raw_rel {
            push_unique_value(
                &mut uris,
                json!({
                    "scheme": "https",
                    "host": host,
                    field: raw_rel,
                }),
            );
        }
    }
    Ok(uris)
}

fn preset_utd_for_extension(ext: &str) -> Option<&'static str> {
    match ext {
        "txt" | "log" | "ini" | "cfg" | "conf" => Some("general.plain-text"),
        "md" | "markdown" => Some("general.markdown"),
        "html" | "htm" => Some("general.html"),
        "xml" => Some("general.xml"),
        "json" => Some("general.json"),
        "yaml" | "yml" => Some("general.yaml"),
        "csv" => Some("general.comma-separated-values-text"),
        "tsv" => Some("general.tab-separated-values-text"),
        "css" => Some("general.css"),
        "js" | "mjs" | "cjs" => Some("general.java-script"),
        "ts" | "mts" | "cts" => Some("general.type-script"),
        "rtf" => Some("general.rtf"),
        "pdf" => Some("com.adobe.pdf"),
        "doc" => Some("com.microsoft.word.doc"),
        "docx" => Some("org.openxmlformats.wordprocessingml.document"),
        "xls" => Some("com.microsoft.excel.xls"),
        "xlsx" => Some("org.openxmlformats.spreadsheetml.sheet"),
        "ppt" => Some("com.microsoft.powerpoint.ppt"),
        "pptx" => Some("org.openxmlformats.presentationml.presentation"),
        "epub" => Some("org.idpf.epub-container"),
        "png" => Some("general.png"),
        "jpg" | "jpeg" | "jpe" => Some("general.jpeg"),
        "gif" => Some("general.gif"),
        "webp" => Some("org.webmproject.webp"),
        "bmp" => Some("com.microsoft.bmp"),
        "svg" => Some("general.svg"),
        "ico" => Some("com.microsoft.ico"),
        "tif" | "tiff" => Some("general.tiff"),
        "heic" => Some("general.heic"),
        "heif" => Some("general.heif"),
        "avif" => Some("general.avif"),
        "mp4" | "m4v" => Some("general.mpeg-4"),
        "mov" => Some("com.apple.quicktime-movie"),
        "avi" => Some("general.avi"),
        "mkv" => Some("org.matroska.mkv"),
        "webm" => Some("org.webmproject.webm"),
        "3gp" => Some("general.3gpp"),
        "mp3" => Some("general.mp3"),
        "wav" => Some("com.microsoft.waveform-audio"),
        "aac" => Some("general.aac"),
        "m4a" => Some("general.mpeg-4-audio"),
        "flac" => Some("general.flac"),
        "ogg" | "oga" => Some("general.ogg"),
        "opus" => Some("general.opus"),
        "zip" => Some("general.zip-archive"),
        "tar" => Some("general.tar-archive"),
        "gz" | "gzip" => Some("org.gnu.gnu-zip-archive"),
        "bz2" => Some("general.bz2-archive"),
        "7z" => Some("general.7z-archive"),
        "rar" => Some("general.rar-archive"),
        _ => None,
    }
}

fn preset_utd_for_mime(mime: &str) -> Option<&'static str> {
    match mime.to_ascii_lowercase().as_str() {
        "image/*" => Some("general.image"),
        "video/*" => Some("general.video"),
        "audio/*" => Some("general.audio"),
        "text/*" => Some("general.text"),
        "*/*" | "application/octet-stream" => Some("general.file"),
        "text/plain" => Some("general.plain-text"),
        "text/markdown" => Some("general.markdown"),
        "text/html" => Some("general.html"),
        "text/xml" | "application/xml" => Some("general.xml"),
        "application/json" | "text/json" => Some("general.json"),
        "text/csv" => Some("general.comma-separated-values-text"),
        "text/css" => Some("general.css"),
        "text/javascript" | "application/javascript" => Some("general.java-script"),
        "application/pdf" => Some("com.adobe.pdf"),
        "image/png" => Some("general.png"),
        "image/jpeg" => Some("general.jpeg"),
        "image/gif" => Some("general.gif"),
        "image/webp" => Some("org.webmproject.webp"),
        "image/bmp" => Some("com.microsoft.bmp"),
        "image/svg+xml" => Some("general.svg"),
        "image/tiff" => Some("general.tiff"),
        "image/heic" => Some("general.heic"),
        "image/heif" => Some("general.heif"),
        "video/mp4" => Some("general.mpeg-4"),
        "video/quicktime" => Some("com.apple.quicktime-movie"),
        "video/x-msvideo" => Some("general.avi"),
        "video/x-matroska" => Some("org.matroska.mkv"),
        "video/webm" => Some("org.webmproject.webm"),
        "audio/mpeg" => Some("general.mp3"),
        "audio/wav" | "audio/x-wav" => Some("com.microsoft.waveform-audio"),
        "audio/aac" => Some("general.aac"),
        "audio/mp4" => Some("general.mpeg-4-audio"),
        "audio/flac" => Some("general.flac"),
        "audio/ogg" => Some("general.ogg"),
        "application/zip" => Some("general.zip-archive"),
        "application/gzip" => Some("org.gnu.gnu-zip-archive"),
        "application/epub+zip" => Some("org.idpf.epub-container"),
        _ => None,
    }
}

fn resolve_utd_for_content_type(uti: &str) -> Option<String> {
    let lowered = uti.trim().to_ascii_lowercase();
    let mapped = match lowered.as_str() {
        "public.plain-text" => Some("general.plain-text"),
        "public.text" | "public.utf8-plain-text" => Some("general.text"),
        "public.html" => Some("general.html"),
        "public.xml" => Some("general.xml"),
        "public.json" => Some("general.json"),
        "public.comma-separated-values-text" => Some("general.comma-separated-values-text"),
        "com.adobe.pdf" => Some("com.adobe.pdf"),
        "public.image" => Some("general.image"),
        "public.png" => Some("general.png"),
        "public.jpeg" => Some("general.jpeg"),
        "com.compuserve.gif" => Some("general.gif"),
        "public.svg-image" => Some("general.svg"),
        "public.heic" => Some("general.heic"),
        "public.heif" => Some("general.heif"),
        "public.movie" | "public.video" => Some("general.video"),
        "public.mpeg-4" => Some("general.mpeg-4"),
        "com.apple.quicktime-movie" => Some("com.apple.quicktime-movie"),
        "public.audio" => Some("general.audio"),
        "public.mp3" => Some("general.mp3"),
        "public.mpeg-4-audio" => Some("general.mpeg-4-audio"),
        "com.microsoft.waveform-audio" => Some("com.microsoft.waveform-audio"),
        "public.zip-archive" => Some("general.zip-archive"),
        "public.data" | "public.content" | "public.item" => Some("general.file"),
        _ => None,
    };
    if let Some(utd) = mapped {
        return Some(utd.to_owned());
    }
    if lowered.starts_with("general.") && lowered.len() > "general.".len() {
        return Some(lowered);
    }
    None
}

struct FileTypeArtifacts {
    skills: Vec<Value>,
    custom_utd_json: Option<String>,
    runtime_file_types_json: Option<String>,
}

fn sanitize_utd_prefix(bundle_id: &str) -> String {
    let sanitized: String = bundle_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "com.example.app".to_owned()
    } else {
        sanitized
    }
}

fn build_file_type_skills(
    bundle_id: &str,
    file_types: &[nsh_core::file_type::FileType],
) -> Result<FileTypeArtifacts> {
    if file_types.is_empty() {
        return Ok(FileTypeArtifacts {
            skills: Vec::new(),
            custom_utd_json: None,
            runtime_file_types_json: None,
        });
    }
    let utd_prefix = sanitize_utd_prefix(bundle_id);
    let mut view_types: Vec<String> = Vec::new();
    let mut send_utds: Vec<String> = Vec::new();
    let mut runtime_extensions: Vec<String> = Vec::new();
    let mut runtime_mime_types: Vec<String> = Vec::new();
    let mut custom_utds: Vec<Value> = Vec::new();

    for (index, ft) in file_types.iter().enumerate() {
        let mut custom_exts: Vec<String> = Vec::new();
        for ext in &ft.extensions {
            let cleaned = ext.trim().trim_start_matches('.').to_ascii_lowercase();
            if !cleaned.is_empty() {
                push_unique_string(&mut runtime_extensions, cleaned.clone());
            }
            if let Some(utd) = preset_utd_for_extension(&cleaned) {
                push_unique_string(&mut view_types, utd.to_owned());
                push_unique_string(&mut send_utds, utd.to_owned());
            } else if !cleaned.is_empty() {
                custom_exts.push(format!(".{cleaned}"));
            }
        }
        let mut exact_mimes: Vec<String> = Vec::new();
        for mime in &ft.mime_types {
            let lowered = mime.trim().to_ascii_lowercase();
            if !lowered.is_empty() {
                push_unique_string(&mut runtime_mime_types, lowered.clone());
            }
            if let Some(utd) = preset_utd_for_mime(&lowered) {
                push_unique_string(&mut view_types, utd.to_owned());
                push_unique_string(&mut send_utds, utd.to_owned());
            } else if !lowered.is_empty() && !lowered.contains('*') {
                push_unique_string(&mut exact_mimes, lowered.clone());
                if custom_exts.is_empty() {
                    push_unique_string(&mut view_types, lowered);
                }
            }
        }
        for uti in &ft.content_types {
            if let Some(utd) = resolve_utd_for_content_type(uti) {
                push_unique_string(&mut view_types, utd.clone());
                push_unique_string(&mut send_utds, utd);
            }
        }
        if !custom_exts.is_empty() {
            let type_id = format!("{utd_prefix}.nsh_filetype_{index}");
            let mut decl = Map::new();
            decl.insert("TypeId".to_owned(), Value::String(type_id.clone()));
            decl.insert("BelongingToTypes".to_owned(), json!(["general.file"]));
            decl.insert(
                "FilenameExtensions".to_owned(),
                Value::Array(custom_exts.into_iter().map(Value::String).collect()),
            );
            if !exact_mimes.is_empty() {
                decl.insert(
                    "MIMETypes".to_owned(),
                    Value::Array(exact_mimes.into_iter().map(Value::String).collect()),
                );
            }
            decl.insert("Description".to_owned(), Value::String(ft.name.clone()));
            decl.insert("ReferenceURL".to_owned(), Value::String(String::new()));
            custom_utds.push(Value::Object(decl));
            push_unique_string(&mut view_types, type_id.clone());
            push_unique_string(&mut send_utds, type_id);
        }
    }

    ensure!(
        view_types.len() <= MAX_LINK_FEATURES,
        "nsh.json fileTypes expands to {} HarmonyOS FileOpen entries (limit is {MAX_LINK_FEATURES})",
        view_types.len()
    );

    let mut skills = Vec::new();
    if !view_types.is_empty() {
        let uris: Vec<Value> = view_types
            .iter()
            .map(|ty| {
                json!({
                    "scheme": "file",
                    "type": ty,
                    "linkFeature": "FileOpen",
                })
            })
            .collect();
        skills.push(json!({
            "actions": ["ohos.want.action.viewData"],
            "uris": uris,
        }));
    }
    if !send_utds.is_empty() {
        let uris: Vec<Value> = send_utds
            .iter()
            .map(|utd| {
                json!({
                    "scheme": "file",
                    "utd": utd,
                    "maxFileSupported": 16,
                })
            })
            .collect();
        skills.push(json!({
            "actions": ["ohos.want.action.sendData"],
            "uris": uris,
        }));
    }
    let custom_utd_json = if custom_utds.is_empty() {
        None
    } else {
        Some(serde_json::to_string_pretty(&json!({
            "UniformDataTypeDeclarations": custom_utds,
        }))?)
    };
    let runtime_file_types_json =
        if send_utds.is_empty() && runtime_extensions.is_empty() && runtime_mime_types.is_empty() {
            None
        } else {
            Some(serde_json::to_string_pretty(&json!({
                "utds": send_utds,
                "extensions": runtime_extensions,
                "mimeTypes": runtime_mime_types,
            }))?)
        };
    Ok(FileTypeArtifacts {
        skills,
        custom_utd_json,
        runtime_file_types_json,
    })
}

fn ability_skills(config: &Config) -> Result<(Value, FileTypeArtifacts)> {
    let mut skills = vec![
        json!({
            "entities": ["entity.system.home"],
            "actions": ["ohos.want.action.home"],
        }),
        json!({
            "actions": ["ohos.want.action.viewData"],
            "uris": [{ "scheme": "gpui-notification" }],
        }),
    ];
    if config.push
        && !config
            .harmonyos
            .abilities
            .iter()
            .any(|a| stage::ability_declares_action(a, "action.ohos.push.listener"))
    {
        skills.push(json!({"actions":["action.ohos.push.listener"]}));
    }
    if !config.schemes.is_empty() {
        let uris: Vec<Value> = config
            .schemes
            .iter()
            .map(|s| json!({ "scheme": s }))
            .collect();
        skills.push(json!({
            "entities": ["entity.system.browsable"],
            "actions": ["ohos.want.action.viewData"],
            "uris": uris,
        }));
    }
    if !config.links.is_empty() {
        let mut uris = Vec::new();
        for link in &config.links {
            for uri in web_link_uris(link)? {
                push_unique_value(&mut uris, uri);
            }
        }
        skills.push(json!({
            "entities": ["entity.system.browsable"],
            "actions": ["ohos.want.action.viewData"],
            "domainVerify": true,
            "uris": uris,
        }));
    }
    let mut file_artifacts = build_file_type_skills(&config.id, &config.file_types)?;
    skills.extend(std::mem::take(&mut file_artifacts.skills));
    Ok((Value::Array(skills), file_artifacts))
}

fn save(file: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    fs::create_dir_all(file.parent().unwrap())?;
    fs::write(file, data).with_context(|| format!("writing {}", file.display()))
}

fn write_json(file: &Path, value: Value) -> Result<()> {
    save(file, serde_json::to_vec_pretty(&value)?)
}

fn profile(out: &Path, opts: &Options, ndk: &Ndk) -> Result<Signing> {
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
    let signed = signing::preserve(out, &mut profile)?;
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
    file_artifacts: &FileTypeArtifacts,
    release: bool,
) -> Result<()> {
    let mut launch = json!({
        "name": config.name, "id": config.id, "appearance": config.appearance
    });
    clear_generated(raw)?;
    fs::create_dir_all(raw)?;
    if let Some(utd_json) = &file_artifacts.custom_utd_json {
        save(&raw.join("arkdata/utd/utd.json5"), utd_json)?;
    }
    if let Some(runtime_file_types_json) = &file_artifacts.runtime_file_types_json {
        save(&raw.join("nsh-file-types.json"), runtime_file_types_json)?;
    }
    if let Some(port) = port {
        launch["devUrl"] = json!(format!("ws://127.0.0.1:{port}/ws"));
    } else if config.rust() {
        let app_json = build.join("app.json");
        if app_json.is_file() {
            fs::copy(&app_json, raw.join("app.json"))?;
        }
        if let Some(caps) = capabilities {
            write_json(&raw.join("capabilities.json"), caps)?;
        }
    } else {
        fs::copy(build.join("app.json"), raw.join("app.json"))?;
        if let Some(caps) = capabilities {
            write_json(&raw.join("capabilities.json"), caps)?;
        }
        let use_bytecode = release && build.join("bundle.nshc").is_file();
        let entry = if use_bytecode {
            "bundle.nshc"
        } else {
            "bundle.js"
        };
        launch["entry"] = json!(entry);
        fs::copy(build.join(entry), raw.join(entry))?;
        for file in fs::read_dir(build)? {
            let file = file?;
            let name = file.file_name();
            let Some(name) = name.to_str() else { continue };
            if name == entry || !file.file_type()?.is_file() {
                continue;
            }
            let keep = if use_bytecode {
                name.ends_with(".nshc") || (name.ends_with(".js") && name != "bundle.js")
            } else if name.ends_with(".js") {
                true
            } else if name.ends_with(".map") {
                !release
            } else {
                false
            };
            if keep {
                fs::copy(file.path(), raw.join(name))?;
            }
        }
    }
    if build.join("assets").is_dir() {
        copy_assets(&build.join("assets"), &raw.join("assets"))?;
    }
    if let Some(updater_bytes) = &config.updater_json {
        save(
            &raw.join("assets").join(nsh_updater::CONFIG_ASSET),
            updater_bytes,
        )?;
    }
    write_json(&raw.join("nsh-launch.json"), launch)
}

use module_meta::permission_reason_key;

fn permissions(config: &Config, caps: Option<&Value>, dev: bool) -> (Value, Value) {
    let mut perms: Vec<HarmonyPermission> = vec![
        HarmonyPermission {
            localized_reasons: Default::default(),
            name: "ohos.permission.VIBRATE".to_owned(),
            reason: None,
            used_scene: None,
        },
        HarmonyPermission {
            localized_reasons: Default::default(),
            name: "ohos.permission.PRIVACY_WINDOW".to_owned(),
            reason: None,
            used_scene: None,
        },
    ];
    let push_or_merge = |list: &mut Vec<HarmonyPermission>, item: HarmonyPermission| {
        if let Some(existing) = list.iter_mut().find(|p| p.name == item.name) {
            if item.reason.is_some() {
                existing.reason = item.reason;
            }
            if item.used_scene.is_some() {
                existing.used_scene = item.used_scene;
            }
        } else {
            list.push(item);
        }
    };
    if dev
        || caps.is_none_or(|c| c.get("network").is_some() || c.get("webview").is_some())
        || config.updater_json.is_some()
    {
        push_or_merge(
            &mut perms,
            HarmonyPermission {
                localized_reasons: Default::default(),
                name: "ohos.permission.INTERNET".to_owned(),
                reason: None,
                used_scene: None,
            },
        );
        push_or_merge(
            &mut perms,
            HarmonyPermission {
                localized_reasons: Default::default(),
                name: "ohos.permission.GET_NETWORK_INFO".to_owned(),
                reason: None,
                used_scene: None,
            },
        );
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
            "ohos.permission.MICROPHONE",
            if config.speech {
                "The app uses the microphone for speech recognition."
            } else {
                "The app's web pages use the microphone."
            },
        ),
        (
            media("camera"),
            "ohos.permission.CAMERA",
            "The app's web pages use the camera.",
        ),
    ] {
        if !requested {
            continue;
        }
        push_or_merge(
            &mut perms,
            HarmonyPermission {
                localized_reasons: Default::default(),
                name: name.to_owned(),
                reason: Some(reason.to_owned()),
                used_scene: Some(HarmonyUsedScene {
                    abilities: vec!["EntryAbility".to_owned()],
                    when: "inuse".to_owned(),
                }),
            },
        );
    }
    for extra in &config.harmonyos.permissions {
        push_or_merge(&mut perms, extra.clone());
    }

    let mut strings: BTreeMap<String, String> = BTreeMap::new();
    let mut rendered_perms = Vec::with_capacity(perms.len());
    for perm in perms {
        let mut obj = Map::new();
        obj.insert("name".to_owned(), Value::String(perm.name.clone()));
        if let Some(reason) = perm.reason {
            let reason_ref = if reason.starts_with("$string:") {
                if reason == "$string:nsh_microphone_reason" {
                    strings
                        .entry("nsh_microphone_reason".to_owned())
                        .or_insert_with(|| "Recognize speech in the Native Shell app.".to_owned());
                } else if reason == "$string:nsh_location_reason" {
                    strings
                        .entry("nsh_location_reason".to_owned())
                        .or_insert_with(|| "The app shows where you are.".to_owned());
                }
                reason
            } else {
                let key = permission_reason_key(&perm.name);
                strings.entry(key.clone()).or_insert(reason);
                format!("$string:{key}")
            };
            obj.insert("reason".to_owned(), Value::String(reason_ref));
        }
        if let Some(scene) = perm.used_scene {
            obj.insert(
                "usedScene".to_owned(),
                json!({
                    "abilities": scene.abilities,
                    "when": scene.when,
                }),
            );
        }
        rendered_perms.push(Value::Object(obj));
    }
    for (k, v) in &config.harmonyos.strings {
        strings.insert(k.clone(), v.clone());
    }
    let reasons: Vec<Value> = strings
        .into_iter()
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect();
    (Value::Array(rendered_perms), json!({ "string": reasons }))
}

fn providers(
    out: &Path,
    runtime: Runtime,
    speech: bool,
    push: bool,
    h: &HarmonyMeta,
) -> Result<()> {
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
    provider!("Share", h.providers.share.is_none());
    // Remove the former bundled implementations when regenerating older projects.
    clear_generated(&directory.join("HmsTrashProvider.ets"))?;
    clear_generated(&directory.join("HmsTrayProvider.ets"))?;
    provider!("Speech", speech && h.providers.speech.is_none());
    provider!("Push", push && h.providers.push.is_none());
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
) -> Result<Signing> {
    let marker = out.join(".nsh-harmonyos-gpui");
    ensure!(
        !out.exists() || marker.is_file() || fs::read_dir(out)?.next().is_none(),
        "Choose an empty output directory. {} contains another project",
        out.display()
    );
    let mut harmonyos = config.harmonyos.clone();
    let entry_push = config.push
        && !harmonyos
            .abilities
            .iter()
            .any(|a| stage::ability_declares_action(a, "action.ohos.push.listener"));
    let entry = stage::entry_ability(&mut harmonyos, opts.runtime_os, entry_push)?;
    stage::validate(&harmonyos, opts.runtime_os)?;
    if !config.push {
        harmonyos.providers.push = None;
    }
    if !config.speech {
        harmonyos.providers.speech = None;
    }
    let staged_icon = stage_app_icon(config.icon.as_ref())?;
    let staged_launch =
        stage_launch_screen(config.launch_screen.as_ref(), config.appearance.as_deref())?;
    let (skills, file_artifacts) = ability_skills(config)?;
    save(&marker, b"Generated by nsh-platform-harmonyos-gpui\n")?;
    let signed = profile(out, opts, ndk)?;
    if !out.join(".gitignore").exists() {
        save(
            &out.join(".gitignore"),
            include_str!("../../template/.gitignore"),
        )?;
    }
    macro_rules! files {
        ($($file:literal),+) => { $(save(&out.join($file), include_bytes!(concat!("../../template/", $file)))?;)+ };
    }
    files!(
        "hvigorfile.ts",
        "oh-package.json5",
        "hvigor/hvigor-config.json5",
        "AppScope/resources/base/profile/configuration.json",
        "entry/hvigorfile.ts",
        "entry/oh-package.json5",
        "entry/build-profile.json5",
        "entry/src/main/cpp/types/libnsh_platform_harmonyos_gpui/Index.d.ts",
        "entry/src/main/cpp/types/libnsh_platform_harmonyos_gpui/oh-package.json5",
        "entry/src/main/ets/core/NshRuntimeTypes.ets",
        "entry/src/main/ets/desktop/DesktopMenuUtils.ets",
        "entry/src/main/ets/core/NativeTabBar.ets",
        "entry/src/main/ets/core/NativeMobileMenus.ets",
        "entry/src/main/ets/core/NativeExtensions.ets",
        "entry/src/main/ets/features/NativeCamera.ets",
        "entry/src/main/ets/features/NativePhotos.ets",
        "entry/src/main/ets/features/NativePush.ets",
        "entry/src/main/ets/features/NativeLocation.ets",
        "entry/src/main/ets/features/NativeClipboard.ets",
        "entry/src/main/ets/features/NativeNotifications.ets",
        "entry/src/main/ets/features/NativePicker.ets",
        "entry/src/main/ets/features/NativeShare.ets",
        "entry/src/main/ets/features/NativeSpeech.ets",
        "entry/src/main/ets/features/NativeTray.ets",
        "entry/src/main/ets/features/NativeVideo.ets",
        "entry/src/main/ets/features/NativeWebViews.ets",
        "entry/src/main/ets/pages/Index.ets",
        "entry/src/main/ets/pages/NativeHost.ets",
        "entry/src/main/ets/providers/NativeTrash.ets",
        "entry/src/main/ets/providers/PlatformProviderTypes.ets",
        "entry/src/main/resources/base/profile/main_pages.json"
    );
    let extras = include_str!("../../template/entry/src/main/ets/core/ExtraServices.ets")
        .replace("FEATURE_LOCATION", &config.location.to_string())
        .replace("FEATURE_CAMERA", &config.camera.to_string())
        .replace("FEATURE_PUSH", &config.push.to_string())
        .replace("FEATURE_PHOTOS", &config.photos.to_string());
    save(
        &out.join("entry/src/main/ets/core/ExtraServices.ets"),
        extras,
    )?;
    save(
        &out.join("entry/src/main/ets/entryability/EntryAbility.ets"),
        entry,
    )?;
    let mut module: Value =
        serde_json::from_str(include_str!("../../template/entry/src/main/module.json5"))?;
    module["module"]["deviceTypes"] = match opts.runtime_os {
        Runtime::Harmonyos => json!(["phone", "tablet", "2in1"]),
        Runtime::Openharmony => json!(["default", "tablet", "2in1"]),
    };
    module["module"]["abilities"][0]["icon"] = json!(staged_icon.app_icon_ref);
    module["module"]["abilities"][0]["startWindowIcon"] =
        json!(staged_launch.start_window_icon_ref);
    module["module"]["abilities"][0]["skills"] = skills;
    if !config.harmonyos.background_modes.is_empty() {
        module["module"]["abilities"][0]["backgroundModes"] =
            json!(config.harmonyos.background_modes);
    }
    if !config.harmonyos.query_schemes.is_empty() {
        module["module"]["querySchemes"] = json!(config.harmonyos.query_schemes);
    }
    if !config.harmonyos.metadata.is_empty() {
        let metadata: Vec<Value> = config
            .harmonyos
            .metadata
            .iter()
            .map(|item| {
                let mut obj = Map::new();
                obj.insert("name".to_owned(), Value::String(item.name.clone()));
                if let Some(v) = &item.value {
                    obj.insert("value".to_owned(), Value::String(v.clone()));
                }
                if let Some(r) = &item.resource {
                    obj.insert("resource".to_owned(), Value::String(r.clone()));
                }
                Value::Object(obj)
            })
            .collect();
        module["module"]["metadata"] = Value::Array(metadata);
    }

    let caps = build.join("capabilities.json");
    let capabilities = if caps.try_exists()? {
        let value: Value = serde_json::from_slice(&fs::read(caps)?)?;
        ensure!(value.is_object(), "Invalid capabilities.json");
        Some(value)
    } else {
        None
    };
    providers(
        out,
        opts.runtime_os,
        config.speech,
        config.push,
        &config.harmonyos,
    )?;
    let (mut permissions, reasons) = permissions(config, capabilities.as_ref(), port.is_some());
    let quit_permission = "ohos.permission.PREPARE_APP_TERMINATE";
    let explicit = permissions
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["name"] == quit_permission);
    let quit = explicit
        || port.is_some()
        || config.rust()
        || fs::read_to_string(build.join("bundle.js"))
            .is_ok_and(|source| source.contains("setQuitRequestOptions"));
    if quit && !explicit {
        permissions
            .as_array_mut()
            .unwrap()
            .push(json!({"name":quit_permission}));
    }
    stage::stage(out, &harmonyos, &mut module["module"], quit)?;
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
        &out.join("entry/src/main/resources/base/element/color.json"),
        json!({
            "color": [{
                "name": "start_window_background",
                "value": staged_launch.base_background
            }]
        }),
    )?;
    let dark_resources = out.join("entry/src/main/resources/dark");
    clear_generated(&dark_resources)?;
    if let Some(dark_bg) = &staged_launch.dark_background {
        write_json(
            &dark_resources.join("element/color.json"),
            json!({
                "color": [{
                    "name": "start_window_background",
                    "value": dark_bg
                }]
            }),
        )?;
    }
    let base_launch_icon = out.join("entry/src/main/resources/base/media/start_window_icon.png");
    if let Some(icon_bytes) = &staged_launch.base_icon {
        save(&base_launch_icon, icon_bytes)?;
    } else {
        clear_generated(&base_launch_icon)?;
    }
    if let Some(dark_icon) = &staged_launch.dark_icon {
        save(
            &dark_resources.join("media/start_window_icon.png"),
            dark_icon,
        )?;
    }

    write_json(
        &out.join("AppScope/app.json5"),
        json!({"app":{
            "bundleName": config.id,
            "versionCode": config.build,
            "versionName": config.version,
            "icon": staged_icon.app_icon_ref,
            "label": "$string:app_name",
            "configuration": "$profile:configuration"
        }}),
    )?;
    write_json(
        &out.join("AppScope/resources/base/element/string.json"),
        json!({"string":[{"name":"app_name","value":config.name}]}),
    )?;
    let media = out.join("AppScope/resources/base/media");
    clear_generated(&media)?;
    for (name, bytes) in &staged_icon.files {
        save(&media.join(name), bytes)?;
    }

    resources(
        &out.join("entry/src/main/resources/rawfile"),
        config,
        build,
        port,
        capabilities,
        &file_artifacts,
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

    fn png_bytes(rgba: [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba(rgba));
        encode_png(&img).unwrap()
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
    fn source_hars_reuse_sibling_modules_and_the_entry_ability_version() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("nshm-deps/hms/oh-package.json5");
        let source =
            r#"{dependencies: {files: "workspace:*", ability: "workspace:*", other: "1.0.0"}}"#;
        save(&path, source)?;
        let modules = [json!({"srcPath":"./nshm-deps/hms"})];
        let entry = json!({"files":"file:../nshm-deps/files","ability":"1.0.0-beta.12"});
        stage::resolve_har_workspace(tmp.path(), &modules, entry.as_object().unwrap())?;
        assert_eq!(
            read(&path)["dependencies"],
            json!({"files":"file:../files","ability":"1.0.0-beta.12","other":"1.0.0"})
        );
        save(&path, source)?;
        assert!(stage::resolve_har_workspace(tmp.path(), &modules, &Map::new()).is_err());
        Ok(())
    }

    #[test]
    fn project_stages_providers_permissions_hars_and_removes_stale_sources() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let app = tmp.path();
        let out = app.join("out");
        let build = app.join("build");
        let main = out.join("entry/src/main");
        let ndk = Ndk {
            native: app.join("native"),
        };
        let arch = Arch::Arm64;
        let lib = app.join(runner::LIBRARY);
        save(&lib, "so")?;
        save(
            &ndk.native
                .join("llvm/lib")
                .join(arch.clang_target())
                .join("libc++_shared.so"),
            "cpp",
        )?;
        save(&build.join("app.json"), "{}")?;
        save(
            &build.join("bundle.js"),
            "Application.setQuitRequestOptions({})",
        )?;
        save(
            &app.join("kit/oh-package.json5"),
            r#"{"name":"@demo/kit","version":"1.0.0"}"#,
        )?;
        save(&app.join("kit/index.ets"), "export const foo = 42;")?;
        save(&app.join("Echo.ets"), "export default class Echo {}")?;
        save(&app.join("extra.har"), "test")?;
        let opts = Options::try_parse_from(["gpui", "package"])?;
        let render = || -> Result<()> {
            let cfg = Config::read(app)?;
            generate(&out, &cfg, &build, None, &opts, &ndk, arch, &lib)?;
            Ok(())
        };
        let file = app.join("nsh.json");
        write_json(
            &file,
            json!({"id":"com.test.modules","harmonyos":{
                "provider":"@demo/kit",
                "providers":{"share":"@demo/kit#Shared"},
                "dependencies":{"@demo/kit":"file:kit","extra":"file:extra.har"},
                "permissions":[{"name":"CAMERA","when":"always","reason":{"base":"Use camera","zh-CN":"拍照"}}],
                "strings":{"foo":"Foo","zh-CN":{"foo":"示例"}},
                "abilities":[{"name":"Echo","srcEntry":"./ets/echo/Echo.ets","srcFile":"Echo.ets"}],
                "extensionAbilities":[{"name":"Notif","srcEntry":"./ets/echo/Notif.ets","type":"remoteNotification","srcFile":"Echo.ets"}]
            }}),
        )?;
        render()?;
        let module = &read(&main.join("module.json5"))["module"];
        assert_eq!(module["abilities"][1]["name"], "Echo");
        assert_eq!(module["extensionAbilities"][0]["name"], "Notif");
        let permissions = module["requestPermissions"].as_array().unwrap();
        assert!(
            permissions
                .iter()
                .any(|p| p["name"] == "ohos.permission.PREPARE_APP_TERMINATE")
        );
        assert!(
            permissions.iter().any(
                |p| p["name"] == "ohos.permission.CAMERA" && p["usedScene"]["when"] == "always"
            )
        );
        let locale = main.join("resources/zh_CN/element/string.json");
        assert_eq!(read(&locale)["string"].as_array().unwrap().len(), 2);
        let stage = main.join("ets/entryabilitystage/EntryAbilityStage.ets");
        let source = fs::read_to_string(&stage)?;
        assert!(source.contains("Shared as provider_share"));
        assert!(source.contains("onPrepareTerminationAsync"));
        assert!(!main.join("ets/providers/HmsShareProvider.ets").exists());
        let deps = &read(&out.join("entry/oh-package.json5"))["dependencies"];
        assert!(deps["extra"].as_str().unwrap().ends_with("/extra.har"));
        assert!(
            deps["@demo/kit"]
                .as_str()
                .unwrap()
                .starts_with("file:../nshm-deps/")
        );
        assert_eq!(
            read(&out.join("build-profile.json5"))["modules"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(main.join("ets/echo/Echo.ets").exists());
        save(&main.join("ets/echo/user.ets"), "user")?;
        write_json(&file, json!({"id":"com.test.modules"}))?;
        save(&build.join("bundle.js"), "mount()")?;
        render()?;
        assert!(!stage.exists() && !locale.exists() && !main.join("ets/echo/Echo.ets").exists());
        assert!(main.join("ets/echo/user.ets").exists());
        assert!(!out.join("nshm-deps").exists());
        Ok(())
    }

    #[test]
    fn ability_plugin_constructors_share_the_nsh_provider_instances() -> Result<()> {
        let mut h = HarmonyMeta::from_app_json(
            Path::new("."),
            &json!({"harmonyos":{
                "dependencies":{"@demo/files":"1.0.0",
                                "@ohos-rs/ability-plugin-statusbar-hms":"1.0.0-beta.12"},
                "providers":{"files":"@demo/files#CustomFiles"}
            }}),
        )?;
        let entry = stage::entry_ability(&mut h, Runtime::Harmonyos, false)?;
        for line in [
            "CustomFiles as abilityFiles",
            "new FilesPlugin(abilityFiles)",
            "new HmsStatusbarProvider()",
            "new StatusbarPlugin(abilityStatusbar)",
            "setAbilityProviderDefaults(abilityFiles as NshTrashProvider, abilityStatusbar as NshTrayProvider)",
        ] {
            assert!(entry.contains(line), "{line}");
        }
        assert!(!entry.contains("HmsFilesProvider"));
        assert!(
            !h.dependencies
                .contains_key("@ohos-rs/ability-plugin-files-hms")
        );
        assert!(
            h.dependencies
                .contains_key("@ohos-rs/ability-plugin-statusbar")
        );
        assert!(stage::entry_ability(&mut h, Runtime::Openharmony, false).is_err());
        Ok(())
    }

    #[test]
    fn optional_ability_plugins_keep_explicit_hars_and_support_custom_openharmony_providers()
    -> Result<()> {
        use module_meta::OhpmDep;
        let tmp = tempfile::tempdir()?;
        for file in ["account.har", "updater.har"] {
            save(&tmp.path().join(file), "har")?;
        }
        let mut h = HarmonyMeta::from_app_json(
            tmp.path(),
            &json!({"harmonyos":{
                "dependencies":{
                    "@ohos-rs/ability-plugin-account-hms":"file:account.har",
                    "@ohos-rs/ability-plugin-updater":"file:updater.har",
                    "@demo/providers":"1.0.0"
                },
                "providers":{"updater":"@demo/providers#updater"}
            }}),
        )?;
        let mut oh = h.clone();
        oh.dependencies
            .remove("@ohos-rs/ability-plugin-account-hms");
        let entry = stage::entry_ability(&mut oh, Runtime::Openharmony, false)?;
        assert!(entry.contains("new UpdaterPlugin(abilityUpdater)"));
        assert!(!entry.contains("AccountPlugin") && !entry.contains("-hms"));
        assert!(oh.dependencies.keys().all(|pkg| !pkg.ends_with("-hms")));
        let entry = stage::entry_ability(&mut h, Runtime::Harmonyos, false)?;
        assert!(entry.contains("new HmsAccountProvider()"));
        assert!(entry.contains("new AccountPlugin(abilityAccount)"));
        assert!(!entry.contains("HmsUpdaterProvider"));
        assert_eq!(
            h.dependencies["@ohos-rs/ability-plugin-account"],
            OhpmDep::Version("1.0.0-beta.13".into())
        );
        for name in ["account-hms", "updater"] {
            assert!(matches!(
                h.dependencies[&format!("@ohos-rs/ability-plugin-{name}")],
                OhpmDep::LocalPath(_)
            ));
        }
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
                .map(|s| s != Signing::Unsigned)
        };

        save(&out.join("user.txt"), "keep")?;
        assert!(render(&["cli", "package"], None).is_err());
        assert_eq!(fs::read_to_string(out.join("user.txt"))?, "keep");
        fs::remove_file(out.join("user.txt"))?;
        assert!(!render(&["cli", "package", "--debug"], None)?);
        let app_json5 = read(&out.join("AppScope/app.json5"));
        assert_eq!(app_json5["app"]["bundleName"], cfg.id);
        assert_eq!(app_json5["app"]["configuration"], "$profile:configuration");
        assert_eq!(
            read(&out.join("AppScope/resources/base/profile/configuration.json"))["configuration"]
                ["fontSizeScale"],
            "followSystem"
        );
        assert_eq!(
            read(&out.join("entry/src/main/resources/dark/element/color.json"))["color"][0]["value"],
            "#000000"
        );
        let launch = read(&raw.join("nsh-launch.json"));
        assert_eq!(launch["entry"], "bundle.js");
        assert_eq!(read(&raw.join("app.json"))["window"]["title"], "Test");
        assert_eq!(read(&raw.join("capabilities.json"))["clipboard"], true);
        let module_json = read(&module);
        let perm_names: Vec<&str> = module_json["module"]["requestPermissions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        assert!(perm_names.contains(&"ohos.permission.VIBRATE"));
        assert!(perm_names.contains(&"ohos.permission.PRIVACY_WINDOW"));
        assert!(!perm_names.contains(&"ohos.permission.INTERNET"));
        assert!(raw.join("bundle.js.map").is_file());
        assert!(raw.join("lazy.js").is_file());
        assert!(raw.join("lazy.js.map").is_file());
        let ets = out.join("entry/src/main/ets");
        let host = fs::read_to_string(ets.join("pages/NativeHost.ets"))?;
        assert!(host.contains(r#"from "libnsh_platform_harmonyos_gpui.so""#));
        assert!(host.contains("native.gpuiConnect("));
        assert!(ets.join("features/NativeWebViews.ets").exists());
        let deps = &read(&out.join("entry/oh-package.json5"))["dependencies"];
        let ability = ets.join("entryability/EntryAbility.ets");
        let entry = fs::read_to_string(&ability)?;
        for (slot, name) in [("files", "Files"), ("statusbar", "Statusbar")] {
            let pkg = format!("@ohos-rs/ability-plugin-{slot}");
            assert_eq!(deps[&pkg], "1.0.0-beta.13");
            assert_eq!(deps[format!("{pkg}-hms")], "1.0.0-beta.12");
            assert!(entry.contains(&format!("new Hms{name}Provider()")));
            assert!(entry.contains(&format!("new {name}Plugin(ability{name})")));
        }
        assert!(!entry.contains("AccountPlugin") && !entry.contains("UpdaterPlugin"));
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
        save(&build.join("bundle.nshc"), b"\x04bytecode")?;
        assert!(render(&["cli", "package", "--debug"], None)?);
        assert_eq!(read(&raw.join("nsh-launch.json"))["entry"], "bundle.js");
        assert!(raw.join("bundle.js").is_file());
        assert!(!raw.join("bundle.nshc").exists());

        assert!(render(&["cli", "package"], None)?);
        assert_eq!(read(&profile)["app"]["signingConfigs"][0]["name"], "local");
        assert!(!raw.join("assets").exists());
        assert_eq!(read(&raw.join("nsh-launch.json"))["entry"], "bundle.nshc");
        assert!(raw.join("bundle.nshc").is_file());
        assert!(!raw.join("bundle.js").exists());
        assert!(!raw.join("bundle.js.map").exists());
        assert!(raw.join("lazy.js").is_file());
        assert!(!raw.join("lazy.js.map").exists());

        for old in ["HmsTrashProvider.ets", "HmsTrayProvider.ets"] {
            save(&ets.join("providers").join(old), "old")?;
        }
        assert!(render(
            &["cli", "dev", "--runtime-os", "openharmony"],
            Some(8817)
        )?);
        let entry = fs::read_to_string(&ability)?;
        assert!(entry.contains("new FilesPlugin()"));
        assert!(!entry.contains("-hms") && !entry.contains("Hms"));
        assert!(!ets.join("providers/HmsTrashProvider.ets").exists());
        assert!(!ets.join("providers/HmsTrayProvider.ets").exists());
        for file in ["entry/oh-package.json5", "entry/build-profile.json5"] {
            assert!(!fs::read_to_string(out.join(file))?.contains("-hms"));
        }
        assert_eq!(
            read(&raw.join("nsh-launch.json"))["devUrl"],
            "ws://127.0.0.1:8817/ws"
        );
        assert!(!raw.join("bundle.js").exists());
        assert!(!raw.join("bundle.nshc").exists());
        assert!(!raw.join("lazy.js").exists());
        assert!(!raw.join("capabilities.json").exists());
        assert!(
            read(&module)["module"]["requestPermissions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["name"] == "ohos.permission.INTERNET")
        );
        Ok(())
    }

    #[test]
    fn manifest_parity_covers_updater_icons_launch_screen_links_file_types_and_openharmony()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let app = tmp.path();
        let out = app.join("project");
        let build = app.join("build");
        let ndk = Ndk {
            native: app.join("native"),
        };
        let arch = Arch::Arm64;
        let library = app.join(runner::LIBRARY);
        save(
            &ndk.native
                .join("llvm/lib")
                .join(arch.clang_target())
                .join("libc++_shared.so"),
            "cpp",
        )?;
        save(&library, "runner")?;
        save(&app.join("fg.png"), png_bytes([0xff, 0x00, 0x00, 0x80]))?;
        save(
            &app.join("splash-light.png"),
            png_bytes([0xff, 0xff, 0xff, 0xff]),
        )?;
        save(
            &app.join("splash-dark.png"),
            png_bytes([0x10, 0x10, 0x10, 0xff]),
        )?;
        write_json(
            &app.join("nsh.json"),
            json!({
                "id": "com.example.parity",
                "name": "Parity",
                "icon": {
                    "harmonyos": {
                        "foreground": "fg.png",
                        "background": "#112233"
                    }
                },
                "schemes": ["parity"],
                "links": [{ "host": "app.example.com", "paths": ["/docs/*", "/"] }],
                "fileTypes": [
                    { "name": "Markdown", "extensions": ["md"] },
                    { "name": "Custom", "extensions": ["nshdoc"], "mimeTypes": ["application/x-nshdoc"] }
                ],
                "features": ["shader", "websocket"],
                "updater": {
                    "url": "https://updates.example.com/latest.json",
                    "publicKey": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
                },
                "harmonyos": {
                    "launchScreen": {
                        "background": { "light": "#fafafa", "dark": "#121212" },
                        "image": { "light": "splash-light.png", "dark": "splash-dark.png" }
                    },
                    "querySchemes": ["weixin"],
                    "backgroundModes": ["audioPlayback"],
                    "metadata": [{ "name": "custom_meta", "value": "enabled" }],
                    "permissions": [{ "name": "ohos.permission.KEEP_BACKGROUND_RUNNING" }]
                }
            }),
        )?;
        write_json(&build.join("app.json"), json!({}))?;
        save(&build.join("bundle.js"), "mount(App)")?;

        let cfg = Config::read(app)?;
        assert!(cfg.has_feature("shader"));
        assert!(cfg.has_updater());
        let opts =
            Options::try_parse_from(["cli", "package", "--debug", "--runtime-os", "openharmony"])?;
        generate(&out, &cfg, &build, None, &opts, &ndk, arch, &library)?;

        let module = read(&out.join("entry/src/main/module.json5"));
        assert_eq!(
            module["module"]["deviceTypes"],
            json!(["default", "tablet", "2in1"])
        );
        assert_eq!(module["module"]["querySchemes"], json!(["weixin"]));
        assert_eq!(module["module"]["metadata"][0]["name"], "custom_meta");
        assert_eq!(
            module["module"]["abilities"][0]["backgroundModes"],
            json!(["audioPlayback"])
        );
        assert_eq!(
            module["module"]["abilities"][0]["icon"],
            "$media:layered_image"
        );
        assert_eq!(
            module["module"]["abilities"][0]["startWindowIcon"],
            "$media:start_window_icon"
        );
        let skills = module["module"]["abilities"][0]["skills"]
            .as_array()
            .unwrap();
        assert!(
            skills
                .iter()
                .any(|s| s["uris"][0]["scheme"] == "gpui-notification")
        );
        assert!(skills.iter().any(|s| s["uris"][0]["scheme"] == "parity"));
        assert!(skills.iter().any(|s| s["domainVerify"] == true));
        assert!(
            skills
                .iter()
                .any(|s| s["actions"][0] == "ohos.want.action.sendData")
        );
        assert!(
            module["module"]["requestPermissions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["name"] == "ohos.permission.KEEP_BACKGROUND_RUNNING")
        );

        assert!(
            out.join("AppScope/resources/base/media/layered_image.json")
                .is_file()
        );
        assert!(
            out.join("entry/src/main/resources/base/media/start_window_icon.png")
                .is_file()
        );
        assert!(
            out.join("entry/src/main/resources/dark/media/start_window_icon.png")
                .is_file()
        );
        assert_eq!(
            read(&out.join("entry/src/main/resources/base/element/color.json"))["color"][0]["value"],
            "#fafafa"
        );
        assert_eq!(
            read(&out.join("entry/src/main/resources/dark/element/color.json"))["color"][0]["value"],
            "#121212"
        );
        let raw = out.join("entry/src/main/resources/rawfile");
        assert!(raw.join("assets/nsh-updater.json").is_file());
        assert!(raw.join("arkdata/utd/utd.json5").is_file());
        assert!(raw.join("nsh-file-types.json").is_file());
        Ok(())
    }

    #[test]
    fn service_permissions_include_referenced_resources_once() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let out = tmp.path();
        write_json(&out.join("nsh.json"), json!({"id":"com.example.extras"}))?;
        let mut config = Config::read(out)?;
        config.speech = true;
        for (name, key) in [
            ("MICROPHONE", "nsh_microphone_reason"),
            ("LOCATION", "nsh_location_reason"),
            ("APPROXIMATELY_LOCATION", "nsh_location_reason"),
        ] {
            config.harmonyos.permissions.push(HarmonyPermission {
                name: format!("ohos.permission.{name}"),
                reason: Some(format!("$string:{key}")),
                localized_reasons: Default::default(),
                used_scene: None,
            });
        }
        let (list, reasons) = permissions(&config, None, false);
        let strings = reasons["string"].as_array().unwrap();
        assert_eq!(strings.len(), 2);
        for item in list.as_array().unwrap() {
            if let Some(name) = item["reason"]
                .as_str()
                .and_then(|r| r.strip_prefix("$string:"))
            {
                assert!(strings.iter().any(
                    |s| s["name"] == name && s["value"].as_str().is_some_and(|v| !v.is_empty())
                ));
            }
        }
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
        let mic = speech
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "ohos.permission.MICROPHONE")
            .unwrap();
        assert_eq!(mic["usedScene"]["abilities"][0], "EntryAbility");
        assert_eq!(
            mic["reason"],
            format!("$string:{}", reasons["string"][0]["name"].as_str().unwrap())
        );
        let (both, _) = permissions(&config, Some(&caps), false);
        assert_eq!(both, web);
        let dir = out.join("entry/src/main/ets/providers");
        providers(out, Runtime::Harmonyos, true, true, &config.harmonyos)?;
        assert!(dir.join("HmsSpeechProvider.ets").is_file());
        providers(out, Runtime::Openharmony, true, true, &config.harmonyos)?;
        assert!(!dir.join("HmsSpeechProvider.ets").exists());
        let source = fs::read_to_string(dir.join("PlatformProviders.ets"))?;
        assert!(!source.contains("Hms"));
        assert!(source.contains("new UnsupportedSpeechProvider()"));
        Ok(())
    }
}
