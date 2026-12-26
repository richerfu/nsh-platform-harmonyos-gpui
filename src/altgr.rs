//! AltGr detection for hardware keyboard events.
//!
//! On non-Apple layouts, AltGr is reported either as `Alt` alone or as
//! `Ctrl+Alt` while producing a printable character distinct from the base
//! key. Treating every `Ctrl+Alt` press as AltGr would falsely turn shortcuts
//! like `Ctrl+Alt+K` into character input and flip focus modality.

/// Returns `true` when the keystroke produced an AltGr character rather than
/// a modifier shortcut.
pub(crate) fn is_alt_graph(
    key: &str,
    key_char: Option<&str>,
    ctrl: bool,
    alt: bool,
    meta: bool,
    function: bool,
) -> bool {
    if meta || function || !alt {
        return false;
    }
    let Some(text) = key_char else {
        return false;
    };
    if text.is_empty() || text.chars().any(char::is_control) {
        return false;
    }
    let mut chars = text.chars();
    let Some(ch) = chars.next() else {
        return false;
    };
    if chars.next().is_some() {
        // Multi-character printable output under Alt / Ctrl+Alt is always
        // AltGr/dead-key text production.
        return true;
    }
    let mut key_chars = key.chars();
    match (key_chars.next(), key_chars.next()) {
        (Some(k), None) if k.is_ascii() => !ch.eq_ignore_ascii_case(&k),
        // Non-ASCII single char key (e.g. layout already reported `é` or `€` as
        // `key` and `key_char` while AltGr is held).
        (Some(k), None) if !k.is_ascii() => true,
        // Named keys (`enter`, `left`, `f1`, ...): only AltGr if Ctrl+Alt
        // explicitly produced a printable character.
        _ => ctrl,
    }
}
