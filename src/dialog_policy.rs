//! Pure NSH dialog button-safety, input editing, and theme-token resolution
//! rules shared between the OHOS GPUI surface and host-side unit tests.

use std::ops::Range;

use nsh_core::{Color, DialogButton, DialogButtonStyle, DialogInput, color::Hsla};

/// Resolved RGBA (`0xRRGGBBAA`) theme overrides for dialogs, edit menus, and
/// chrome menus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DialogThemeColors {
    pub(crate) surface: Option<Color>,
    pub(crate) footer: Option<Color>,
    pub(crate) border: Option<Color>,
    pub(crate) title: Option<Color>,
    pub(crate) message: Option<Color>,
    pub(crate) button: Option<Color>,
    pub(crate) button_foreground: Option<Color>,
    pub(crate) destructive: Option<Color>,
    pub(crate) destructive_foreground: Option<Color>,
    pub(crate) hover: Option<Color>,
}

/// The action Return/Enter chooses in an alert: the last `"default"` action
/// (`nsh_core::dialog_default_button`), never cancel or destructive.
pub(crate) fn default_button_index(buttons: &[DialogButton]) -> Option<usize> {
    nsh_core::dialog_default_button(buttons)
}

/// The button that receives initial keyboard focus in an alert or sheet
/// without a text field: the last `"default"` button, else the last
/// `"cancel"` button, never a `"destructive"` button.
pub(crate) fn initial_focus_button_index(buttons: &[DialogButton]) -> Option<usize> {
    default_button_index(buttons).or_else(|| {
        buttons
            .iter()
            .rposition(|button| button.style == DialogButtonStyle::Cancel)
    })
}

fn pick_token_hsla(tokens: &nsh_core::element::Tokens, names: &[&str], dark: bool) -> Option<Hsla> {
    names
        .iter()
        .find_map(|name| tokens.color(name))
        .map(|value| if dark { value.dark } else { value.light })
}

/// Resolves NSH dialog & menu colors from the app's design tokens when the app
/// has customized its theme. Apps using the default NSH theme return `None` so
/// controls keep the built-in host palette.
pub(crate) fn resolve_dialog_theme(
    tokens: Option<&nsh_core::element::Tokens>,
    dark: bool,
) -> Option<DialogThemeColors> {
    let tokens = tokens?;
    let themed = nsh_base::tokens_of(None).is_ok_and(|default| *tokens != default);
    if !themed {
        return None;
    }
    let surface_hsla = pick_token_hsla(tokens, &["popover", "card", "background"], dark);
    let footer_hsla = pick_token_hsla(tokens, &["muted", "secondary", "background"], dark);
    let border_hsla = pick_token_hsla(tokens, &["border"], dark);
    let title_hsla = pick_token_hsla(
        tokens,
        &["popover-foreground", "card-foreground", "foreground"],
        dark,
    );
    let message_hsla = pick_token_hsla(tokens, &["muted-foreground"], dark);
    let button_hsla = pick_token_hsla(tokens, &["primary"], dark).filter(|color| {
        // Keep host button accent if the theme's primary fails WCAG 3:1
        // against the alert surface (e.g. near-black primary on dark surface).
        surface_hsla.is_none_or(|surface| color.contrast_ratio(surface) >= 3.0)
    });
    let button_fg_hsla = button_hsla.and_then(|bg| {
        pick_token_hsla(tokens, &["primary-foreground"], dark)
            .filter(|fg| fg.contrast_ratio(bg) >= 3.0)
    });
    let destructive_hsla = pick_token_hsla(tokens, &["destructive"], dark);
    let destructive_fg_hsla = destructive_hsla.and_then(|bg| {
        pick_token_hsla(tokens, &["destructive-foreground"], dark)
            .filter(|fg| fg.contrast_ratio(bg) >= 3.0)
    });
    let hover_hsla = pick_token_hsla(tokens, &["accent"], dark);

    let colors = DialogThemeColors {
        surface: surface_hsla.map(Color::from),
        footer: footer_hsla.map(Color::from),
        border: border_hsla.map(Color::from),
        title: title_hsla.map(Color::from),
        message: message_hsla.map(Color::from),
        button: button_hsla.map(Color::from),
        button_foreground: button_fg_hsla.map(Color::from),
        destructive: destructive_hsla.map(Color::from),
        destructive_foreground: destructive_fg_hsla.map(Color::from),
        hover: hover_hsla.map(Color::from),
    };
    (colors.surface.is_some()
        || colors.footer.is_some()
        || colors.border.is_some()
        || colors.title.is_some()
        || colors.message.is_some()
        || colors.button.is_some()
        || colors.destructive.is_some()
        || colors.hover.is_some())
    .then_some(colors)
}

