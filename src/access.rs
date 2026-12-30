//! Accessibility: the views as AccessKit nodes in GPUI's accessibility
//! tree, with roles, names and states from the views' `ViewProps` and
//! text, and AccessKit's actions sent back as presses and accessibility
//! actions.
//!
//! GPUI builds one AccessKit tree per window, every frame while an
//! assistive technology is attached ([`gpui::Window::is_a11y_active`]),
//! and hands it to AccessKit's adapter for the platform (NSAccessibility on
//! macOS, UI Automation on Windows, AT-SPI on Linux), which compares it
//! with the last and raises the platform's events: nodes that came or
//! went, changed names and states, live regions, the focus. An element
//! with an id and a role pushes a node as it prepaints; the
//! [`crate::render::SurfaceElement`] is one (role [`ROLE`]), and the views
//! are its *synthetic children* ([`synthetic`]): nodes it adds after its
//! prepaint, with ids of nsh's choosing ([`node_id`]: the surface's key and
//! the view's node id, stable across frames, so AccessKit sees a changed
//! node rather than a new one). Nothing is kept between frames: the tree is
//! rebuilt ([`build`]) whenever the surface draws, and a batch applied while
//! a client is attached draws it again ([`batch_applied`]), so labels and
//! states that change nothing on screen still reach the tree.
//!
//! Which views are elements ([`part`]) and how they fold follows the
//! Windows and Linux backends: text views, labelled images, inputs,
//! scroll views, views with press handlers, labelled views and every view
//! with an `accessibilityRole` are elements; plain containers are looked
//! through; `accessibilityElementsHidden`, `importantForAccessibility:
//! "no-hide-descendants"`, `visibility: hidden` (as in a browser) and
//! screens below the top of a stack hide a whole subtree, its texts naming
//! nothing, `importantForAccessibility: "no"` / `accessible={false}` only
//! the view itself. Buttons, links, checkboxes, tabs, ... and
//! `accessible={true}` views group their content: texts, images and groups
//! inside them name the element ([`own_name`]); controls inside stay
//! elements.
//!
//! Each element gets a role ([`role_for`]), its name (AccessKit reads a
//! `Label`'s name from its value), its `accessibilityDescription` and
//! `accessibilityHint` (and a value text that is not a range's) as
//! description, its `testID` as author id (UIA's
//! `AutomationId`, `AXIdentifier`, AT-SPI's accessible id), its states
//! (disabled, selected, checked as toggled, expanded, busy), a range's
//! numeric value, a field's value ([`crate::text_input::accessible_value`]),
//! a scroll view's offsets, the live region it is in, and the actions it
//! takes: `Click` (its `activate` action, else a press), `Focus`,
//! `Increment` / `Decrement`, `Expand` / `Collapse`, `ShowContextMenu`
//! (`onContextMenu` with no pointer, else `longpress`), `SetValue`, custom actions (the other
//! `accessibilityActions`, by their labels), scrolling and
//! `ScrollIntoView`. The listeners are registered as the surface paints
//! ([`paint`]); each sends the action to the view's node by id, so a
//! request for a view that is gone does nothing.
//!
//! **The focus.** GPUI reports as focused the node of the element whose
//! focus handle is focused, and only elements it prepaints themselves can
//! be focusable: synthetic nodes cannot. So the element with the
//! accessibility focus (the focused text field, else the one
//! `AccessibilityFocus` named) is not a synthetic node but a real one: a
//! `div` that tracks the app view's focus handle, prepainted inside the
//! surface element at the element's bounds ([`prepaint`]), whose node takes
//! the element's description and subtree. While the app view has the
//! keyboard focus, assistive technologies are on that element. The
//! surface element registers its focus handle after it, so keys still go
//! to the surface.
//!
//! **Native components.** The elements of native components are GPUI's
//! own: those with an id and a role push their nodes under the surface's as
//! the surface element prepaints them, after the focus proxy. The surface's
//! node keeps them as children, after the views' ([`Built::plan_adopt`]): a node
//! of the frame that no node has as a child makes AccessKit's adapter
//! panic, and the host with it (#1347).
//!
//! A frame GPUI Fast draws again from the last one runs none of this: it
//! does again what building the tree did. From 0.1.14 on that keeps the
//! children [`synthetic`] gave the surface's node; before, it hung every
//! node pushed under the surface's off it again, the nested ones a second
//! time.
//!
//! Announcements (`announce`, [`announce`]) are a polite
//! live `Label` node added under the surface's: all three adapters read a
//! live node that appears.
//!
//! The environment's `screenReader` is GPUI's accessibility activation: an
//! assistive technology asked the window for its tree (on Windows any UI
//! Automation client does, on Linux the AT-SPI bus being enabled does).
//!
//! The OHOS adapter forwards clicks but has no binding for AccessKit
//! custom actions. Expose labeled action buttons as accessible siblings
//! so a reader can invoke them even on controls that flatten their children.
//! (A range's `SetValue` steps it with `increment` / `decrement`, as the
//! Windows backend does). The focus proxy reports a focus only while the
//! app view's focus handle is focused, and a host that also tracks that
//! handle on an element of its own makes GPUI report two focused nodes (a
//! debug assertion in GPUI).

use std::{
    cell::RefCell,
    hash::{Hash, Hasher},
    rc::Rc,
    sync::Arc,
};

use gpui::{
    A11ySubtreeBuilder, AnyElement, App, AvailableSpace, FocusHandle, InteractiveElement,
    IntoElement, StatefulInteractiveElement, Styled, Window,
    accesskit::{
        self, Action, ActionData, AriaCurrent, CustomAction, Invalid, Live, Node, Role, ScrollUnit,
        Toggled,
    },
    div, point, px, size,
};
use nsh_core::{
    Accessibility, AccessibilityCurrent, AccessibilityRole as AxRole, Checked, Command, EventKind,
    EventMask, LiveRegion, MountBatch, NodeId, ROOT_ID, ViewKind, geometry::Points,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    geom::Mat4,
    surface::Surface,
    view::{NshView, ViewState},
};

/// The role of the surface's own node, which the views' nodes hang off.
pub(crate) const ROLE: Role = Role::Group;

/// The text, the access and the kind of password of an input
/// ([`crate::text_input::accessible_value`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct FieldValue {
    /// The text (empty for secure fields: assistive technologies must not
    /// read it).
    pub(crate) text: String,
    /// The field cannot be edited.
    pub(crate) read_only: bool,
    /// A secure (password) field.
    pub(crate) password: bool,
}

/// Roles whose content folds into the name of an element that groups it.
fn is_content(role: Role) -> bool {
    matches!(
        role,
        Role::Label | Role::Heading | Role::Image | Role::Group | Role::Timer | Role::Status
    )
}

/// Roles that group their content (a button reads the text inside it).
fn groups_role(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::Link
            | Role::CheckBox
            | Role::RadioButton
            | Role::Switch
            | Role::Tab
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::ListBoxOption
            | Role::TreeItem
    )
}

