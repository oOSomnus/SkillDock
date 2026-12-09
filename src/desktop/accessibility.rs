//! Exposes the controls rendered by GPUI to Linux through AccessKit and AT-SPI.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use accesskit::{
    Action, ActionData, ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, Node,
    NodeId, Rect, Role, TextPosition, TextSelection, TreeId, TreeInfo, TreeUpdate,
};
use accesskit_unix::Adapter;
use gpui::{
    App, Bounds, Div, ElementId, Entity, EntityInputHandler, FocusHandle, Focusable, Global,
    IntoElement, ParentElement, Pixels, Styled, Window, canvas, div,
};
use gpui_component::input::InputState;

const ROOT: NodeId = NodeId(0);

pub(super) type RunAction = Rc<dyn Fn(ActionRequest, &mut Window, &mut App)>;

pub(super) enum Request {
    Refresh,
    Action(ActionRequest),
}

struct Handlers {
    sender: async_channel::Sender<Request>,
    active: Arc<AtomicBool>,
}

impl ActivationHandler for Handlers {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.active.store(true, Ordering::Release);
        let _ = self.sender.try_send(Request::Refresh);
        None
    }
}

impl ActionHandler for Handlers {
    fn do_action(&mut self, request: ActionRequest) {
        let _ = self.sender.try_send(Request::Action(request));
    }
}

impl DeactivationHandler for Handlers {
    fn deactivate_accessibility(&mut self) {
        self.active.store(false, Ordering::Release);
        let _ = self.sender.try_send(Request::Refresh);
    }
}

pub(super) struct Accessibility {
    adapter: Adapter,
    active: Arc<AtomicBool>,
    collecting: bool,
    nodes: Vec<(NodeId, Node)>,
    static_occurrences: HashMap<NodeId, usize>,
    root_children: Vec<NodeId>,
    regions: Vec<(NodeId, Node, Vec<NodeId>)>,
    actions: HashMap<NodeId, RunAction>,
    focused: NodeId,
    previous: Option<TreeUpdate>,
    window_active: Option<bool>,
    window_bounds: Option<Bounds<Pixels>>,
    language: &'static str,
}

impl Global for Accessibility {}

impl Accessibility {
    pub fn install(cx: &mut App) -> async_channel::Receiver<Request> {
        let (sender, receiver) = async_channel::unbounded();
        let active = Arc::new(AtomicBool::new(false));
        let handler = || Handlers {
            sender: sender.clone(),
            active: active.clone(),
        };
        cx.set_global(Self {
            adapter: Adapter::new(handler(), handler(), handler()),
            active,
            collecting: false,
            nodes: Vec::new(),
            static_occurrences: HashMap::new(),
            root_children: Vec::new(),
            regions: Vec::new(),
            actions: HashMap::new(),
            focused: ROOT,
            previous: None,
            window_active: None,
            window_bounds: None,
            language: "en",
        });
        receiver
    }

    pub fn dispatch(request: ActionRequest, window: &mut Window, cx: &mut App) {
        let action = cx
            .global::<Self>()
            .actions
            .get(&request.target_node)
            .cloned();
        if let Some(action) = action {
            action(request, window, cx);
        }
    }

    pub fn invalidate(cx: &mut App) {
        cx.global_mut::<Self>().previous = None;
    }

    pub fn begin(cx: &mut App, language: &'static str) {
        let this = cx.global_mut::<Self>();
        this.collecting = this.active.load(Ordering::Acquire);
        this.nodes.clear();
        this.static_occurrences.clear();
        this.root_children.clear();
        this.regions.clear();
        this.actions.clear();
        this.focused = ROOT;
        this.language = language;
    }

    fn register(
        &mut self,
        node_id: NodeId,
        mut node: Node,
        bounds: Bounds<Pixels>,
        window: &Window,
        focus: Option<(FocusHandle, RunAction)>,
    ) {
        node.set_bounds(rect(bounds.intersect(&window.content_mask().bounds)));
        if let Some((focus, action)) = focus {
            if focus.is_focused(window) {
                self.focused = node_id;
            }
            self.actions.insert(node_id, action);
        }
        self.push(node_id, node);
    }

