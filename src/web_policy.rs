//! Pure WebView URL-scheme, `nsh-asset://`, HTTP byte-range, and event-phase
//! routing rules shared with host unit tests.

use nsh_core::access::{Access, WebHosts, WebOrigin};

/// Origin scheme used to serve `asset:/` documents and relative subresources in ArkWeb.
pub(crate) const ASSET_SCHEME: &str = "nsh-asset";

/// ArkWeb's `customizeSchemes` allows at most 10 total custom schemes
/// (including built-in `nsh-asset`).
pub(crate) const MAX_CUSTOM_SCHEMES: usize = 10;

/// Validates a custom URL scheme name per RFC 3986 / ArkWeb `customizeSchemes`
/// (`/^[a-z][a-z0-9.+-]{0,31}$/` after trimming and ASCII lowercasing).
pub(crate) fn is_valid_custom_scheme(scheme: &str) -> bool {
    let s = scheme.trim();
    if s.is_empty() || s.len() > 32 {
        return false;
    }
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
}

/// Normalizes, validates, deduplicates, and caps custom schemes to ArkWeb's
/// `customizeSchemes` budget (`MAX_CUSTOM_SCHEMES - 1` user schemes alongside
/// built-in `nsh-asset`, max `MAX_CUSTOM_SCHEMES` total).
pub(crate) fn sanitize_custom_schemes<'a>(
    schemes: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let limit = MAX_CUSTOM_SCHEMES.saturating_sub(1);
    let mut out = Vec::new();
    for raw in schemes {
        if out.len() >= limit {
            break;
        }
        let norm = raw.trim().to_ascii_lowercase();
        if norm == ASSET_SCHEME || !is_valid_custom_scheme(&norm) {
            continue;
        }
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

/// Rewrites `asset:/path` into `nsh-asset://localhost/path` so ArkWeb resolves
/// relative scripts, stylesheets, images, and `fetch()` calls under the asset
/// custom scheme handler.
pub(crate) fn asset_url(uri: &str) -> String {
    uri.strip_prefix("asset:/").map_or_else(
        || uri.to_owned(),
        |path| {
            let clean = path.strip_prefix('/').unwrap_or(path);
            format!("{ASSET_SCHEME}://localhost/{clean}")
        },
    )
}

/// Extracts the relative asset path from `nsh-asset://localhost/...`,
/// `nsh-asset://app/...`, or `asset:/...`.
pub(crate) fn asset_name_from_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let path = if let Some(rest) = trimmed
        .strip_prefix("nsh-asset://")
        .or_else(|| trimmed.strip_prefix("NSH-ASSET://"))
    {
        rest.strip_prefix("localhost/")
            .or_else(|| rest.strip_prefix("app/"))
            .unwrap_or(rest)
    } else {
        trimmed.strip_prefix("asset:/")?
    };
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = path.split(['?', '#']).next().unwrap_or("");
    if path.is_empty() {
        return None;
    }
    percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .ok()
        .map(|s| s.into_owned())
}

pub(crate) fn asset_mime_type(name: &str) -> &'static str {
    let ext = std::path::Path::new(name)
        .extension()
        .and_then(|x| x.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("html" | "htm") => "text/html",
        Some("js" | "mjs" | "cjs") => "text/javascript",
        Some("css") => "text/css",
        Some("json" | "map") => "application/json",
        Some("wasm") => "application/wasm",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("ico") => "image/x-icon",
        Some("bmp") => "image/bmp",
        Some("avif") => "image/avif",
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        Some("ogg" | "oga") => "audio/ogg",
        Some("wav") => "audio/wav",
        Some("flac") => "audio/flac",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("txt") => "text/plain; charset=utf-8",
        Some("xml") => "application/xml",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// Parses a single-part HTTP `Range: bytes=...` header against `total_len`.
/// Returns:
/// - `None` when the header does not use `bytes=` or specifies multiple ranges (serve full `200`),
/// - `Some(Ok((start, end)))` for a satisfiable inclusive byte slice (`206`),
/// - `Some(Err(()))` for an unsatisfiable single range (`416 Range Not Satisfiable`).
pub(crate) fn parse_byte_range(
    header: &str,
    total_len: usize,
) -> Option<Result<(usize, usize), ()>> {
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start_raw, end_raw) = spec.trim().split_once('-')?;
    if total_len == 0 {
        return Some(Err(()));
    }
    let start_raw = start_raw.trim();
    let end_raw = end_raw.trim();
    if start_raw.is_empty() {
        let suffix: usize = end_raw.parse().ok()?;
        if suffix == 0 {
            return Some(Err(()));
        }
        let start = total_len.saturating_sub(suffix);
        return Some(Ok((start, total_len - 1)));
    }
    let start: usize = start_raw.parse().ok()?;
    if start >= total_len {
        return Some(Err(()));
    }
    let end = if end_raw.is_empty() {
        total_len - 1
    } else {
        let parsed: usize = end_raw.parse().ok()?;
        if parsed < start {
            return Some(Err(()));
        }
        parsed.min(total_len - 1)
    };
    Some(Ok((start, end)))
}

pub(crate) fn has_custom_scheme(url: &str, schemes: &[String]) -> bool {
    let Some((scheme, _)) = url.split_once(':') else {
        return false;
    };
    schemes.iter().any(|s| s.eq_ignore_ascii_case(scheme))
}

/// Returns true when navigation to `url` is permitted by `access`, `schemes`,
/// `origin`, and `hosts`.
pub(crate) fn allows_navigation(
    access: &Access,
    url: &str,
    schemes: &[String],
    origin: Option<&WebOrigin>,
    hosts: Option<&WebHosts>,
) -> bool {
    if !access.allows_webviews() {
        return false;
    }
    matches!(url, "" | "about:blank" | "about:srcdoc")
        || url.starts_with("data:text/html;")
        || url.starts_with("nsh-asset://")
        || url.starts_with("asset:/")
        || has_custom_scheme(url, schemes)
        || access.allows_webview_in(url, origin, hosts)
}

/// High-level action for ArkWeb / NativeVideo event phases so non-navigation
/// lifecycle events (`"ready"`, `"press"`, unknown) never emit spurious
/// `NavigationStateChange` events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReceiveAction {
    Ready,
    Press,
    LoadStart,
    LoadFinish,
    NavigationState,
    Ignore,
}

pub(crate) fn classify_nav_phase(phase: &str) -> ReceiveAction {
    match phase {
        "ready" => ReceiveAction::Ready,
        "press" => ReceiveAction::Press,
        "start" => ReceiveAction::LoadStart,
        "finish" => ReceiveAction::LoadFinish,
        "navigation" | "title" => ReceiveAction::NavigationState,
        _ => ReceiveAction::Ignore,
    }
}