/// Roles whose value is a range.
fn is_range(role: Role) -> bool {
    matches!(
        role,
        Role::Slider | Role::ProgressIndicator | Role::SpinButton | Role::ScrollBar
    )
}

/// Roles that take the keyboard focus.
fn focusable(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::Link
            | Role::TextInput
            | Role::PasswordInput
            | Role::SearchInput
            | Role::Slider
            | Role::CheckBox
            | Role::ComboBox
            | Role::MenuItem
            | Role::RadioButton
            | Role::SpinButton
            | Role::Switch
            | Role::Tab
            | Role::ListBoxOption
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::TreeItem
    )
}

/// How a view takes part in the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    /// Neither it nor its subtree is exposed.
    Hidden,
    /// A plain container: its elements belong to the element above.
    Flat,
    /// An element.
    Element(Role),
}

/// Views with press handlers are buttons.
fn is_pressable(events: EventMask) -> bool {
    events.contains(EventKind::Press) || events.contains(EventKind::LongPress)
}

/// The role of a view of `kind`, with press handlers or not; `None` for
/// plain containers.
pub(crate) fn role_for(a: &Accessibility, kind: ViewKind, pressable: bool) -> Option<Role> {
    if a.accessible == Some(false) {
        return None;
    }
    Some(match a.role {
        AxRole::None => match kind {
            ViewKind::Text => Role::Label,
            ViewKind::Input => Role::TextInput,
            ViewKind::Image if a.label.is_some() => Role::Image,
            _ if pressable => Role::Button,
            _ if a.label.is_some() || a.accessible == Some(true) => Role::Group,
            ViewKind::Scroll => Role::ScrollView,
            _ => return None,
        },
        AxRole::Button | AxRole::ImageButton | AxRole::KeyboardKey => Role::Button,
        AxRole::Link => Role::Link,
        AxRole::Search => Role::SearchInput,
        AxRole::Textbox => Role::TextInput,
        AxRole::Image => Role::Image,
        AxRole::Text => Role::Label,
        AxRole::Adjustable => Role::Slider,
        AxRole::Header => Role::Heading,
        AxRole::Summary | AxRole::Status => Role::Status,
        AxRole::Alert => Role::Alert,
        AxRole::Checkbox => Role::CheckBox,
        AxRole::Combobox => Role::ComboBox,
        AxRole::Menu => Role::Menu,
        AxRole::Menubar => Role::MenuBar,
        AxRole::Menuitem => Role::MenuItem,
        AxRole::Progressbar => Role::ProgressIndicator,
        AxRole::Radio => Role::RadioButton,
        AxRole::Radiogroup => Role::RadioGroup,
        AxRole::Scrollbar => Role::ScrollBar,
        AxRole::Spinbutton => Role::SpinButton,
        AxRole::Switch => Role::Switch,
        AxRole::Tab => Role::Tab,
        AxRole::Tablist => Role::TabList,
        AxRole::Timer => Role::Timer,
        AxRole::Toolbar => Role::Toolbar,
        AxRole::List => Role::List,
        AxRole::Grid => Role::Grid,
        AxRole::Table => Role::Table,
        AxRole::Row => Role::Row,
        AxRole::Cell => Role::Cell,
        AxRole::ColumnHeader => Role::ColumnHeader,
        AxRole::RowGroup => Role::RowGroup,
        AxRole::Listbox => Role::ListBox,
        AxRole::Option => Role::ListBoxOption,
        AxRole::Group => Role::Group,
        AxRole::Region => Role::Region,
        AxRole::Navigation => Role::Navigation,
        AxRole::Tree => Role::Tree,
        AxRole::TreeItem => Role::TreeItem,
        AxRole::MenuItemCheckbox => Role::MenuItemCheckBox,
        AxRole::MenuItemRadio => Role::MenuItemRadio,
        AxRole::Dialog => Role::Dialog,
        AxRole::AlertDialog => Role::AlertDialog,
        AxRole::TabPanel => Role::TabPanel,
    })
}

/// How the view of `s` takes part in the tree (its own state only).
pub(crate) fn part(s: &ViewState) -> Part {
    let a = &s.props.accessibility;
    // `visibility: hidden` takes the subtree out, as a browser does: what
    // is not drawn is not read either, nor part of a name.
    if s.concealed || s.style.hidden || a.hidden {
        return Part::Hidden;
    }
    match role_for(a, s.kind, is_pressable(s.events)) {
        Some(r) => Part::Element(r),
        None => Part::Flat,
    }
}

/// True when the element folds its content into its name.
fn groups(s: &ViewState, role: Role) -> bool {
    groups_role(role) || s.props.accessibility.accessible == Some(true)
}

/// The element `view` belongs to in the tree: itself when it is exposed,
/// else the element that folds it (or `None`, for the root, when it is in
/// no element); `Err` when it is hidden or detached.
pub(crate) fn exposed(view: &NshView) -> Result<Option<NshView>, ()> {
    let mut chain = Vec::new();
    let mut at = Some(view.clone());
    while let Some(v) = at {
        at = v.parent_view();
        if at.is_none() {
            // The root: it must be a surface's.
            if !v.attached() {
                return Err(());
            }
            break;
        }
        chain.push(v);
    }
    // From the top: the outermost grouping element folds everything
    // inside it but controls.
    let mut found: Option<NshView> = None;
    let mut folding = false;
    for v in chain.iter().rev() {
        let Some(s) = v.try_state() else {
            return Err(());
        };
        match part(&s) {
            Part::Hidden => return Err(()),
            Part::Flat => {}
            Part::Element(r) if folding && is_content(r) => {}
            Part::Element(r) => {
                found = Some(v.clone());
                folding = groups(&s, r);
            }
        }
    }
    Ok(found)
}

/// The name of an element: its `accessibilityLabel`, a text view's text,
/// else (for elements that group their content) the texts and labels
/// inside it.
fn own_name(view: &NshView, s: &ViewState, role: Option<Role>) -> Option<String> {
    if let Some(label) = &s.props.accessibility.label {
        return Some(label.to_string());
    }
    if let Some(t) = &s.text {
        // Hidden runs are not read.
        return Some(t.text.visible_text().into_owned());
    }
    if !role.is_some_and(|r| groups(s, r)) {
        return None;
    }
    let mut name = String::new();
    content_name(view, &mut name);
    (!name.is_empty()).then_some(name)
}

/// The longest name gathered from content.
const MAX_NAME: usize = 1000;

/// Appends the texts and labels of `view`'s content to `out`.
fn content_name(view: &NshView, out: &mut String) {
    view.with_children(|kids| {
        for child in kids {
            if out.len() >= MAX_NAME {
                return;
            }
            let Some(s) = child.try_state() else { continue };
            let own = match part(&s) {
                Part::Hidden => continue,
                // Controls inside are elements of their own.
                Part::Element(r) if !is_content(r) => continue,
                _ => s
                    .props
                    .accessibility
                    .label
                    .as_deref()
                    .map(std::borrow::Cow::Borrowed)
                    .or_else(|| s.text.as_ref().map(|t| t.text.visible_text())),
            };
            match own {
                Some(text) => {
                    let text = text.trim();
                    if !text.is_empty() {
                        if !out.is_empty() {
                            out.push(' ');
                        }
                        out.push_str(text);
                    }
                }
                None => {
                    drop(s);
                    content_name(child, out);
                }
            }
        }
    });
}

