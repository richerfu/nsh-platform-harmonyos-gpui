//! Managed WebView download translation between ArkWeb callbacks/commands and
//! `nsh_core::webview` (`DownloadOffer`, `DownloadProgress`, `DownloadEnd`, `WebViewReply`).

use std::{fs, io, path::Path};

use nsh_core::{
    EventPayload,
    webview::{
        DownloadEnd, DownloadOffer, DownloadOutcome, DownloadProgress, WebDownloadSource,
        download_end, download_offer, download_progress, reply,
    },
};

pub(crate) fn sanitize_filename(suggested: &str) -> String {
    let base = suggested
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "download".to_owned()
    } else {
        cleaned.to_owned()
    }
}

pub(crate) fn parse_request_id(raw: Option<&str>) -> Option<u64> {
    raw?.trim().parse::<u64>().ok()
}

/// Validates the core's staging file path before handing it to ArkWeb.
pub(crate) fn validate_staging_path(staging: &Path) -> Result<String, String> {
    if !staging.is_absolute() {
        return Err(format!(
            "the staging path `{}` is not absolute",
            staging.display()
        ));
    }
    let Some(path_str) = staging.to_str().filter(|path| !path.contains('\0')) else {
        return Err(format!(
            "the staging path `{}` is not valid UTF-8",
            staging.display()
        ));
    };
    if staging.file_name().is_none_or(|name| name.is_empty()) {
        return Err(format!(
            "the staging path `{}` does not name a file",
            staging.display()
        ));
    }
    let Some(parent) = staging.parent() else {
        return Err(format!(
            "the staging path `{}` has no parent directory",
            staging.display()
        ));
    };
    if !parent.is_dir() {
        return Err(format!(
            "the staging directory `{}` does not exist",
            parent.display()
        ));
    }
    match fs::symlink_metadata(staging) {
        Ok(_) => {
            return Err(format!(
                "the staging file already exists: `{}`",
                staging.display()
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "the staging path `{}` cannot be checked: {error}",
                staging.display()
            ));
        }
    }
    Ok(path_str.to_owned())
}

fn nonneg_u64(value: f64) -> Option<u64> {
    (value.is_finite() && value >= 0.0).then_some(value as u64)
}

fn positive_u64(value: f64) -> Option<u64> {
    (value.is_finite() && value > 0.0).then_some(value as u64)
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

pub(crate) fn build_offer_payload(
    id: String,
    url: String,
    filename: &str,
    mime_type: Option<String>,
    bytes: f64,
    method: Option<String>,
) -> EventPayload {
    download_offer(&DownloadOffer {
        id,
        url,
        filename: sanitize_filename(filename),
        mime_type: non_empty(mime_type),
        bytes: positive_u64(bytes),
        method: non_empty(method),
        source: WebDownloadSource::Transfer,
    })
}

pub(crate) fn build_progress_payload(id: String, received: f64) -> EventPayload {
    download_progress(&DownloadProgress {
        id,
        received: nonneg_u64(received).unwrap_or(0),
    })
}

pub(crate) fn build_end_payload(
    id: String,
    state: &str,
    bytes: f64,
    error_code: Option<String>,
    numeric_code: Option<i32>,
    message: Option<String>,
) -> Option<EventPayload> {
    let outcome = match state {
        "finished" => DownloadOutcome::Finished {
            bytes: nonneg_u64(bytes).unwrap_or(0),
        },
        "failed" => {
            let message = non_empty(message).unwrap_or_else(|| match numeric_code {
                Some(code) => format!("download failed (error {code})"),
                None => "download failed".to_owned(),
            });
            DownloadOutcome::Failed {
                code: non_empty(error_code),
                message,
            }
        }
        _ => return None,
    };
    Some(download_end(&DownloadEnd { id, outcome }))
}

pub(crate) fn build_reply_payload(
    request_id: Option<&str>,
    ok: bool,
    message: Option<String>,
) -> Option<EventPayload> {
    let id = parse_request_id(request_id)?;
    let result = if ok {
        Ok(serde_json::Value::Null)
    } else {
        Err(non_empty(message).unwrap_or_else(|| "WebView download request failed".to_owned()))
    };
    Some(reply(id, result))
}
