//! Pure filter-formatting, path-validation, and descriptor-reading helpers for
//! HarmonyOS pickers and file requests.

use std::path::{Path, PathBuf};

const MAX_OHOS_FILTER_ITEMS: usize = 100;
const MAX_OHOS_SUFFIX_LEN: usize = 255;

fn sanitize_ohos_suffix(ext: &str) -> Option<String> {
    let clean = ext.trim().trim_start_matches('.');
    if clean.is_empty()
        || clean.contains('|')
        || clean.contains(',')
        || clean.chars().any(char::is_whitespace)
    {
        return None;
    }
    let dotted = format!(".{clean}");
    (dotted.len() <= MAX_OHOS_SUFFIX_LEN).then_some(dotted)
}

/// Formats `FileFilter` entries for HarmonyOS `DocumentSelectOptions.fileSuffixFilters`
/// (`"Description|.ext1,.ext2"`), enforcing the SDK's 100-element cap and
/// individual suffix validity (`<= 255` bytes, deduplicated).
pub(crate) fn format_ohos_open_filters(
    filters: &[nsh_core::file_dialog::FileFilter],
) -> Vec<String> {
    let mut out = Vec::new();
    for filter in filters {
        if out.len() >= MAX_OHOS_FILTER_ITEMS {
            break;
        }
        let mut suffixes: Vec<String> = Vec::new();
        for ext in &filter.extensions {
            if let Some(dotted) = sanitize_ohos_suffix(ext)
                && !suffixes.contains(&dotted)
            {
                suffixes.push(dotted);
            }
        }
        if suffixes.is_empty() {
            continue;
        }
        let joined = suffixes.join(",");
        let name = filter.name.replace('|', " ");
        let trimmed = name.trim();
        if trimmed.is_empty() {
            out.push(joined);
        } else {
            out.push(format!("{trimmed}|{joined}"));
        }
    }
    out
}

/// Formats `FileFilter` entries for HarmonyOS `DocumentSaveOptions.fileSuffixChoices`
/// (one `"Description|.ext"` option per suffix), capped to 100 elements.
pub(crate) fn format_ohos_save_choices(
    filters: &[nsh_core::file_dialog::FileFilter],
) -> Vec<String> {
    let mut out = Vec::new();
    for filter in filters {
        let name = filter.name.replace('|', " ");
        let trimmed = name.trim();
        let mut seen: Vec<String> = Vec::new();
        for ext in &filter.extensions {
            if out.len() >= MAX_OHOS_FILTER_ITEMS {
                return out;
            }
            let Some(dotted) = sanitize_ohos_suffix(ext) else {
                continue;
            };
            if seen.contains(&dotted) {
                continue;
            }
            seen.push(dotted.clone());
            if trimmed.is_empty() {
                out.push(dotted);
            } else {
                out.push(format!("{trimmed}|{dotted}"));
            }
        }
    }
    out
}

/// Validates that a file path passed to `OpenPath`, `RevealPath`, or
/// `MoveToTrash` is non-empty, absolute (or already a URI), and exists on disk.
pub(crate) fn validate_existing_file_request_path(path: &Path) -> Result<(), String> {
    let raw = path.to_string_lossy();
    if raw.is_empty() {
        return Err("path must not be empty".into());
    }
    if raw.contains("://") {
        return Ok(());
    }
    if !path.is_absolute() {
        return Err(format!("path must be absolute: {}", path.display()));
    }
    if !path.exists() {
        return Err(format!("path does not exist: {}", path.display()));
    }
    Ok(())
}

/// Parses the JSON array of chosen paths returned by ArkTS file dialogs.
pub(crate) fn parse_file_request_paths(files: Option<&str>) -> Vec<PathBuf> {
    let Some(raw) = files.filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let Ok(list) = serde_json::from_str::<Vec<String>>(raw) else {
        return Vec::new();
    };
    list.into_iter()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// An opened file descriptor retained from HarmonyOS picker callbacks.
#[cfg(unix)]
pub(crate) struct PickedHandle {
    descriptor: std::os::fd::OwnedFd,
    pub(crate) name: String,
    pub(crate) mime: Option<String>,
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
}

/// Duplicates `fd` synchronously so Rust owns an independent descriptor after
/// ArkTS closes its `fs.File` in `finally`.
#[cfg(unix)]
pub(crate) fn retain_picked_fd(
    fd: i32,
    name: String,
    mime: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
) -> std::io::Result<PickedHandle> {
    if fd < 0 {
        return Err(std::io::Error::other("invalid picked descriptor"));
    }
    // SAFETY: the caller keeps `fd` alive until this synchronous call returns.
    let descriptor = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()?;
    Ok(PickedHandle {
        descriptor,
        name,
        mime,
        width,
        height,
    })
}

#[cfg(unix)]
const MAX_PICKED_IMAGE_BYTES: u64 = 64 << 20;

#[cfg(unix)]
const PICKED_READ_CHUNK: usize = 64 * 1024;

#[cfg(unix)]
fn read_bounded_file<R: std::io::Read>(
    reader: &mut R,
    name: String,
    limit: u64,
    modified: Option<std::time::SystemTime>,
    mut known_regular_size: impl FnMut(&R) -> Option<u64>,
) -> Option<nsh_core::picker::PickedFile> {
    if let Some(len) = known_regular_size(reader)
        && len > limit
    {
        let mut picked = nsh_core::picker::PickedFile::too_large(name, "", len);
        picked.last_modified = modified;
        return Some(picked);
    }

    let mut chunk = [0u8; PICKED_READ_CHUNK];
    let mut total: u64 = 0;
    let mut bytes: Option<Vec<u8>> = Some(Vec::new());
    let mut sniffed_mime: Option<&'static str> = None;

    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        let next_total = total.saturating_add(n as u64);
        if let Some(buf) = bytes.as_mut() {
            if next_total <= limit {
                buf.extend_from_slice(&chunk[..n]);
                total = next_total;
                continue;
            }
            sniffed_mime = if !buf.is_empty() {
                nsh_core::picker::sniff(buf).or_else(|| nsh_core::picker::sniff(&chunk[..n]))
            } else {
                nsh_core::picker::sniff(&chunk[..n])
            };
            bytes = None;
            total = next_total;
            if let Some(len) = known_regular_size(reader)
                && len > limit
            {
                total = len.max(total);
                break;
            }
        } else {
            total = next_total;
        }
    }

    let mut picked = match bytes {
        Some(data) => {
            let mut picked = nsh_core::picker::PickedFile::default();
            picked.name = name;
            picked.data = data.into();
            picked
        }
        None => nsh_core::picker::PickedFile::too_large(name, sniffed_mime.unwrap_or(""), total),
    };
    picked.last_modified = modified;
    Some(picked)
}