    fn push(&mut self, node_id: NodeId, node: Node) {
        if let Some((_, _, children)) = self.regions.last_mut() {
            children.push(node_id);
        } else {
            self.root_children.push(node_id);
        }
        self.nodes.push((node_id, node));
    }

    pub fn end(window: &Window, cx: &mut App) {
        let this = cx.global_mut::<Self>();
        let active = window.is_window_active();
        if this.window_active != Some(active) {
            this.adapter.update_window_focus_state(active);
            this.window_active = Some(active);
        }
        let bounds = window.bounds();
        // Wayland does not expose the window's location on screen.
        if std::env::var_os("WAYLAND_DISPLAY").is_none() && this.window_bounds != Some(bounds) {
            let outer = rect(bounds);
            let inner = rect(Bounds::new(bounds.origin, window.viewport_size()));
            this.adapter.set_root_window_bounds(outer, inner);
            this.window_bounds = Some(bounds);
        }
        if !this.collecting {
            this.previous = None;
            return;
        }

        let mut root = Node::new(Role::Window);
        root.set_label("SkillDock");
        root.set_language(this.language);
        root.set_children(std::mem::take(&mut this.root_children));
        let mut tree = TreeInfo::new(ROOT);
        tree.toolkit_name = Some("GPUI".to_owned());
        let mut nodes = std::mem::take(&mut this.nodes);
        nodes.push((ROOT, root));
        let update = TreeUpdate {
            nodes,
            tree: Some(tree),
            tree_id: TreeId::ROOT,
            focus: this.focused,
        };
        if this.previous.as_ref() != Some(&update) {
            this.adapter.update_if_active(|| update.clone());
            this.previous = Some(update);
        }
    }
}

fn rect(bounds: Bounds<Pixels>) -> Rect {
    Rect::new(
        f64::from(bounds.left()),
        f64::from(bounds.top()),
        f64::from(bounds.right()),
        f64::from(bounds.bottom()),
    )
}

fn id(key: impl Hash) -> NodeId {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    NodeId(hasher.finish().max(1))
}

fn is_active(cx: &App) -> bool {
    cx.global::<Accessibility>().collecting
}

/// Attach semantic data to the same bounds as the drawn element.
pub(super) fn node(key: Option<ElementId>, node: Node) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            if is_active(cx) {
                let this = cx.global_mut::<Accessibility>();
                let id = match key {
                    Some(key) => id(("control", key)),
                    None => {
                        let kind = id(("static", node.role(), node.label(), node.value()));
                        let occurrence = this.static_occurrences.entry(kind).or_default();
                        let result = id((kind, *occurrence));
                        *occurrence += 1;
                        result
                    }
                };
                this.register(id, node, bounds, window, None);
            }
        },
    )
    .absolute()
    .inset_0()
}

pub(super) fn label(role: Role, text: impl Into<String>) -> impl IntoElement {
    let mut info = Node::new(role);
    if role == Role::Label {
        info.set_value(text.into());
    } else {
        info.set_label(text.into());
    }
    node(None, info)
}