/// Editable single-line text state for `AlertDialogRequest::input`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DialogInputState {
    pub(crate) value: String,
    pub(crate) placeholder: String,
    /// Byte range (`start..end`, `start <= end`) in `value`.
    pub(crate) selection: Range<usize>,
    /// Caret side of `selection` (`true` = `selection.end`, `false` = `selection.start`).
    pub(crate) caret_at_end: bool,
    /// Active IME preedit text inserted transiently at `selection.start`.
    pub(crate) marked: Option<String>,
    /// Marked range within `value` (byte offsets) while composing.
    pub(crate) marked_range: Option<Range<usize>>,
    pub(crate) required: bool,
}

impl DialogInputState {
    pub(crate) fn from_request(input: &DialogInput) -> Self {
        let value = sanitize_single_line(&input.text);
        let len = value.len();
        let selection = if input.select_all && len > 0 {
            0..len
        } else {
            len..len
        };
        Self {
            value,
            placeholder: input.placeholder.clone().unwrap_or_default(),
            selection,
            caret_at_end: true,
            marked: None,
            marked_range: None,
            required: input.required,
        }
    }

    pub(crate) fn button_enabled(&self, style: DialogButtonStyle) -> bool {
        !self.required || !self.value.is_empty() || style == DialogButtonStyle::Cancel
    }

    pub(crate) fn caret(&self) -> usize {
        if self.caret_at_end {
            self.selection.end
        } else {
            self.selection.start
        }
    }

    pub(crate) fn has_selection(&self) -> bool {
        self.selection.start < self.selection.end
    }

    pub(crate) fn selected_text(&self) -> &str {
        &self.value[self.selection.clone()]
    }

    pub(crate) fn select_all(&mut self) {
        self.unmark();
        self.selection = 0..self.value.len();
        self.caret_at_end = true;
    }

    pub(crate) fn clear_marked_text(&mut self) {
        if let Some(range) = self.marked_range.take() {
            let clamped = clamp_range(&self.value, range);
            self.value.replace_range(clamped.clone(), "");
            self.selection = clamped.start..clamped.start;
            self.caret_at_end = true;
        }
        self.marked = None;
    }

    pub(crate) fn unmark(&mut self) {
        self.marked = None;
        self.marked_range = None;
    }

    pub(crate) fn insert(&mut self, text: &str) {
        let clean = sanitize_single_line(text);
        self.clear_marked_text();
        let range = clamp_range(&self.value, self.selection.clone());
        self.value.replace_range(range.clone(), &clean);
        let pos = range.start + clean.len();
        self.selection = pos..pos;
        self.caret_at_end = true;
    }

    pub(crate) fn replace_utf16(&mut self, range_utf16: Option<Range<usize>>, text: &str) {
        let clean = sanitize_single_line(text);
        let byte_range = match range_utf16.clone() {
            Some(r) => utf16_to_byte_range(&self.value, r),
            None => self
                .marked_range
                .clone()
                .map(|r| clamp_range(&self.value, r))
                .unwrap_or_else(|| clamp_range(&self.value, self.selection.clone())),
        };
        if text.is_empty()
            && range_utf16.is_some()
            && let Some(mr) = self.marked_range.clone()
            && byte_range.start >= mr.start
            && byte_range.end <= mr.end
        {
            self.value.replace_range(byte_range.clone(), "");
            let removed = byte_range.end - byte_range.start;
            let new_end = mr.end.saturating_sub(removed);
            if new_end > mr.start {
                self.marked_range = Some(mr.start..new_end);
                self.marked = Some(self.value[mr.start..new_end].to_owned());
            } else {
                self.marked = None;
                self.marked_range = None;
            }
            self.selection = byte_range.start..byte_range.start;
            self.caret_at_end = true;
            return;
        }
        self.marked = None;
        self.marked_range = None;
        self.value.replace_range(byte_range.clone(), &clean);
        let pos = byte_range.start + clean.len();
        self.selection = pos..pos;
        self.caret_at_end = true;
    }