/// Reads picked regular files from duplicated descriptors, checking file size
/// BEFORE reading bytes into RAM so oversized files return `PickedFile::too_large`.
#[cfg(unix)]
pub(crate) fn read_picked_files(
    handles: Vec<PickedHandle>,
    request: &nsh_core::picker::FilePickRequest,
) -> Vec<nsh_core::picker::PickedFile> {
    use std::fs::File;
    let max_count = request.limit.clamp(1, nsh_core::picker::MAX_PICKED) as usize;
    let size_limit = request.size_limit();
    let raw = handles
        .into_iter()
        .take(max_count)
        .filter_map(|handle| {
            let mut file = File::from(handle.descriptor);
            let metadata = file.metadata().ok();
            let modified = metadata.as_ref().and_then(|m| m.modified().ok());
            let initial_regular_len = metadata.as_ref().filter(|m| m.is_file()).map(|m| m.len());
            let mut first_check = true;
            read_bounded_file(&mut file, handle.name, size_limit, modified, |file| {
                if first_check {
                    first_check = false;
                    initial_regular_len
                } else {
                    file.metadata()
                        .ok()
                        .filter(|m| m.is_file())
                        .map(|m| m.len())
                }
            })
        })
        .collect();
    nsh_core::picker::finish_files(request, raw)
}

/// Reads picked images (already EXIF-oriented / downscaled / transcoded when
/// needed by ArkTS `NativePicker.ets`) from duplicated descriptors.
#[cfg(unix)]
pub(crate) fn read_picked_images(
    handles: Vec<PickedHandle>,
    request: &nsh_core::picker::PickRequest,
) -> Vec<nsh_core::picker::PickedFile> {
    use std::{fs::File, io::Read as _};
    let limit = request.limit.clamp(1, nsh_core::picker::MAX_PICKED) as usize;
    let raw = handles
        .into_iter()
        .take(limit)
        .filter_map(|handle| {
            let file = File::from(handle.descriptor);
            let metadata = file.metadata().ok();
            if metadata
                .as_ref()
                .is_some_and(|m| m.is_file() && m.len() > MAX_PICKED_IMAGE_BYTES)
            {
                return None;
            }
            let modified = metadata.and_then(|m| m.modified().ok());
            let mut bytes = Vec::new();
            if file
                .take(MAX_PICKED_IMAGE_BYTES + 1)
                .read_to_end(&mut bytes)
                .is_err()
                || bytes.len() as u64 > MAX_PICKED_IMAGE_BYTES
            {
                return None;
            }
            let mime = handle
                .mime
                .as_deref()
                .filter(|m| !m.is_empty())
                .or_else(|| nsh_core::picker::sniff(&bytes))
                .unwrap_or("");
            let mut picked = nsh_core::picker::PickedFile::new(handle.name, mime, bytes.into());
            if let (Some(w), Some(h)) = (handle.width, handle.height) {
                picked.size = nsh_core::Size::new(
                    nsh_core::geometry::DevicePixels(w as i32),
                    nsh_core::geometry::DevicePixels(h as i32),
                );
            }
            picked.last_modified = modified;
            Some(picked)
        })
        .collect();
    nsh_core::picker::finish(request, raw)
}

#[cfg(target_env = "ohos")]
impl PickedHandle {
    #[cfg(feature = "camera")]
    pub(crate) fn into_file(self) -> std::fs::File {
        self.descriptor.into()
    }
    #[cfg(feature = "photos")]
    pub(crate) fn into_parts(self) -> (std::os::fd::OwnedFd, String) {
        (self.descriptor, self.name)
    }
}
