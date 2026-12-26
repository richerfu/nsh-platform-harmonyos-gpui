//! HAP resources.
#[cfg(feature = "js")]
mod preload;

pub(crate) fn asset_path(uri: &str) -> Option<&str> {
    uri.strip_prefix("asset:/").filter(|path| valid_path(path))
}

pub(crate) fn valid_path(path: &str) -> bool {
    !path.contains(['\\', '\0']) && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

/// Normalizes a `nsh.devUrl` launch parameter (`http://127.0.0.1:8790` or
/// `ws://127.0.0.1:8790/ws`) into the WebSocket URL [`nsh_dev::DevClient`]
/// expects.
#[cfg_attr(not(feature = "dev"), allow(dead_code))]
pub(crate) fn normalize_dev_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (scheme, rest) = if let Some(rest) = trimmed.strip_prefix("ws://") {
        ("ws://", rest)
    } else if let Some(rest) = trimmed.strip_prefix("wss://") {
        ("wss://", rest)
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        ("ws://", rest)
    } else {
        ("wss://", trimmed.strip_prefix("https://")?)
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() {
        return None;
    }
    let path_start = rest.find('/');
    let suffix = match path_start {
        None => format!("{rest}/ws"),
        Some(idx) if rest[idx..].is_empty() || &rest[idx..] == "/" => {
            format!("{}/ws", &rest[..idx])
        }
        Some(_) => rest.to_owned(),
    };
    Some(format!("{scheme}{suffix}"))
}

/// Whether `bytes` are QuickJS bytecode (NSH's compiled bundles) rather than
/// source: bytecode starts with its format's version byte, which
/// `nsh_engine::BYTECODE_VERSION` names (`…/bc<N>/…`); source text never
/// starts with a control character.
#[cfg(feature = "js")]
fn is_bytecode(bytes: &[u8]) -> bool {
    let version = nsh_engine::BYTECODE_VERSION
        .split('/')
        .find_map(|part| part.strip_prefix("bc")?.parse::<u8>().ok());
    version.is_some_and(|version| bytes.first() == Some(&version))
}

/// Reads an entry and its manifest, capabilities, source maps and static imports.
///
/// # Safety
/// The bytes must come from the host's trusted HAP resources and any bytecode
/// must have been compiled for this runtime.
#[cfg(feature = "js")]
pub(crate) unsafe fn entry(
    bytes: Vec<u8>,
    name: &str,
    read: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<nsh_engine::Bundle, String> {
    use nsh_engine::Bundle;
    let mut bundle = if is_bytecode(&bytes) {
        // SAFETY: the caller guarantees the origin and bytecode version.
        unsafe { Bundle::bytecode(bytes) }
    } else {
        Bundle::source(String::from_utf8(bytes).map_err(|_| "source resource must be UTF-8")?)
    };
    preload::preload_entry(&mut bundle, name, read)?;
    Ok(bundle)
}

/// Loads a split module on demand, scoped to the entry's rawfile directory.
#[cfg(feature = "js")]
pub(crate) fn read_chunk(
    id: &str,
    mut read: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<nsh_engine::Chunk, String> {
    if !preload::valid_chunk_name(id) {
        return Err("expected a chunk file name".into());
    }
    let code = String::from_utf8(read(id)?).map_err(|_| "chunk source must be UTF-8")?;
    let mut chunk = nsh_engine::Chunk::source(id.to_owned(), code);
    if let Ok(bytes) = read(&format!("{id}.map"))
        && let Ok(map) = String::from_utf8(bytes)
        && !map.is_empty()
    {
        chunk.source_map = Some(map.into());
    }
    Ok(chunk)
}

#[cfg(test)]
mod tests {
    #[test]
    fn rawfile_paths_stay_inside_the_asset_directory() {
        assert_eq!(
            super::asset_path("asset:/icons/图标.png"),
            Some("icons/图标.png")
        );
        for uri in [
            "",
            "asset:/",
            "asset://app.json",
            "asset:/../bundle.js",
            "asset:/images/./logo",
            "asset:/fonts/../../secret",
            "asset:/a\\b",
            "asset:/a\0b",
            "file:/etc/passwd",
        ] {
            assert_eq!(super::asset_path(uri), None, "{uri:?}");
        }
    }

    #[test]
    fn dev_url_override_normalizes_http_and_ws_urls() {
        assert_eq!(
            super::normalize_dev_url("http://127.0.0.1:8790").as_deref(),
            Some("ws://127.0.0.1:8790/ws")
        );
        assert_eq!(
            super::normalize_dev_url("http://127.0.0.1:8790/").as_deref(),
            Some("ws://127.0.0.1:8790/ws")
        );
        assert_eq!(
            super::normalize_dev_url("https://dev.example.com:8443").as_deref(),
            Some("wss://dev.example.com:8443/ws")
        );
        assert_eq!(
            super::normalize_dev_url("ws://127.0.0.1:8790/ws").as_deref(),
            Some("ws://127.0.0.1:8790/ws")
        );
        assert_eq!(
            super::normalize_dev_url("ws://127.0.0.1:8790").as_deref(),
            Some("ws://127.0.0.1:8790/ws")
        );
        assert_eq!(super::normalize_dev_url(""), None);
        assert_eq!(super::normalize_dev_url("ftp://127.0.0.1:8790"), None);
    }

    #[cfg(feature = "js")]
    #[test]
    fn shared_hap_entry_and_lazy_chunks_use_same_resource_policy() {
        fn read(path: &str) -> Result<Vec<u8>, String> {
            match path {
                "app.json" => Ok(br#"{"id":"example.app","entryChunks":["index.js"]}"#.to_vec()),
                "index.js" | "lazy.js" => Ok(b"export default 1".to_vec()),
                "lazy.js.map" => Ok(b"{}".to_vec()),
                _ => Err("absent".into()),
            }
        }
        // SAFETY: an in-memory source fixture, no executable bytecode.
        let bundle =
            unsafe { super::entry(b"export default 0".to_vec(), "bundle.js", read) }.unwrap();
        assert_eq!(bundle.app_id.as_deref(), Some("example.app"));
        assert_eq!(bundle.chunks.len(), 1);
        let chunk = super::read_chunk("lazy.js", read).unwrap();
        assert!(chunk.source_map.is_some());
        assert!(
            super::read_chunk("../lazy.js", |_| panic!("invalid name reached the reader")).is_err()
        );
    }
}