/// Group the semantic nodes painted by one region of the window.
pub(super) fn region(
    key: &'static str,
    role: Role,
    name: &'static str,
    content: impl IntoElement,
) -> Div {
    div()
        .relative()
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, cx| {
                    if is_active(cx) {
                        let mut node = Node::new(role);
                        node.set_label(name);
                        node.set_bounds(rect(bounds.intersect(&window.content_mask().bounds)));
                        cx.global_mut::<Accessibility>().regions.push((
                            id(("region", key)),
                            node,
                            Vec::new(),
                        ));
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(content)
        .child(
            canvas(
                |_, _, _| (),
                |_, (), _, cx| {
                    let bridge = cx.global_mut::<Accessibility>();
                    if let Some((id, mut node, children)) = bridge.regions.pop() {
                        node.set_children(children);
                        bridge.push(id, node);
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
}

pub(super) fn control(
    key: ElementId,
    node: Node,
    focus: Option<(FocusHandle, RunAction)>,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            if is_active(cx) {
                cx.global_mut::<Accessibility>().register(
                    id(("control", key)),
                    node,
                    bounds,
                    window,
                    focus,
                );
            }
        },
    )
    .absolute()
    .inset_0()
}

pub(super) fn text_input(
    key: &'static str,
    label: impl Into<String>,
    state: Entity<InputState>,
    role: Role,
    disabled: bool,
) -> impl IntoElement {
    let label = label.into();
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            if !is_active(cx) {
                return;
            }
            let mut node = Node::new(role);
            node.set_label(label.as_str());
            let focus = state.read(cx).focus_handle(cx);
            let value = state.read(cx).value();
            let node_id = id(("input", key));
            node.set_value(value.as_ref());
            let mut text_runs = Vec::new();
            let mut lines = value.split_inclusive('\n').collect::<Vec<_>>();
            if lines.is_empty() || value.ends_with('\n') {
                lines.push("");
            }
            for (index, text) in lines.iter().enumerate() {
                let mut run = Node::new(Role::TextRun);
                run.set_value(*text);
                let mut lengths: Vec<_> = text.chars().map(|c| c.len_utf8() as u8).collect();
                if text.ends_with("\r\n") {
                    lengths.pop();
                    *lengths.last_mut().expect("carriage return") = 2;
                }
                run.set_character_lengths(lengths);
                let mut starts = Vec::new();
                let mut previous_space = true;
                for (index, c) in text.chars().enumerate() {
                    if previous_space
                        && !c.is_whitespace()
                        && let Ok(index) = u8::try_from(index)
                    {
                        starts.push(index);
                    }
                    previous_space = c.is_whitespace();
                }
                run.set_word_starts(starts);
                let run_id = id((node_id, index));
                let row = bounds.top() + gpui::px(24. * index as f32);
                run.set_bounds(Rect::new(
                    f64::from(bounds.left()),
                    f64::from(row),
                    f64::from(bounds.right()),
                    f64::from(row + gpui::px(24.)),
                ));
                text_runs.push((run_id, run));
            }
            node.set_children(text_runs.iter().map(|(id, _)| *id).collect::<Vec<_>>());
            let selection =
                state.update(cx, |state, cx| state.selected_text_range(true, window, cx));
            if let Some(selection) = selection {
                let start = text_position(node_id, &lines, selection.range.start);
                let end = text_position(node_id, &lines, selection.range.end);
                let (anchor, focus) = if selection.reversed {
                    (end, start)
                } else {
                    (start, end)
                };
                node.set_text_selection(TextSelection { anchor, focus });
            }

            let action = if disabled {
                node.set_disabled();
                None
            } else {
                node.add_action(Action::Focus);
                node.add_action(Action::SetValue);
                node.add_action(Action::ReplaceSelectedText);
                let handle: RunAction = Rc::new(move |request, window, cx| {
                    state.update(cx, |state, cx| match (request.action, request.data) {
                        (Action::Focus, _) => state.focus(window, cx),
                        (Action::SetValue, Some(ActionData::Value(value))) => {
                            let length = state.value().encode_utf16().count();
                            state.replace_text_in_range(Some(0..length), &value, window, cx);
                        }
                        (Action::ReplaceSelectedText, Some(ActionData::Value(value))) => {
                            state.replace_text_in_range(None, &value, window, cx);
                        }
                        _ => {}
                    });
                });
                Some((focus, handle))
            };
            let bridge = cx.global_mut::<Accessibility>();
            bridge.register(node_id, node, bounds, window, action);
            bridge.nodes.extend(text_runs);
        },
    )
    .absolute()
    .inset_0()
}

fn text_position(parent: NodeId, lines: &[&str], mut utf16_offset: usize) -> TextPosition {
    for (line_index, line) in lines.iter().enumerate() {
        let utf16_length = line.encode_utf16().count();
        if utf16_offset < utf16_length || line_index + 1 == lines.len() {
            let mut character_index = 0;
            for c in line.chars() {
                if utf16_offset < c.len_utf16() {
                    break;
                }
                utf16_offset -= c.len_utf16();
                character_index += 1;
            }
            return TextPosition {
                node: id((parent, line_index)),
                character_index,
            };
        }
        utf16_offset -= utf16_length;
    }
    unreachable!("text inputs always have at least one run")
}
