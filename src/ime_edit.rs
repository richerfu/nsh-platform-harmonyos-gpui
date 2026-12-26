//! Pure UTF-16/UTF-8 IME preedit splicing helpers shared between `text_input`,
//! `key_focus`, and host unit tests.

use std::ops::Range;

use nsh_core::text_edit::{byte_to_utf16, utf16_len};

/// Outcome of splicing a UTF-16 `range` (relative to the whole displayed string,
/// where the active preedit occupies `marked_start_utf16..marked_end_utf16`)
/// inside the active preedit `marked`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SplicedPreedit {
    pub(crate) text: String,
    /// Caret byte offset inside `text`.
    pub(crate) cursor_byte: usize,
    /// Optional target clause byte range inside `text`.
    pub(crate) target_bytes: Option<(usize, usize)>,
    /// Selection range in UTF-16 units relative to `text`.
    pub(crate) selected_utf16: Range<usize>,
}

/// Converts a UTF-16 offset to a UTF-8 byte boundary, flooring to the start of
/// the character if `units` lands inside a surrogate pair.
fn utf16_to_byte_floor(s: &str, units: usize) -> usize {
    let mut at = 0;
    for (i, c) in s.char_indices() {
        let len = c.len_utf16();
        if at + len > units {
            return i;
        }
        at += len;
    }
    s.len()
}

/// Converts a UTF-16 offset to a UTF-8 byte boundary, advancing past the
/// character if `units` lands inside a surrogate pair.
fn utf16_to_byte_ceil(s: &str, units: usize) -> usize {
    let mut at = 0;
    for (i, c) in s.char_indices() {
        if at >= units {
            return i;
        }
        at += c.len_utf16();
    }
    s.len()
}

/// Attempts to splice `(range_utf16, replacement, selected_utf16)` strictly
/// within an active preedit string `marked` occupying
/// `marked_start_utf16..marked_start_utf16 + utf16_len(marked)`.
///
/// Returns `Some(SplicedPreedit)` if `range_utf16` falls within the active
/// preedit bounds, or `None` if it reaches outside the marked range.
pub(crate) fn splice_preedit(
    marked: &str,
    marked_start_utf16: usize,
    range_utf16: Range<usize>,
    replacement: &str,
    selected_utf16: Option<Range<usize>>,
) -> Option<SplicedPreedit> {
    let marked_len_u16 = utf16_len(marked);
    let marked_end_utf16 = marked_start_utf16 + marked_len_u16;
    let s = range_utf16.start.min(range_utf16.end);
    let e = range_utf16.start.max(range_utf16.end);
    if s < marked_start_utf16 || e > marked_end_utf16 {
        return None;
    }
    let rel_s_u16 = s - marked_start_utf16;
    let rel_e_u16 = e - marked_start_utf16;
    let (byte_s, byte_e) = if rel_s_u16 == rel_e_u16 {
        let pos = utf16_to_byte_ceil(marked, rel_s_u16);
        (pos, pos)
    } else {
        let bs = utf16_to_byte_floor(marked, rel_s_u16);
        let be = utf16_to_byte_ceil(marked, rel_e_u16).max(bs);
        (bs, be)
    };

    let mut next = String::with_capacity(marked.len() - (byte_e - byte_s) + replacement.len());
    next.push_str(&marked[..byte_s]);
    next.push_str(replacement);
    next.push_str(&marked[byte_e..]);

    let (cursor_byte, target_bytes, sel_u16) = match selected_utf16 {
        Some(sel) => {
            let sel_s = utf16_to_byte_ceil(replacement, sel.start.min(sel.end));
            let sel_e = utf16_to_byte_ceil(replacement, sel.start.max(sel.end)).max(sel_s);
            let abs_s = byte_s + sel_s;
            let abs_e = byte_s + sel_e;
            let u16_s = byte_to_utf16(&next, abs_s) as usize;
            let u16_e = byte_to_utf16(&next, abs_e) as usize;
            (
                abs_e,
                (abs_s < abs_e).then_some((abs_s, abs_e)),
                u16_s..u16_e,
            )
        }
        None => {
            let abs_pos = byte_s + replacement.len();
            let u16_pos = byte_to_utf16(&next, abs_pos) as usize;
            (abs_pos, None, u16_pos..u16_pos)
        }
    };

    Some(SplicedPreedit {
        text: next,
        cursor_byte,
        target_bytes,
        selected_utf16: sel_u16,
    })
}