    pub(crate) fn replace_and_mark_utf16(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        selected_utf16: Option<Range<usize>>,
    ) {
        let clean = sanitize_single_line(text);
        let byte_range = match range_utf16 {
            Some(r) => utf16_to_byte_range(&self.value, r),
            None => self
                .marked_range
                .clone()
                .map(|r| clamp_range(&self.value, r))
                .unwrap_or_else(|| clamp_range(&self.value, self.selection.clone())),
        };
        self.value.replace_range(byte_range.clone(), &clean);
        let start = byte_range.start;
        let end = start + clean.len();
        if clean.is_empty() {
            self.marked = None;
            self.marked_range = None;
            self.selection = start..start;
            self.caret_at_end = true;
        } else {
            self.marked = Some(clean.clone());
            self.marked_range = Some(start..end);
            self.selection = match selected_utf16 {
                Some(sel) => {
                    let rel = utf16_to_byte_range(&clean, sel);
                    (start + rel.start)..(start + rel.end)
                }
                None => end..end,
            };
            self.caret_at_end = true;
        }
    }

    pub(crate) fn backspace(&mut self) -> bool {
        if self.marked_range.is_some() {
            self.clear_marked_text();
            return true;
        }
        if self.has_selection() {
            let range = clamp_range(&self.value, self.selection.clone());
            self.value.replace_range(range.clone(), "");
            self.selection = range.start..range.start;
            self.caret_at_end = true;
            return true;
        }
        let caret = self.caret();
        if caret == 0 {
            return false;
        }
        let prev = prev_char_boundary(&self.value, caret);
        self.value.replace_range(prev..caret, "");
        self.selection = prev..prev;
        self.caret_at_end = true;
        true
    }

    pub(crate) fn delete_forward(&mut self) -> bool {
        if self.marked_range.is_some() {
            self.clear_marked_text();
            return true;
        }
        if self.has_selection() {
            let range = clamp_range(&self.value, self.selection.clone());
            self.value.replace_range(range.clone(), "");
            self.selection = range.start..range.start;
            self.caret_at_end = true;
            return true;
        }
        let caret = self.caret();
        if caret >= self.value.len() {
            return false;
        }
        let next = next_char_boundary(&self.value, caret);
        self.value.replace_range(caret..next, "");
        self.selection = caret..caret;
        self.caret_at_end = true;
        true
    }

    pub(crate) fn move_left(&mut self, extend: bool) {
        self.unmark();
        if !extend && self.has_selection() {
            self.selection = self.selection.start..self.selection.start;
            self.caret_at_end = true;
            return;
        }
        let anchor = if self.caret_at_end {
            self.selection.start
        } else {
            self.selection.end
        };
        let next = prev_char_boundary(&self.value, self.caret());
        self.set_caret(anchor, next, extend);
    }

    pub(crate) fn move_right(&mut self, extend: bool) {
        self.unmark();
        if !extend && self.has_selection() {
            self.selection = self.selection.end..self.selection.end;
            self.caret_at_end = true;
            return;
        }
        let anchor = if self.caret_at_end {
            self.selection.start
        } else {
            self.selection.end
        };
        let next = next_char_boundary(&self.value, self.caret());
        self.set_caret(anchor, next, extend);
    }

    pub(crate) fn move_home(&mut self, extend: bool) {
        self.unmark();
        let anchor = if self.caret_at_end {
            self.selection.start
        } else {
            self.selection.end
        };
        self.set_caret(anchor, 0, extend);
    }