/// The description: a value that is not a range's, the description and
/// the hint.
pub(crate) fn help_of(a: &Accessibility, role: Role) -> Option<String> {
    let value_text = a
        .value
        .as_ref()
        .and_then(|v| v.text.as_deref())
        .filter(|_| !is_range(role));
    a.help_text(value_text)
}

/// A range's minimum, maximum and current value, or `None` when the
/// element has no range.
pub(crate) fn range_of(a: &Accessibility, role: Role) -> Option<(f64, f64, f64)> {
    if !is_range(role) {
        return None;
    }
    let v = a.value.as_ref()?;
    let min = v.min.unwrap_or(0.0) as f64;
    let max = v.max.map_or(100.0f64.max(min), |m| m as f64);
    let now = v.now? as f64;
    Some((min, max.max(min), now.clamp(min, max.max(min))))
}

/// The actions assistive technologies send by name rather than as custom
/// actions.
const STANDARD_ACTIONS: [&str; 8] = [
    "activate",
    "increment",
    "decrement",
    "longpress",
    "expand",
    "collapse",
    "magicTap",
    "escape",
];

/// True when the view declares the accessibility action `name`.
fn declares(s: &ViewState, name: &str) -> bool {
    s.props
        .accessibility
        .actions
        .iter()
        .any(|a| &*a.name == name)
}

/// The AccessKit id of the view `id` of the surface `key`: stable across
/// frames, and apart from every other surface's.
pub(crate) fn node_id(key: u64, id: NodeId) -> accesskit::NodeId {
    // `DefaultHasher::new` has fixed keys: the same id every frame.
    let mut h = std::hash::DefaultHasher::new();
    ("nsh", key, id).hash(&mut h);
    accesskit::NodeId(h.finish())
}

/// The id of an announcement's node.
fn announcement_id(key: u64, sequence: u64) -> accesskit::NodeId {
    let mut h = std::hash::DefaultHasher::new();
    ("nsh-announce", key, sequence).hash(&mut h);
    accesskit::NodeId(h.finish())
}

/// The AccessKit node of the element `view` (its children and bounds
/// aside), and the actions it takes.
fn describe(
    view: &NshView,
    s: &ViewState,
    role: Role,
    field: Option<&FieldValue>,
    live: LiveRegion,
) -> (Node, Vec<Action>) {
    let a = &s.props.accessibility;
    let mut node = Node::new(match role {
        Role::TextInput if field.is_some_and(|f| f.password) => Role::PasswordInput,
        r => r,
    });
    match own_name(view, s, Some(role)) {
        // AccessKit reads a label's name from its value.
        Some(name) if role == Role::Label => node.set_value(name),
        Some(name) => node.set_label(name),
        None => {}
    }
    if let Some(f) = field {
        if !f.password {
            node.set_value(f.text.as_str());
        }
        if f.read_only {
            node.set_read_only();
        }
    }
    if let Some(help) = help_of(a, role) {
        node.set_description(help);
    }
    if let Some(id) = &s.props.test_id {
        node.set_author_id(&**id);
    }
    let state = &a.state;
    if state.disabled {
        node.set_disabled();
    }
    // Tabs and options are selectable whether selected or not: a `false`
    // tells assistive technologies they can be.
    if state.selected || matches!(role, Role::Tab | Role::ListBoxOption) {
        node.set_selected(state.selected);
    }
    // A button's pressed state makes it a toggle button (ARIA's
    // `aria-pressed`), as AccessKit reads a toggled button.
    if let Some(checked) = state.checked.or(state.pressed) {
        node.set_toggled(match checked {
            Checked::False => Toggled::False,
            Checked::True => Toggled::True,
            Checked::Mixed => Toggled::Mixed,
        });
    }
    if let Some(current) = state.current {
        node.set_aria_current(match current {
            AccessibilityCurrent::True => AriaCurrent::True,
            AccessibilityCurrent::Page => AriaCurrent::Page,
            AccessibilityCurrent::Step => AriaCurrent::Step,
            AccessibilityCurrent::Location => AriaCurrent::Location,
            AccessibilityCurrent::Date => AriaCurrent::Date,
            AccessibilityCurrent::Time => AriaCurrent::Time,
        });
    }
    if let Some(level) = a.level {
        node.set_level(level as usize);
    }
    if let Some(expanded) = state.expanded {
        node.set_expanded(expanded);
    }
    if state.busy {
        node.set_busy();
    }
    if state.invalid {
        node.set_invalid(Invalid::True);
    }
    let range = range_of(a, role);
    if let Some((min, max, now)) = range {
        node.set_min_numeric_value(min);
        node.set_max_numeric_value(max);
        node.set_numeric_value(now);
        node.set_numeric_value_step((max - min) / 20.0);
        if let Some(text) = a.value.as_ref().and_then(|v| v.text.as_deref()) {
            node.set_value(text);
        }
    }
    match live {
        LiveRegion::None => {}
        LiveRegion::Polite => node.set_live(Live::Polite),
        LiveRegion::Assertive => node.set_live(Live::Assertive),
    }
    let mut actions = vec![Action::ScrollIntoView];
    if let Some(sc) = &s.scroll {
        let max = sc.max(s.frame.size);
        let (mx, my) = (max.x.0, max.y.0);
        node.set_scroll_x(sc.x.0 as f64);
        node.set_scroll_x_min(0.0);
        node.set_scroll_x_max(mx as f64);
        node.set_scroll_y(sc.y.0 as f64);
        node.set_scroll_y_min(0.0);
        node.set_scroll_y_max(my as f64);
        if my > 0.0 {
            actions.extend([Action::ScrollUp, Action::ScrollDown]);
        }
        if mx > 0.0 {
            actions.extend([Action::ScrollLeft, Action::ScrollRight]);
        }
        actions.push(Action::SetScrollOffset);
    }
    if s.scroll.is_some() || s.clips() {
        node.set_clips_children();
    }
    if !state.disabled {
        let pressable = s.events.contains(EventKind::Press) || declares(s, "activate");
        if pressable {
            actions.push(Action::Click);
        }
        if focusable(role) {
            actions.push(Action::Focus);
        }
        if declares(s, "increment") {
            actions.push(Action::Increment);
        }
        if declares(s, "decrement") {
            actions.push(Action::Decrement);
        }
        if state.expanded.is_some() && (pressable || declares(s, "expand")) {
            actions.push(Action::Expand);
        }
        if state.expanded.is_some() && (pressable || declares(s, "collapse")) {
            actions.push(Action::Collapse);
        }
        if declares(s, "longpress")
            || s.events.contains(EventKind::LongPress)
            || s.events.contains(EventKind::ContextMenu)
        {
            actions.push(Action::ShowContextMenu);
        }
        let stepped = range.is_some() && (declares(s, "increment") || declares(s, "decrement"));
        if field.is_some_and(|f| !f.read_only) || stepped {
            actions.push(Action::SetValue);
        }
        let custom: Vec<CustomAction> = a
            .actions
            .iter()
            .enumerate()
            .filter(|(_, d)| !STANDARD_ACTIONS.contains(&&*d.name))
            .map(|(i, d)| CustomAction {
                id: i as i32,
                description: d.label.as_deref().unwrap_or(&d.name).into(),
            })
            .collect();
        if !custom.is_empty() {
            node.set_custom_actions(custom);
            actions.push(Action::CustomAction);
        }
    }
    for action in &actions {
        node.add_action(*action);
    }
    (node, actions)
}

