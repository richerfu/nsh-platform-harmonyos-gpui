use super::menu_wire::WireTrayIcon;

/// Encodes a tray icon `ImageSource` into a wire payload for `NativeDesktop.ets`.
/// SVGs are rasterized as 48×48 premultiplied RGBA white/black templates so the status bar
/// icon stays crisp against both dark and light desktop wallpapers.
pub(crate) fn build_tray_icon(
    source: Option<&nsh_core::ImageSource>,
    assets: &dyn nsh_engine::Assets,
) -> Option<WireTrayIcon> {
    use base64::Engine as _;
    const TRAY_SIDE: u32 = 48;
    const MAX_ENCODED_BYTES: usize = 2 << 20;

    let source = source?;
    let bytes: Vec<u8> = if let Some(data) = &source.data {
        data.as_ref().to_vec()
    } else if source.uri.starts_with("asset:/") {
        assets.read(&source.uri).ok()?
    } else if let Some(rest) = source.uri.strip_prefix("file://") {
        let decoded = percent_encoding::percent_decode_str(rest).decode_utf8_lossy();
        std::fs::read(decoded.as_ref()).ok()?
    } else if source.uri.starts_with('/') {
        std::fs::read(source.uri.as_ref()).ok()?
    } else {
        return None;
    };
    if bytes.is_empty() || bytes.len() > MAX_ENCODED_BYTES {
        return None;
    }

    if nsh_core::svg::sniff(&bytes) {
        let raster = nsh_core::svg::rasterize(&bytes, TRAY_SIDE).ok()?;
        let fitted = nsh_core::desktop::menu_icon::canvas(
            &raster.pixels,
            raster.width,
            raster.height,
            TRAY_SIDE,
        );
        let mut white = vec![0u8; fitted.len()];
        let mut black = vec![0u8; fitted.len()];
        for (idx, chunk) in fitted.as_chunks::<4>().0.iter().enumerate() {
            let a = chunk[3];
            let offset = idx * 4;
            white[offset..offset + 4].fill(a);
            black[offset + 3] = a;
        }
        return Some(WireTrayIcon {
            format: "rgba".into(),
            width: Some(TRAY_SIDE),
            height: Some(TRAY_SIDE),
            white_base64: Some(base64::engine::general_purpose::STANDARD.encode(white)),
            black_base64: Some(base64::engine::general_purpose::STANDARD.encode(black)),
            data_base64: None,
        });
    }

    Some(WireTrayIcon {
        format: "encoded".into(),
        width: None,
        height: None,
        white_base64: None,
        black_base64: None,
        data_base64: Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
    })
}
