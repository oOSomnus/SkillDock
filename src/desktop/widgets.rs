//! Shared native controls fitted to the OpenBridge regular component sizes.

use std::{cell::Cell, rc::Rc};

use accesskit::{Action, Node, Role, Toggled};
use gpui::{
    App, ClickEvent, Div, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement,
    RenderOnce, ScrollHandle, SharedString, StatefulInteractiveElement, StyleRefinement, Styled,
    Window, canvas, div, prelude::FluentBuilder, px, transparent_black,
};
use gpui_component::{Disableable, Icon, IconName, Selectable, tooltip::Tooltip};

use super::{accessibility, theme::*};

#[derive(Default)]
enum Style {
    #[default]
    Flat,
    Normal,
    Raised,
    Destructive,
}

type Click = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

struct ButtonFocus {
    handle: gpui::FocusHandle,
    was_focused: Cell<bool>,
}

#[derive(IntoElement)]
pub(super) struct Button {
    id: ElementId,
    target: Div,
    label: SharedString,
    description: Option<SharedString>,
    tooltip: Option<SharedString>,
    content: Vec<gpui::AnyElement>,
    style: Style,
    role: Role,
    tab_focus: Option<(gpui::FocusHandle, bool)>,
    tree_item: Option<(usize, Option<bool>)>,
    row: bool,
    checked: Option<bool>,
    selected: Option<bool>,
    disabled: bool,
    click: Option<Click>,
    scroll: Option<ScrollHandle>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            target: div()
                .min_w(px(TARGET))
                .h(px(TARGET))
                .relative()
                .flex_shrink_0(),
            label: label.into(),
            description: None,
            tooltip: None,
            content: Vec::new(),
            style: Style::Flat,
            role: Role::Button,
            tab_focus: None,
            tree_item: None,
            row: false,
            checked: None,
            selected: None,
            disabled: false,
            click: None,
            scroll: None,
        }
    }

    pub fn outline(mut self) -> Self {
        self.style = Style::Normal;
        self
    }

    pub fn primary(mut self) -> Self {
        self.style = Style::Raised;
        self
    }

    pub fn danger(mut self) -> Self {
        self.style = Style::Destructive;
        self
    }

    pub fn row(mut self, description: impl Into<SharedString>) -> Self {
        self.row = true;
        self.description = Some(description.into());
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn tab(mut self, focus: gpui::FocusHandle, tab_stop: bool) -> Self {
        self.role = Role::Tab;
        self.tab_focus = Some((focus, tab_stop));
        self
    }

    pub fn tree_item(
        mut self,
        focus: gpui::FocusHandle,
        tab_stop: bool,
        depth: usize,
        expanded: Option<bool>,
    ) -> Self {
        self.role = Role::TreeItem;
        self.tab_focus = Some((focus, tab_stop));
        self.tree_item = Some((depth, expanded));
        self
    }

    pub fn reveal_in(mut self, scroll: &ScrollHandle) -> Self {
        self.scroll = Some(scroll.clone());
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.role = Role::CheckBox;
        self.checked = Some(checked);
        self
    }

    pub fn on_click(
        mut self,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.click = Some(Rc::new(click));
        self
    }
}

impl Styled for Button {
    fn style(&mut self) -> &mut StyleRefinement {
        self.target.style()
    }
}

impl ParentElement for Button {
    fn extend(&mut self, elements: impl IntoIterator<Item = gpui::AnyElement>) {
        self.content.extend(elements);
    }
}

impl Disableable for Button {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl Selectable for Button {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }

    fn is_selected(&self) -> bool {
        self.selected.unwrap_or(false)
    }
}

impl RenderOnce for Button {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let palette = Palette::current(cx);
        let (focus, focus_entered) = if let Some((focus, tab_stop)) = self.tab_focus {
            (focus.tab_stop(tab_stop), false)
        } else {
            let state = window.use_keyed_state(
                ElementId::NamedChild(Box::new(self.id.clone()), "focus".into()),
                cx,
                |_, cx| ButtonFocus {
                    handle: cx.focus_handle().tab_stop(true),
                    was_focused: Cell::new(false),
                },
            );
            let state = state.read(cx);
            let focused = !self.disabled && state.handle.is_focused(window);
            (
                state.handle.clone(),
                !state.was_focused.replace(focused) && focused,
            )
        };
        let mut node = Node::new(self.role);
        node.set_label(self.label.as_ref());
        if let Some((depth, expanded)) = self.tree_item {
            node.set_level(depth);
            if let Some(expanded) = expanded {
                node.set_expanded(expanded);
            }
        }
        if let Some(description) = self.description.as_ref().filter(|text| !text.is_empty()) {
            node.set_description(description.as_ref());
        }
        if let Some(checked) = self.checked {
            node.set_toggled(if checked {
                Toggled::True
            } else {
                Toggled::False
            });
        }
        if let Some(selected) = self.selected {
            if matches!(self.role, Role::Tab | Role::TreeItem) {
                node.set_selected(selected);
            } else {
                node.set_toggled(if selected {
                    Toggled::True
                } else {
                    Toggled::False
                });
            }
        }