/// One element's node.
#[derive(Clone)]
struct Entry {
    id: accesskit::NodeId,
    view: NodeId,
    node: Node,
    actions: Vec<Action>,
    shortcut: Option<Shortcut>,
}

/// Fallbacks for actions accesskit_ohos_pre cannot send directly.
#[derive(Clone, Copy, Hash)]
enum Shortcut {
    Custom(i32),
    Standard(Action),
    Edit(Edit),
}

#[derive(Clone, Copy, Hash)]
pub(crate) enum Edit {
    Copy,
    Cut,
    Paste,
}

struct Listener {
    node: accesskit::NodeId,
    view: NodeId,
    actions: Vec<Action>,
    shortcut: Option<Shortcut>,
}

/// Per-frame overlay produced by [`Built::plan_adopt`] so a cached [`Built`]
/// tree stays immutable across frames.
struct AdoptOverlay {
    proxy: Option<accesskit::NodeId>,
    replaced_parent: Option<(accesskit::NodeId, Vec<accesskit::NodeId>)>,
    top: Vec<accesskit::NodeId>,
}

/// A surface's views as AccessKit nodes.
#[derive(Default)]
pub(crate) struct Built {
    /// Every element's node, its children set (children before parents).
    entries: Vec<Entry>,
    /// `id -> index in entries` for O(1) lookup.
    indices: FxHashMap<accesskit::NodeId, usize>,
    /// `child_id -> parent_id` for O(1) focus-proxy replacement in [`Self::plan_adopt`].
    parents: FxHashMap<accesskit::NodeId, accesskit::NodeId>,
    /// The elements at the top: children of the surface's node.
    top: Vec<accesskit::NodeId>,
}

impl Built {
    fn push(&mut self, entry: Entry) {
        let idx = self.entries.len();
        let id = entry.id;
        for &child in entry.node.children() {
            self.parents.insert(child, id);
        }
        self.indices.insert(id, idx);
        self.entries.push(entry);
    }

    /// Copies the element `id` and its subtree in O(|subtree|) without
    /// mutating `self`, returning the copied root entry, its descendants, and
    /// the set of ids to omit when attaching the rest of the tree.
    fn copy_subtree(
        &self,
        id: accesskit::NodeId,
    ) -> Option<(Entry, Vec<Entry>, FxHashSet<accesskit::NodeId>)> {
        let &idx = self.indices.get(&id)?;
        let entry = self.entries[idx].clone();
        let mut skipped = FxHashSet::default();
        skipped.insert(id);
        let mut below = Vec::new();
        let mut queue: Vec<accesskit::NodeId> = entry.node.children().to_vec();
        while let Some(child) = queue.pop() {
            if skipped.insert(child)
                && let Some(&ci) = self.indices.get(&child)
            {
                let e = self.entries[ci].clone();
                queue.extend_from_slice(e.node.children());
                below.push(e);
            }
        }
        Some((entry, below, skipped))
    }

    /// Plans how the nodes the surface element prepainted itself join the
    /// views' tree, without mutating `self`. `prepainted` are the children of
    /// the surface's node so far: the focus proxy first when it stands for the
    /// element `proxied` ([`prepaint`] runs before the native components'),
    /// then the roots of the native components' elements. The proxy takes its
    /// element's place among the views' nodes, so it has that one parent; the
    /// native roots stay children of the surface's node, after the views.
    fn plan_adopt(
        &self,
        prepainted: &[accesskit::NodeId],
        proxied: Option<accesskit::NodeId>,
    ) -> AdoptOverlay {
        let (proxy, native) = match (proxied, prepainted.split_first()) {
            (Some(stood_for), Some((&proxy, native))) => (Some((stood_for, proxy)), native),
            _ => (None, prepainted),
        };
        let mut replaced_parent = None;
        let mut top = if let Some((stood_for, proxy)) = proxy {
            let swap = |ids: &[accesskit::NodeId]| -> Option<Vec<accesskit::NodeId>> {
                ids.contains(&stood_for).then(|| {
                    ids.iter()
                        .map(|&id| if id == stood_for { proxy } else { id })
                        .collect()
                })
            };
            if let Some(swapped) = swap(&self.top) {
                swapped
            } else if let Some(&parent_id) = self.parents.get(&stood_for)
                && let Some(&idx) = self.indices.get(&parent_id)
                && let Some(children) = swap(self.entries[idx].node.children())
            {
                replaced_parent = Some((parent_id, children));
                self.top.clone()
            } else {
                // Nothing names the element: the proxy's node is in this
                // frame's tree all the same, and needs a parent.
                let mut top = Vec::with_capacity(self.top.len() + 1 + native.len());
                top.extend_from_slice(&self.top);
                top.push(proxy);
                top
            }
        } else {
            self.top.clone()
        };
        top.extend_from_slice(native);
        AdoptOverlay {
            proxy: proxy.map(|(_, proxy)| proxy),
            replaced_parent,
            top,
        }
    }
}

/// What this module does with an element's node as it adds the element's
/// synthetic children: [`A11ySubtreeBuilder`], which only GPUI makes, and
/// the tests' model of it.
trait Subtree {
    /// The element's own node, its children those pushed under it so far.
    fn parent_node(&mut self) -> &mut Node;

    /// Adds a leaf under the element's node. False when the id is taken.
    fn push_child(&mut self, id: accesskit::NodeId, node: Node) -> bool;
}

impl Subtree for A11ySubtreeBuilder<'_> {
    fn parent_node(&mut self) -> &mut Node {
        A11ySubtreeBuilder::parent_node(self)
    }

    fn push_child(&mut self, id: accesskit::NodeId, node: Node) -> bool {
        A11ySubtreeBuilder::push_child(self, id, node)
    }
}

/// What the walk over the views needs.
struct Walk<'a> {
    key: u64,
    /// Physical pixels per point.
    scale: f32,
    field: &'a dyn Fn(&NshView) -> Option<FieldValue>,
    out: Built,
    chinese: bool,
}