    pub(crate) fn move_end(&mut self, extend: bool) {
        self.unmark();
        let anchor = if self.caret_at_end {
            self.selection.start
        } else {
            self.selection.end
        };
        let end = self.value.len();
        self.set_caret(anchor, end, extend);
    }

    fn set_caret(&mut self, anchor: usize, head: usize, extend: bool) {
        if !extend {
            self.selection = head..head;
            self.caret_at_end = true;
        } else if head >= anchor {
            self.selection = anchor..head;
            self.caret_at_end = true;
        } else {
            self.selection = head..anchor;
            self.caret_at_end = false;
        }
    }

    pub(crate) fn set_caret_byte(&mut self, byte_idx: usize, extend: bool) {
        self.unmark();
        let head = clamp_range(&self.value, byte_idx..byte_idx).start;
        let anchor = if self.caret_at_end {
            self.selection.start
        } else {
            self.selection.end
        };
        self.set_caret(anchor, head, extend);
    }

    pub(crate) fn select_bytes(&mut self, anchor: usize, head: usize) {
        self.unmark();
        let a = clamp_range(&self.value, anchor..anchor).start;
        let h = clamp_range(&self.value, head..head).start;
        if h >= a {
            self.selection = a..h;
            self.caret_at_end = true;
        } else {
            self.selection = h..a;
            self.caret_at_end = false;
        }
    }

    pub(crate) fn byte_to_utf16_offset(&self, byte_idx: usize) -> usize {
        byte_to_utf16(&self.value, byte_idx)
    }

    pub(crate) fn utf16_range_to_bytes(&self, range_utf16: Range<usize>) -> Range<usize> {
        utf16_to_byte_range(&self.value, range_utf16)
    }

    pub(crate) fn selection_utf16(&self) -> Range<usize> {
        byte_to_utf16(&self.value, self.selection.start)
            ..byte_to_utf16(&self.value, self.selection.end)
    }

    pub(crate) fn marked_utf16(&self) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|r| byte_to_utf16(&self.value, r.start)..byte_to_utf16(&self.value, r.end))
    }

    pub(crate) fn utf16_len(&self) -> usize {
        self.value.encode_utf16().count()
    }

    pub(crate) fn set_selection_utf16(&mut self, range_utf16: Range<usize>) {
        self.selection = utf16_to_byte_range(&self.value, range_utf16);
        self.caret_at_end = true;
    }

    pub(crate) fn text_for_utf16_range(&self, range_utf16: Range<usize>) -> (String, Range<usize>) {
        let bytes = utf16_to_byte_range(&self.value, range_utf16);
        let adjusted =
            byte_to_utf16(&self.value, bytes.start)..byte_to_utf16(&self.value, bytes.end);
        (self.value[bytes].to_owned(), adjusted)
    }
}

fn sanitize_single_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    if i == 0 {
        return 0;
    }
    i -= 1;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    if i >= s.len() {
        return s.len();
    }
    i += 1;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn clamp_range(s: &str, r: Range<usize>) -> Range<usize> {
    let mut start = r.start.min(s.len());
    while start > 0 && !s.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = r.end.min(s.len()).max(start);
    while end < s.len() && !s.is_char_boundary(end) {
        end += 1;
    }
    start..end
}

fn byte_to_utf16(s: &str, byte_idx: usize) -> usize {
    let clamped = clamp_range(s, byte_idx..byte_idx).start;
    s[..clamped].encode_utf16().count()
}

fn utf16_to_byte_offset(s: &str, utf16_offset: usize) -> usize {
    let mut units = 0;
    for (byte_idx, ch) in s.char_indices() {
        if units >= utf16_offset {
            return byte_idx;
        }
        units += ch.len_utf16();
    }
    s.len()
}

fn utf16_to_byte_range(s: &str, range: Range<usize>) -> Range<usize> {
    let start = utf16_to_byte_offset(s, range.start);
    let end = utf16_to_byte_offset(s, range.end.max(range.start));
    start..end
}