        let (mut background, mut border, mut hover, mut pressed, mut ink) = match self.style {
            Style::Flat => (
                None,
                None,
                palette.flat_hover,
                palette.flat_pressed,
                palette.ink,
            ),
            Style::Normal => (
                Some(palette.input_surface),
                Some(palette.input_border),
                (palette.hover, 1.),
                (palette.pressed, 1.),
                palette.ink,
            ),
            Style::Raised => (
                Some(palette.primary),
                Some(palette.primary_outline),
                (palette.primary_hover, 1.),
                (palette.primary_active, 1.),
                palette.on_primary,
            ),
            Style::Destructive => (
                Some(palette.warning_surface),
                Some(palette.danger),
                (palette.hover, 1.),
                (palette.pressed, 1.),
                palette.danger,
            ),
        };
        if self.selected == Some(true) || self.checked == Some(true) {
            (background, border, hover, pressed, ink) = (
                Some(palette.selection),
                Some(palette.selection_border),
                (palette.selection_hover, 1.),
                (palette.selection_active, 1.),
                palette.accent,
            );
        }
        if self.disabled {
            background = None;
            border = border.map(|_| palette.line);
            ink = palette.muted;
            node.set_disabled();
        }
        let enabled = !self.disabled && self.click.is_some();
        let visible = div()
            .id("visible")
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .w_full()
            .h(px(CONTROL))
            .rounded(px(RADIUS))
            .px_2()
            .border_1()
            .border_color(border.map_or_else(transparent_black, color))
            .bg(background.map_or_else(transparent_black, color))
            .text_size(font_rem(BODY))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(color(ink))
            .when(self.row, |target| target.h_full())
            .when(!self.row, |target| target.justify_center())
            .when(enabled, |target| {
                target
                    .group_hover("ob-control", |style| {
                        let style = style.bg(color(hover.0).opacity(hover.1));
                        if hover.1 == 0. {
                            style.border_color(color(0xeeaf68).opacity(0.28))
                        } else {
                            style
                        }
                    })
                    .group_active("ob-control", |style| {
                        let style = style.bg(color(pressed.0).opacity(pressed.1));
                        if pressed.1 == 0. {
                            style.border_color(color(0xf7b05f).opacity(0.38))
                        } else {
                            style
                        }
                    })
            })
            .when_some(self.checked, |target, checked| {
                target.child(checkmark(palette, checked, self.disabled))
            })
            .when(self.content.is_empty(), |target| target.child(self.label))
            .children(self.content);

        let mut target = self
            .target
            .id(self.id.clone())
            .group("ob-control")
            .flex()
            .items_center()
            .rounded(px(RADIUS))
            .border_2()
            .border_color(transparent_black())
            .child(visible)
            .when_some(self.tooltip, |target, text| {
                target.tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
            });
        let mut accessible = None;
        if let Some(click) = self.click.filter(|_| !self.disabled) {
            node.add_action(Action::Click);
            node.add_action(Action::Focus);
            let pointer = click.clone();
            target = target
                .track_focus(&focus)
                .cursor_pointer()
                .focus(|style| style.border_color(color(palette.focus)))
                .on_click(move |event, window, cx| pointer(event, window, cx));
            if let Some(scroll) = self.scroll.filter(|_| focus_entered) {
                target = target.child(focus_in_view(scroll));
            }
            let focus_for_action = focus.clone();
            let run: accessibility::RunAction =
                Rc::new(move |request, window, cx| match request.action {
                    Action::Focus => focus_for_action.focus(window),
                    Action::Click => {
                        focus_for_action.focus(window);
                        click(&ClickEvent::default(), window, cx);
                    }
                    _ => {}
                });
            accessible = Some((focus, run));
        }
        target.child(accessibility::control(self.id, node, accessible))
    }
}

fn focus_in_view(scroll: ScrollHandle) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let viewport = scroll.bounds();
            let mut offset = scroll.offset();
            if bounds.top() < viewport.top() {
                offset.y += viewport.top() - bounds.top();
            } else if bounds.bottom() > viewport.bottom() {
                offset.y -= bounds.bottom() - viewport.bottom();
            }
            offset.y = offset.y.clamp(-scroll.max_offset().height, px(0.));
            if offset != scroll.offset() {
                window.on_next_frame(move |window, _| {
                    scroll.set_offset(offset);
                    window.refresh();
                });
            }
        },
    )
    .absolute()
    .inset_0()
}

fn checkmark(palette: &Palette, checked: bool, disabled: bool) -> Div {
    div()
        .size(px(CHECK))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(INPUT_RADIUS))
        .border_1()
        .border_color(color(if disabled {
            palette.line
        } else {
            palette.input_border
        }))
        .when(checked, |view| {
            view.bg(color(if disabled {
                palette.line
            } else {
                palette.checked
            }))
            .child(Icon::new(IconName::Check).text_color(color(if disabled {
                palette.muted
            } else {
                palette.on_checked
            })))
        })
}