/// Builds the nodes of the views of `root` (the surface's root view, drawn
/// at `origin` in the window, points).
pub(crate) fn build(
    key: u64,
    root: &NshView,
    origin: (f32, f32),
    scale: f32,
    field: &dyn Fn(&NshView) -> Option<FieldValue>,
) -> Built {
    let mut w = Walk {
        key,
        scale,
        field,
        out: Built::default(),
        chinese: Surface::by_key(key)
            .is_some_and(|s| s.environment.get().locale.as_str().starts_with("zh")),
    };
    let (m, live) = {
        let s = root.state();
        let mut m = Mat4::new().translate(origin.0, origin.1);
        if let Some(t) = s.transform() {
            m = Mat4::mul(&t, &m);
        }
        (m, s.props.accessibility.live_region)
    };
    let mut top = Vec::new();
    walk(&mut w, root, &m, false, live, &mut top);
    w.out.top = top;
    w.out
}

/// Adds the elements under `view` (drawn with `m`) to the walk and their
/// ids to `kids`: plain containers are looked through, hidden subtrees
/// skipped, and inside a grouping element its content is folded into it.
fn walk(
    w: &mut Walk<'_>,
    view: &NshView,
    m: &Mat4,
    grouping: bool,
    live: LiveRegion,
    kids: &mut Vec<accesskit::NodeId>,
) {
    // A scroll view's content as it is on screen: a list's recycled cells
    // are not in their rows' order.
    view.with_children_in_reading_order(|children| {
        for child in children {
            let Some(s) = child.try_state() else { continue };
            let part = part(&s);
            if part == Part::Hidden {
                continue;
            }
            let local = view.state().child_matrix(&s);
            let cm = Mat4::mul(&local, m);
            let live = match s.props.accessibility.live_region {
                LiveRegion::None => live,
                own => own,
            };
            let drawing = s.canvas.as_ref().and_then(|c| c.drawing.clone());
            let role = match part {
                Part::Element(r) if !(grouping && is_content(r)) => r,
                Part::Flat => {
                    let id = s.id;
                    drop(s);
                    walk(w, child, &cm, grouping, live, kids);
                    canvas_nodes(w, id, drawing.as_deref(), &cm, kids);
                    continue;
                }
                _ => continue,
            };
            let folds = groups(&s, role);
            let input = s.kind == ViewKind::Input;
            drop(s);
            let field = if input { (w.field)(child) } else { None };
            let mut sub = Vec::new();
            walk(w, child, &cm, folds, live, &mut sub);
            let s = child.state();
            canvas_nodes(w, s.id, drawing.as_deref(), &cm, &mut sub);
            let (mut node, actions) = describe(child, &s, role, field.as_ref(), live);
            if let Some((x, y, bw, bh)) =
                cm.bounds(0.0, 0.0, s.frame.size.width.0, s.frame.size.height.0)
            {
                let k = w.scale as f64;
                node.set_bounds(accesskit::Rect {
                    x0: x as f64 * k,
                    y0: y as f64 * k,
                    x1: (x + bw) as f64 * k,
                    y1: (y + bh) as f64 * k,
                });
            }
            if !sub.is_empty() {
                node.set_children(sub);
            }
            let id = node_id(w.key, s.id);
            kids.push(id);
            if !node.is_disabled() {
                action_buttons(w, &s, &node, field.as_ref(), kids);
            }
            w.out.push(Entry {
                id,
                view: s.id,
                node,
                actions,
                shortcut: None,
            });
        }
    });
}

fn action_buttons(
    w: &mut Walk<'_>,
    state: &ViewState,
    source: &Node,
    field: Option<&FieldValue>,
    kids: &mut Vec<accesskit::NodeId>,
) {
    let zh = w.chinese;
    let mut add = |shortcut: Shortcut, label: &str| {
        let mut hash = std::hash::DefaultHasher::new();
        ("nsh-action", w.key, state.id, shortcut).hash(&mut hash);
        let id = accesskit::NodeId(hash.finish());
        let mut node = Node::new(Role::Button);
        node.set_label(label);
        node.add_action(Action::Click);
        if let Some(rect) = source.bounds() {
            node.set_bounds(rect);
        }
        w.out.push(Entry {
            id,
            view: state.id,
            node,
            actions: vec![Action::Click],
            shortcut: Some(shortcut),
        });
        kids.push(id);
    };
    for custom in source.custom_actions() {
        add(Shortcut::Custom(custom.id), &custom.description);
    }
    for (action, name, en, cn) in [
        (Action::ShowContextMenu, "longpress", "Long press", "长按"),
        (Action::Increment, "increment", "Increase", "增加"),
        (Action::Decrement, "decrement", "Decrease", "减少"),
        (Action::Expand, "expand", "Expand", "展开"),
        (Action::Collapse, "collapse", "Collapse", "收起"),
    ] {
        if source.supports_action(action) {
            let label = state
                .props
                .accessibility
                .actions
                .iter()
                .find(|a| &*a.name == name)
                .and_then(|a| a.label.as_deref());
            add(
                Shortcut::Standard(action),
                label.unwrap_or(if zh { cn } else { en }),
            );
        }
    }
    if let Some(field) = field {
        if !field.password {
            add(Shortcut::Edit(Edit::Copy), if zh { "复制" } else { "Copy" });
            if !field.read_only {
                add(Shortcut::Edit(Edit::Cut), if zh { "剪切" } else { "Cut" });
            }
        }
        if !field.read_only {
            add(
                Shortcut::Edit(Edit::Paste),
                if zh { "粘贴" } else { "Paste" },
            );
        }
    }
}

/// The nodes of canvas `canvas`'s drawing ([`nsh_core::canvas::CanvasNode`])
/// as elements at their bounds (the canvas drawn with `m`), their ids
/// added to `kids`. They take no actions: a pointer presses what is under
/// them.
fn canvas_nodes(
    w: &mut Walk<'_>,
    canvas: NodeId,
    drawing: Option<&nsh_core::canvas::Drawing>,
    m: &Mat4,
    kids: &mut Vec<accesskit::NodeId>,
) {
    let Some(drawing) = drawing else { return };
    for (index, part) in drawing.nodes.iter().enumerate() {
        let a = Accessibility {
            role: part.role,
            label: Some(part.label.clone()),
            ..Accessibility::default()
        };
        let role = role_for(&a, ViewKind::View, false).unwrap_or(Role::Label);
        let mut node = Node::new(role);
        if role == Role::Label {
            node.set_value(&*part.label);
        } else {
            node.set_label(&*part.label);
        }
        if let Some(id) = &part.test_id {
            node.set_author_id(&**id);
        }
        if part.selected {
            node.set_selected(true);
        }
        let b = part.bounds;
        if let Some((x, y, bw, bh)) =
            m.bounds(b.origin.x.0, b.origin.y.0, b.size.width.0, b.size.height.0)
        {
            let k = w.scale as f64;
            node.set_bounds(accesskit::Rect {
                x0: x as f64 * k,
                y0: y as f64 * k,
                x1: (x + bw) as f64 * k,
                y1: (y + bh) as f64 * k,
            });
        }
        let mut h = std::hash::DefaultHasher::new();
        ("nsh-canvas", w.key, canvas, index).hash(&mut h);
        let id = accesskit::NodeId(h.finish());
        w.out.push(Entry {
            id,
            view: canvas,
            node,
            actions: Vec::new(),
            shortcut: None,
        });
        kids.push(id);
    }
}

/// Cache key for reusing a built AccessKit tree across unchanged frames.
#[derive(Clone, Copy, PartialEq, Eq)]
struct BuiltCacheKey {
    epoch: u64,
    root: NodeId,
    origin: (u32, u32),
    scale: u32,
}

/// What accessibility keeps for a surface.
#[derive(Default)]
struct State {
    /// A client was attached when the surface last drew.
    active: bool,
    /// The element `AccessibilityFocus` gave the focus to.
    focus: Option<NodeId>,
    /// Cached immutable AccessKit tree reused when view state, origin and
    /// scale did not change since the previous frame.
    cached_built: Option<(BuiltCacheKey, Rc<Built>)>,
    /// This frame's nodes, between the prepaint and the synthetic
    /// children.
    built: Option<Rc<Built>>,
    /// Node ids moved under the focus proxy this frame and skipped when
    /// attaching `built`.
    skipped: FxHashSet<accesskit::NodeId>,
    /// The element the focus proxy stands for this frame, with its
    /// actions.
    proxied: Option<(NodeId, Vec<Action>)>,
    /// The focus proxy, prepainted, to paint (in this frame's element
    /// arena: taken by the paint that follows).
    proxy: Option<AnyElement>,
    /// The listeners to register as the surface paints.
    listeners: Vec<Listener>,
    /// The last announcement and its sequence number.
    announcement: Option<(u64, String)>,
}

thread_local! {
    /// Per surface and window (its root node): each window has a tree of
    /// its own.
    static STATES: RefCell<FxHashMap<(u64, NodeId), State>> = RefCell::default();
}

/// The window whose tree is built, drawn or acted in now: the window of the
/// app's own whose input is entered ([`crate::window::enter`]), else the
/// main window.
fn current(surface: &Surface) -> NodeId {
    crate::window::entered(surface).unwrap_or(ROOT_ID)
}

fn with_window_state<R>(surface: &Surface, window: NodeId, f: impl FnOnce(&mut State) -> R) -> R {
    STATES.with_borrow_mut(|states| f(states.entry((surface.key(), window)).or_default()))
}

fn with_state<R>(surface: &Surface, f: impl FnOnce(&mut State) -> R) -> R {
    with_window_state(surface, current(surface), f)
}

/// True when a client was attached when one of the surface's windows last
/// drew.
fn active(surface: &Surface) -> bool {
    let key = surface.key();
    STATES.with_borrow(|s| s.iter().any(|(k, s)| k.0 == key && s.active))
}

/// Window `window` of the app's own closed: its tree goes.
pub(crate) fn window_closed(surface: &Surface, window: NodeId) {
    STATES.with_borrow_mut(|s| {
        s.remove(&(surface.key(), window));
    });
}

/// A view was made.
pub(crate) fn created(_view: &NshView) {}

/// A view's events changed (the next frame's tree has them).
pub(crate) fn events_changed(_view: &NshView) {}

/// A view's props changed (the next frame's tree has them).
pub(crate) fn props_changed(_view: &NshView) {}

/// A view's text changed (the next frame's tree has it).
pub(crate) fn text_changed(_view: &NshView) {}

/// `AccessibilityLabel`: the view's label changed, and nothing else. The
/// label is kept in the view's props, so that the next `ViewProps` diffs
/// against it.
pub(crate) fn label(view: &NshView, label: &Option<Arc<str>>) {
    if view.state().props.accessibility.label != *label {
        view.state_mut().props.accessibility.label = label.clone();
    }
}

/// A batch is about to be applied.
pub(crate) fn prepare(_batch: &MountBatch) {}

/// A batch was applied: while a client is attached, the surface draws
/// again, so the tree follows changes that draw nothing (labels, states).
pub(crate) fn batch_applied(surface: &Surface) {
    crate::view::bump_a11y_epoch();
    if active(surface) {
        surface.invalidate();
        crate::window::invalidate_all(surface);
    }
}

/// `AccessibilityFocus`: the view gets the accessibility focus.
pub(crate) fn focus(surface: &Rc<Surface>, view: &NshView) {
    let Ok(Some(element)) = exposed(view) else {
        return;
    };
    let window = crate::window::root_of(surface, &element);
    with_window_state(surface, window, |s| s.focus = Some(element.id()));
    surface.invalidate();
    crate::window::invalidate_all(surface);
}

/// The keyboard focus moved to `view` (a text field): it takes the
/// accessibility focus. Called by the modules that move it.
pub(crate) fn focus_changed(surface: &Rc<Surface>, view: &NshView) {
    let window = crate::window::root_of(surface, view);
    with_window_state(surface, window, |s| s.focus = None);
    surface.invalidate();
    crate::window::invalidate_all(surface);
}

/// The element with the accessibility focus in the current window
/// ([`current`]): the focused text field when it is in that window, else
/// the keyboard-focused element (`key_focus`) when exposed, else the last
/// explicit accessibility focus.
pub(crate) fn focused(surface: &Surface) -> Option<NshView> {
    let window = current(surface);
    if let Some(field) = crate::text_input::focused(surface)
        && crate::window::root_of(surface, &field) == window
    {
        return Some(field);
    }
    if let Some(view) = crate::key_focus::focused(surface)
        && crate::window::root_of(surface, &view) == window
        && let Ok(Some(exposed)) = exposed(&view)
    {
        return Some(exposed);
    }
    let key = (surface.key(), window);
    let id = STATES.with_borrow(|s| s.get(&key).and_then(|s| s.focus))?;
    let view = surface.view(id)?;
    match exposed(&view) {
        Ok(Some(e)) => Some(e),
        _ => None,
    }
}

/// The surface's locale or writing direction changed: drops cached
/// accessibility trees and schedules a refresh while an assistive client
/// is attached.
pub(crate) fn locale_changed(surface: &Surface) {
    crate::view::bump_a11y_epoch();
    let key = surface.key();
    STATES.with_borrow_mut(|states| {
        for ((surface_key, _), state) in states.iter_mut() {
            if *surface_key == key {
                state.cached_built = None;
            }
        }
    });
    if active(surface) {
        surface.invalidate();
        crate::window::invalidate_all(surface);
    }
}

/// Has assistive technologies read `text` (`announce`).
pub(crate) fn announce(surface: &Rc<Surface>, text: &str) {
    if text.is_empty() {
        return;
    }
    // Read where the user is: the window with the keyboard focus.
    let window = crate::window::focused_root(surface);
    with_window_state(surface, window, |s| {
        let sequence = s.announcement.as_ref().map_or(0, |a| a.0 + 1);
        s.announcement = Some((sequence, text.to_owned()));
    });
    surface.invalidate();
    crate::window::invalidate_all(surface);
}

/// Returns the cached immutable [`Built`] tree for `surface`'s current window
/// when view state, root, origin and scale have not changed, or builds and
/// caches a new one. Also returns whether the cache hit.
fn cached_build(
    surface: &Surface,
    root: &NshView,
    origin: (f32, f32),
    scale: f32,
    field: &dyn Fn(&NshView) -> Option<FieldValue>,
) -> (Rc<Built>, bool) {
    let cache_key = BuiltCacheKey {
        epoch: crate::view::a11y_epoch(),
        root: root.id(),
        origin: (origin.0.to_bits(), origin.1.to_bits()),
        scale: scale.to_bits(),
    };
    if let Some(cached) = with_state(surface, |s| {
        s.cached_built
            .as_ref()
            .filter(|(k, _)| *k == cache_key)
            .map(|(_, b)| Rc::clone(b))
    }) {
        return (cached, true);
    }
    let fresh = Rc::new(build(surface.key(), root, origin, scale, field));
    with_state(surface, |s| {
        s.cached_built = Some((cache_key, Rc::clone(&fresh)));
    });
    (fresh, false)
}

/// The surface element (or the element of a window of the app's own, its
/// input entered) prepaints, before it registers its focus handle: follows
/// the client's attachment into the environment and, while one is
/// attached, builds the window's nodes and prepaints the focus proxy.
pub(crate) fn prepaint(
    surface: &Rc<Surface>,
    focus_handle: &FocusHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let active = window.is_a11y_active();
    let key = surface.key();
    with_state(surface, |s| s.active = active);
    // A client attached to any of its windows.
    let any = self::active(surface);
    let mut env = surface.environment.get();
    if env.screen_reader != any {
        env.screen_reader = any;
        surface.set_environment(env);
    }
    STATES.with_borrow_mut(|states| {
        // Surfaces that are gone.
        states.retain(|k, _| k.0 == key || Surface::by_key(k.0).is_some());
    });
    if !active {
        with_state(surface, |s| {
            s.cached_built = None;
            s.built = None;
            s.skipped.clear();
            s.proxied = None;
            s.proxy = None;
            s.listeners.clear();
        });
        return;
    }
    let scale = window.scale_factor();
    let origin = surface.origin.get();
    let root = surface.input_root();
    let field = |v: &NshView| crate::text_input::accessible_value(v);
    let (built, _) = cached_build(surface, &root, origin, scale, &field);
    let mut skipped = FxHashSet::default();
    let mut proxied = None;
    let mut proxy = None;
    if let Some(view) = focused(surface).map(|v| v.id())
        && let Some((entry, below, taken)) = built.copy_subtree(node_id(key, view))
    {
        let node = entry.node;
        let k = scale.max(f32::EPSILON) as f64;
        let b = node.bounds().unwrap_or_default();
        let (x, y) = ((b.x0 / k) as f32, (b.y0 / k) as f32);
        let (w, h) = (((b.x1 - b.x0) / k) as f32, ((b.y1 - b.y0) / k) as f32);
        let mut element = div()
            .id("nsh-a11y-focus")
            .track_focus(focus_handle)
            .role(node.role())
            .w(px(w))
            .h(px(h))
            .a11y_synthetic_children(move |builder: &mut A11ySubtreeBuilder| {
                stand_in(node, below, builder)
            })
            .into_any_element();
        element.prepaint_as_root(
            point(px(x), px(y)),
            size(
                AvailableSpace::Definite(px(w)),
                AvailableSpace::Definite(px(h)),
            ),
            window,
            cx,
        );
        skipped = taken;
        proxied = Some((view, entry.actions));
        proxy = Some(element);
    }
    with_state(surface, |s| {
        s.built = Some(built);
        s.skipped = skipped;
        s.proxied = proxied;
        s.proxy = proxy;
    });
}

/// The focus proxy's synthetic children: its node becomes the node of the
/// element it stands for, the element's subtree below it.
fn stand_in(node: Node, below: Vec<Entry>, builder: &mut impl Subtree) {
    // Pushing the subtree's nodes adds each to the proxy's children.
    let children = node.children().to_vec();
    *builder.parent_node() = node;
    for e in below {
        builder.push_child(e.id, e.node);
    }
    builder.parent_node().set_children(children);
}

/// The surface element's synthetic children: the views' nodes, the focus
/// proxy put where its element is, the native components' nodes and the
/// last announcement.
pub(crate) fn synthetic(surface: &Surface, builder: &mut A11ySubtreeBuilder) {
    let (built, skipped, proxied, announcement) = with_state(surface, |s| {
        (
            s.built.take(),
            std::mem::take(&mut s.skipped),
            s.proxied.take(),
            s.announcement.clone(),
        )
    });
    let Some(built) = built else { return };
    let listeners = attach(
        surface.key(),
        &built,
        &skipped,
        proxied,
        announcement,
        builder,
    );
    with_state(surface, |s| s.listeners = listeners);
}

/// Hangs the nodes of a surface (`key`) off its element's node, which has
/// the nodes the element prepainted itself as children ([`Built::plan_adopt`]).
/// Returns the listeners to register as the surface paints.
fn attach(
    key: u64,
    built: &Built,
    skipped: &FxHashSet<accesskit::NodeId>,
    proxied: Option<(NodeId, Vec<Action>)>,
    announcement: Option<(u64, String)>,
    builder: &mut impl Subtree,
) -> Vec<Listener> {
    let prepainted = builder.parent_node().children().to_vec();
    let overlay = built.plan_adopt(
        &prepainted,
        proxied.as_ref().map(|(view, _)| node_id(key, *view)),
    );
    let mut listeners = Vec::with_capacity(built.entries.len().saturating_sub(skipped.len()) + 1);
    for e in &built.entries {
        if !skipped.is_empty() && skipped.contains(&e.id) {
            continue;
        }
        listeners.push(Listener {
            node: e.id,
            view: e.view,
            actions: e.actions.clone(),
            shortcut: e.shortcut,
        });
        if let Some((pid, children)) = &overlay.replaced_parent
            && *pid == e.id
        {
            let mut node = e.node.clone();
            node.set_children(children.clone());
            builder.push_child(e.id, node);
        } else {
            builder.push_child(e.id, e.node.clone());
        }
    }
    if let (Some(id), Some((view, actions))) = (overlay.proxy, proxied) {
        listeners.push(Listener {
            node: id,
            view,
            actions,
            shortcut: None,
        });
    }
    let mut top = overlay.top;
    if let Some((sequence, text)) = announcement {
        let id = announcement_id(key, sequence);
        let mut node = Node::new(Role::Label);
        node.set_value(text);
        node.set_live(Live::Polite);
        if builder.push_child(id, node) {
            top.push(id);
        }
    }
    // Pushing the views' nodes added every one to the surface's children:
    // only those at the top are.
    builder.parent_node().set_children(top);
    listeners
}

/// The surface element paints: paints the focus proxy and registers the
/// action listeners.
pub(crate) fn paint(surface: &Surface, window: &mut Window, cx: &mut App) {
    let (proxy, listeners) = with_state(surface, |s| {
        (s.proxy.take(), std::mem::take(&mut s.listeners))
    });
    if let Some(mut proxy) = proxy {
        proxy.paint(window, cx);
    }
    let key = surface.key();
    let root = crate::window::entered(surface);
    for Listener {
        node,
        view,
        actions,
        shortcut,
    } in listeners
    {
        for action in actions {
            window.on_a11y_action(node, action, move |data, window, cx| {
                if let Some(surface) = Surface::by_key(key)
                    && let Some(view) = surface.view(view)
                {
                    let _in = crate::window::enter(&surface, root);
                    let scale = window.scale_factor();
                    match shortcut {
                        None => perform(&surface, &view, action, data, scale),
                        Some(Shortcut::Standard(action)) => {
                            perform(&surface, &view, action, None, scale)
                        }
                        Some(Shortcut::Custom(id)) => perform(
                            &surface,
                            &view,
                            Action::CustomAction,
                            Some(&ActionData::CustomAction(id)),
                            scale,
                        ),
                        Some(Shortcut::Edit(edit)) => {
                            crate::text_input::accessible_edit(&surface, &view, edit)
                        }
                    }
                }
                crate::rt::flush(cx);
            });
        }
    }
}

/// Activates an element as a tap would: its `activate` action when it
/// declares one, else a press. False when it has neither.
pub(crate) fn activate(surface: &Surface, view: &NshView) -> bool {
    action_or_press(surface, view, "activate", true)
}

/// Sends the accessibility action `name` if the view declares it, else
/// (with `press`) a press if it has press handlers.
fn action_or_press(surface: &Surface, view: &NshView, name: &str, press: bool) -> bool {
    let (id, has_action, pressable) = {
        let s = view.state();
        (
            s.id,
            declares(&s, name),
            s.events.contains(EventKind::Press),
        )
    };
    if has_action {
        send_action(surface, id, name);
        true
    } else if press && pressable {
        surface.event(id, EventKind::Press, nsh_core::EventPayload::None);
        true
    } else {
        false
    }
}

/// Sends `onAccessibilityAction` with `name`.
fn send_action(surface: &Surface, id: NodeId, name: &str) {
    surface.event(
        id,
        EventKind::AccessibilityAction,
        nsh_core::EventPayload::Map(vec![(
            "actionName",
            nsh_core::PayloadValue::Str(name.to_owned()),
        )]),
    );
}

/// What a scroll by `unit` moves in a viewport of `size`: a page, or a
/// tenth of one for an item.
fn scroll_step(unit: Option<&ActionData>, size: f32) -> f32 {
    match unit {
        Some(ActionData::ScrollUnit(ScrollUnit::Item)) => (size * 0.1).max(16.0),
        _ => size,
    }
}

/// Performs the AccessKit `action` on `view`.
fn perform(
    surface: &Rc<Surface>,
    view: &NshView,
    action: Action,
    data: Option<&ActionData>,
    scale: f32,
) {
    match action {
        Action::Click => {
            activate(surface, view);
        }
        Action::Focus => {
            if view.kind() == ViewKind::Input {
                crate::text_input::focus(view);
                focus_changed(surface, view);
            } else {
                focus(surface, view);
            }
        }
        Action::Increment => {
            action_or_press(surface, view, "increment", false);
        }
        Action::Decrement => {
            action_or_press(surface, view, "decrement", false);
        }
        Action::Expand | Action::Collapse => {
            let expand = action == Action::Expand;
            if view.state().props.accessibility.state.expanded != Some(expand) {
                let name = if expand { "expand" } else { "collapse" };
                if !action_or_press(surface, view, name, false) {
                    activate(surface, view);
                }
            }
        }
        Action::ShowContextMenu => {
            // Its context menu (`onContextMenu`, no pointer), else its long
            // press, as the mobile platforms map the action.
            if crate::input::hears_show_menu(view) {
                crate::input::show_context_menu(surface, view);
            } else if !action_or_press(surface, view, "longpress", false) {
                surface.event(
                    view.id(),
                    EventKind::LongPress,
                    nsh_core::EventPayload::None,
                );
            }
        }
        Action::SetValue => match data {
            Some(ActionData::Value(text)) => {
                crate::text_input::set_accessible_value(surface, view, text);
            }
            Some(ActionData::NumericValue(value)) => {
                let now = {
                    let s = view.state();
                    match part(&s) {
                        Part::Element(r) => range_of(&s.props.accessibility, r).map(|r| r.2),
                        _ => None,
                    }
                };
                // Apps change their value in steps: one step toward it.
                match now {
                    Some(now) if *value > now => {
                        action_or_press(surface, view, "increment", false);
                    }
                    Some(now) if *value < now => {
                        action_or_press(surface, view, "decrement", false);
                    }
                    _ => {}
                }
            }
            _ => {}
        },
        Action::CustomAction => {
            if let Some(ActionData::CustomAction(i)) = data {
                let name = usize::try_from(*i).ok().and_then(|i| {
                    let s = view.state();
                    s.props.accessibility.actions.get(i).map(|a| a.name.clone())
                });
                if let Some(name) = name {
                    send_action(surface, view.id(), &name);
                }
            }
        }
        Action::ScrollUp | Action::ScrollDown | Action::ScrollLeft | Action::ScrollRight => {
            let target = {
                let s = view.state();
                s.scroll.as_ref().map(|sc| {
                    let (w, h) = (s.frame.size.width.0, s.frame.size.height.0);
                    let max = sc.max(s.frame.size);
                    let (mx, my) = (max.x.0, max.y.0);
                    let (dx, dy) = match action {
                        Action::ScrollUp => (0.0, -scroll_step(data, h)),
                        Action::ScrollDown => (0.0, scroll_step(data, h)),
                        Action::ScrollLeft => (-scroll_step(data, w), 0.0),
                        _ => (scroll_step(data, w), 0.0),
                    };
                    ((sc.x.0 + dx).clamp(0.0, mx), (sc.y.0 + dy).clamp(0.0, my))
                })
            };
            if let Some((x, y)) = target {
                scroll_to(surface, view, x, y);
            }
        }
        Action::SetScrollOffset => {
            if let Some(ActionData::SetScrollOffset(p)) = data {
                let k = scale.max(f32::EPSILON) as f64;
                scroll_to(surface, view, (p.x / k) as f32, (p.y / k) as f32);
            }
        }
        Action::ScrollIntoView => crate::scroll::reveal(surface, view),
        _ => log::debug!("access: {action:?} is not supported"),
    }
}

/// Scrolls the scroll view `view` to the offset.
fn scroll_to(surface: &Rc<Surface>, view: &NshView, x: f32, y: f32) {
    let command = Command::ScrollTo {
        x: Points(x),
        y: Points(y),
        animated: false,
    };
    crate::scroll::command(surface, view, &command);
}
