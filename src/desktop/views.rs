//! Layout of the main window: header, sidebar, status bar, and shared
//! low-level UI helpers used by the operation panels.

mod bulk_selection;
mod detail;
mod files;
mod operations;
mod tool_skills;

use accesskit::{Live, Node, Role};
use gpui::{
    AnyElement, Context, Div, ElementId, Entity, FontFallbacks, FontWeight, InteractiveElement,
    IntoElement, ParentElement, PathBuilder, Render, SharedString, StatefulInteractiveElement,
    Styled, Window, canvas, div, point, prelude::FluentBuilder, px,
};
use gpui_component::{
    Disableable, Selectable,
    input::{Input, InputState},
};
use skilldock::{
    discovery::Diagnostic,
    i18n::Language,
    library::{Appearance, SkillGroup},
};

use super::{
    Desktop, Filter, Find, Panel, Reload, Save,
    accessibility::{self, Accessibility},
    display_path,
    theme::*,
    widgets::Button,
};

impl Render for Desktop {
    /// Composes the whole window and binds the application-level shortcuts.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::current(cx);
        let language = self.language;
        Accessibility::begin(cx, language.text("en", "zh-CN"));
        let narrow = window.viewport_size().width < px(925.);
        let right = self.main_view(window, cx);
        div()
            .key_context("SkillDock")
            .on_action(cx.listener(|this, _: &Find, window, cx| {
                this.search.update(cx, |input, cx| input.focus(window, cx))
            }))
            .on_action(cx.listener(|this, _: &Save, window, cx| this.save(window, cx)))
            .on_action(cx.listener(|this, _: &Reload, window, cx| this.refresh(window, cx)))
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(color(palette.canvas))
            .text_color(color(palette.ink))
            .font(gpui::Font {
                fallbacks: Some(FontFallbacks(std::sync::Arc::new(vec![
                    CJK_FONT.to_owned(),
                ]))),
                ..gpui::font(FONT)
            })
            .text_size(px(BODY))
            .line_height(px(24.))
            .child(
                accessibility::region(
                    "toolbar",
                    Role::Toolbar,
                    language.text("SkillDock toolbar", "SkillDock 工具栏"),
                    self.header(cx),
                )
                .flex_shrink_0(),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        accessibility::region(
                            "sidebar",
                            Role::Navigation,
                            language.text("Skill library", "技能资料库"),
                            self.sidebar(narrow, cx),
                        )
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .min_h_0(),
                    )
                    .child(
                        accessibility::region(
                            "main",
                            Role::Main,
                            language.text("Skill details and operations", "技能详情与操作"),
                            right,
                        )
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0(),
                    ),
            )
            .child(self.status(cx))
            .child(
                canvas(
                    |_, _, _| (),
                    |_, (), window, cx| Accessibility::end(window, cx),
                )
                .absolute()
                .inset_0(),
            )
    }
}

impl Desktop {
    /// Title bar with the logo, appearance switch, language toggle, rescan,
    /// tools, and add-folder actions.
    fn header(&self, cx: &Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .px_4()
            .min_h(px(56.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(color(palette.line))
            .bg(color(palette.surface))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(skilldock_icon(palette))
                    .child(
                        div()
                            .text_size(px(TITLE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("SkillDock"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(self.appearance_switch(cx))
                    .child(
                        control("language", language.text("中文", "English"))
                            .outline()
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let next = match language {
                                    Language::English => Language::Chinese,
                                    Language::Chinese => Language::English,
                                };
                                this.choose_language(next, window, cx);
                            })),
                    )
                    .child(
                        control("scan", language.text("Rescan", "重新扫描"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
                    )
                    .child(
                        control("targets", language.text("Tools & folders", "工具与目录"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_panel(Panel::Targets, window, cx)
                            })),
                    )
                    .child(
                        primary("add", language.text("Add folder", "添加目录"), self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_panel(Panel::AddRoot(None), window, cx)
                            })),
                    ),
            )
    }

    /// OpenBridge palettes plus a system-following mode.
    fn appearance_switch(&self, cx: &Context<Self>) -> Div {
        let language = self.language;
        div().flex().items_center().gap_0().children(
            [
                (
                    Appearance::System,
                    "appearance-system",
                    language.text("System", "跟随系统"),
                ),
                (
                    Appearance::Bright,
                    "appearance-bright",
                    language.text("Bright", "明亮"),
                ),
                (
                    Appearance::Light,
                    "appearance-light",
                    language.text("Day", "日间"),
                ),
                (
                    Appearance::Dark,
                    "appearance-dark",
                    language.text("Dusk", "黄昏"),
                ),
                (
                    Appearance::Night,
                    "appearance-night",
                    language.text("Night", "夜间"),
                ),
            ]
            .into_iter()
            .map(|(mode, id, label)| {
                let selected = self.appearance == mode;
                control(id, label)
                    .disabled(self.busy)
                    .selected(selected)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_appearance(mode, window, cx)
                    }))
            }),
        )
    }

    /// Search field, filter picker, bulk controls, and the filtered skill
    /// list. In tool-filter mode the list is grouped by deployment state.
    fn sidebar(&self, narrow: bool, cx: &Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        let query = self.search.read(cx).value().trim().to_lowercase();
        let reviewing_bulk = matches!(self.panel, Panel::Link { bulk: Some(_), .. });
        let groups: Vec<_> = self
            .snapshot
            .groups
            .iter()
            .filter(|group| {
                self.filter.includes(group)
                    && (query.is_empty()
                        || group.name.to_lowercase().contains(&query)
                        || group.description().to_lowercase().contains(&query)
                        || group.entries.iter().any(|entry| {
                            display_path(&entry.source.path)
                                .to_lowercase()
                                .contains(&query)
                        }))
            })
            .collect();
        let current_filter = match &self.filter {
            Filter::All => language.text("All skills", "全部技能").to_owned(),
            Filter::Conflicts => language.text("Name conflict", "同名冲突").to_owned(),
            Filter::Harness(harness) => harness.clone(),
        };
        let tool = match &self.filter {
            Filter::Harness(tool) => Some(tool),
            _ => None,
        };
        let list = div()
            .id("skill-list")
            .track_scroll(&self.skill_scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .pb_3()
            .when(groups.is_empty() && tool.is_none(), |this| {
                let label = if self.busy {
                    language.text("Scanning…", "正在扫描…")
                } else {
                    language.text("No matching skills", "没有匹配的技能")
                };
                this.child(div().p_3().child(subtle(palette, label)))
            })
            .map(|list| match tool {
                Some(tool) => {
                    list.child(self.tool_skill_list(&groups, tool, !query.is_empty(), cx))
                }
                None => list.children(groups.iter().map(|group| self.skill_row(group, cx))),
            });

        div()
            .flex()
            .flex_col()
            .flex_1()
            .w(px(if narrow { 248. } else { 310. }))
            .flex_shrink_0()
            .min_h_0()
            .bg(color(palette.sidebar))
            .border_r_1()
            .border_color(color(palette.line))
            .child(
                div()
                    .px_4()
                    .pt_4()
                    .pb_2()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(text_field(
                        "search",
                        language.text("Search skills", "搜索技能"),
                        &self.search,
                        Role::SearchInput,
                        reviewing_bulk,
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .child(
                                control("filters", current_filter)
                                    .disabled(self.busy || reviewing_bulk)
                                    .text_color(color(palette.accent))
                                    .px_1()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_filters = !this.show_filters;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .when(self.bulk_selection.is_none(), |row| {
                                        row.child(
                                            subtle(
                                                palette,
                                                language.count(groups.len(), "item", "items", "项"),
                                            )
                                            .text_size(px(12.)),
                                        )
                                    })
                                    .when(self.filter != Filter::Conflicts, |row| {
                                        row.child(self.bulk_mode_button(groups.is_empty(), cx))
                                    }),
                            ),
                    )
                    .when(self.show_filters, |row| row.child(self.filters(cx))),
            )
            .when_some(self.bulk_selection.as_ref(), |sidebar, selected| {
                sidebar.child(self.bulk_controls(&groups, selected, cx))
            })
            .child(list)
    }

    /// Expandable filter picker with All, conflicts, and detected tools.
    fn filters(&self, cx: &Context<Self>) -> Div {
        let language = self.language;
        let names = self.snapshot.present_targets();
        div()
            .flex()
            .flex_wrap()
            .gap_1()
            .pb_2()
            .child(
                control("filter-all", language.text("All", "全部"))
                    .outline()
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_filter(Filter::All);
                        cx.notify();
                    })),
            )
            .child(
                control(
                    "filter-conflicts",
                    language.text("Name conflict", "同名冲突"),
                )
                .outline()
                .disabled(self.busy)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_filter(Filter::Conflicts);
                    cx.notify();
                })),
            )
            .children(names.into_iter().map(|name| {
                control(key(format!("filter-{name}")), name.clone())
                    .outline()
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_filter(Filter::Harness(name.clone()));
                        cx.notify();
                    }))
            }))
    }

    /// One skill row with its compact state label.
    fn skill_row(&self, group: &SkillGroup, cx: &Context<Self>) -> impl IntoElement {
        let language = self.language;
        let conflict = group.conflict();
        let linked = group
            .entries
            .iter()
            .filter(|entry| entry.owned_by.is_some() && entry.source.target.is_some())
            .count();
        let state = if conflict {
            language.text("Name conflict", "同名冲突").to_owned()
        } else if group.variants.len() > 1 {
            language.count(
                group.variants.len(),
                "library version",
                "library versions",
                "个资料库版本",
            )
        } else if linked > 0 {
            language.count(
                linked,
                "active location",
                "active locations",
                "个位置已启用",
            )
        } else if !group.variants.is_empty() {
            language.text("In library", "资料库").into()
        } else {
            language.text("Unmanaged", "尚未接管").into()
        };
        self.skill_button(group, state, conflict, cx)
    }

    /// The clickable button inside a skill row, showing name and state.
    fn skill_button(
        &self,
        group: &SkillGroup,
        state: impl Into<SharedString>,
        warning: bool,
        cx: &Context<Self>,
    ) -> Button {
        let palette = Palette::current(cx);
        let checked = self
            .bulk_selection
            .as_ref()
            .map(|selected| selected.contains(&group.name));
        let active = checked.is_none() && self.group.as_ref() == Some(&group.name);
        let name = group.name.clone();
        let state = state.into();
        let button = control(key(format!("skill-{name}")), name.clone())
            .row(state.clone())
            .reveal_in(&self.skill_scroll)
            .w_full()
            .h(px(56.))
            .disabled(self.busy || (checked.is_some() && !matches!(self.panel, Panel::Detail)))
            .child(row_text(palette, name.clone(), state, warning));
        if let Some(checked) = checked {
            button
                .checked(checked)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(selected) = &mut this.bulk_selection {
                        if !selected.remove(&name) {
                            selected.insert(name.clone());
                        }
                        cx.notify();
                    }
                }))
        } else {
            button.selected(active).on_click(
                cx.listener(move |this, _, window, cx| this.change_group(name.clone(), window, cx)),
            )
        }
    }

    /// Bottom status bar: current notice, pending migrations, and issue count.
    fn status(&self, cx: &Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        let default = if self.busy {
            language
                .text("Reading local folders…", "正在读取本地目录…")
                .into()
        } else if self.initialized {
            let sources = self
                .snapshot
                .scan
                .roots
                .iter()
                .filter(|root| root.available)
                .count();
            format!(
                "{}  /  {}",
                language.count(self.snapshot.groups.len(), "skill", "skills", "个技能"),
                language.count(sources, "source folder", "source folders", "个来源目录"),
            )
        } else {
            language
                .text("Waiting for the library", "等待连接资料库")
                .into()
        };
        let (text, problem) = self
            .notice
            .as_ref()
            .map(|(text, problem)| (text, *problem))
            .or_else(|| self.scan_error.as_ref().map(|text| (text, true)))
            .map_or((default, false), |(text, problem)| {
                (text.get(language).to_owned(), problem)
            });
        let issues = self.snapshot.scan.diagnostics.len()
            + self.report.notes.len()
            + self.report.pending_cleanup.len();
        div()
            .min_h(px(TARGET))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_5()
            .bg(color(palette.surface))
            .border_t_1()
            .border_color(color(palette.line))
            .text_size(px(12.))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(color(if problem {
                        palette.warning
                    } else {
                        palette.muted
                    }))
                    .relative()
                    .child(text.clone())
                    .child({
                        let mut node = Node::new(Role::Status);
                        node.set_label(text);
                        node.set_live(Live::Polite);
                        accessibility::node(Some("library-status".into()), node)
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .when(
                        !self.snapshot.first_run && self.pending_migrations > 0,
                        |row| {
                            row.child(
                                control(
                                    "pending-migration",
                                    match language {
                                        Language::English => format!(
                                            "Pending migration · {}",
                                            self.pending_migrations
                                        ),
                                        Language::Chinese => {
                                            format!("待迁移 · {}", self.pending_migrations)
                                        }
                                    },
                                )
                                .outline()
                                .disabled(self.busy)
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.review_pending(window, cx),
                                )),
                            )
                        },
                    )
                    .when(issues > 0, |row| {
                        row.child(
                            control(
                                "issues",
                                match language {
                                    Language::English => {
                                        format!(
                                            "View {}",
                                            language.count(issues, "notice", "notices", "")
                                        )
                                    }
                                    Language::Chinese => format!("查看 {issues} 条提示"),
                                },
                            )
                            .flex_shrink_0()
                            .disabled(self.busy)
                            .on_click(cx.listener(
                                |this, _, window, cx| this.open_panel(Panel::Issues, window, cx),
                            )),
                        )
                    }),
            )
    }

    /// Renders the panel selected in [`Panel`].
    fn main_view(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match &self.panel {
            Panel::Detail => self.detail(window, cx).into_any_element(),
            Panel::Migration(plan) => self.migration(plan, cx).into_any_element(),
            Panel::Targets => self.targets(cx).into_any_element(),
            Panel::AddRoot(_) => self.add_root_view(cx).into_any_element(),
            Panel::Link { plan, bulk } => self
                .link_preview(plan, bulk.as_ref(), cx)
                .into_any_element(),
            Panel::Delete(plan) => self.delete_preview(plan, cx).into_any_element(),
            Panel::History => self.history_view(cx).into_any_element(),
            Panel::Issues => self.issues_view(cx).into_any_element(),
        }
    }
}

/// Draws the SkillDock logo: a folded document inside an open dock.
fn skilldock_icon(palette: &Palette) -> impl IntoElement {
    let ink = color(palette.accent);
    canvas(
        |bounds, _, _| {
            let at = |x, y| point(px(x), px(y));
            let mut icon = PathBuilder::stroke(px(1.65));

            // A folded skill document sits inside an open dock.
            icon.move_to(at(8.75, 16.75));
            icon.line_to(at(8.75, 6.75));
            icon.curve_to(at(10.25, 5.25), at(8.75, 5.25));
            icon.line_to(at(15.1, 5.25));
            icon.line_to(at(19.25, 9.4));
            icon.line_to(at(19.25, 16.75));
            icon.close();

            icon.move_to(at(15.1, 5.25));
            icon.line_to(at(15.1, 9.4));
            icon.line_to(at(19.25, 9.4));

            icon.move_to(at(5.5, 15.5));
            icon.line_to(at(5.5, 20.25));
            icon.curve_to(at(7.5, 22.25), at(5.5, 22.25));
            icon.line_to(at(20.5, 22.25));
            icon.curve_to(at(22.5, 20.25), at(22.5, 22.25));
            icon.line_to(at(22.5, 15.5));

            icon.translate(bounds.origin);
            icon.build().ok()
        },
        move |_, icon, window, _| {
            if let Some(icon) = icon {
                window.paint_path(icon, ink);
            }
        },
    )
    .size(px(28.))
    .flex_shrink_0()
    .rounded(px(7.))
    .bg(color(palette.selection))
}

/// Formats a one-based library version label.
fn library_version(language: Language, number: usize) -> String {
    match language {
        Language::English => format!("Library version {number}"),
        Language::Chinese => format!("资料库版本 {number}"),
    }
}

/// Builds a stable element id from a string.
fn key(name: String) -> ElementId {
    ElementId::Name(name.into())
}

/// Standard toolbar button geometry.
fn control(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id, label)
}

/// Primary action button with a disabled appearance that stays readable.
fn primary(id: impl Into<ElementId>, label: impl Into<SharedString>, disabled: bool) -> Button {
    control(id, label).primary().disabled(disabled)
}

fn text_field(
    key: &'static str,
    label: &'static str,
    state: &Entity<InputState>,
    role: Role,
    disabled: bool,
    cx: &gpui::App,
) -> Div {
    let palette = Palette::current(cx);
    div()
        .relative()
        .w_full()
        .h(px(TARGET))
        .flex()
        .items_center()
        .child(
            Input::new(state)
                .w_full()
                .disabled(disabled)
                .bg(color(palette.input_surface)),
        )
        .child(accessibility::text_input(
            key,
            label,
            state.clone(),
            role,
            disabled,
        ))
}

fn row_text(
    palette: &Palette,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    warning: bool,
) -> Div {
    div()
        .flex()
        .flex_col()
        .items_start()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .w_full()
                .truncate()
                .text_size(px(BODY))
                .line_height(px(24.))
                .child(title.into()),
        )
        .child(
            div()
                .w_full()
                .truncate()
                .font_weight(FontWeight::NORMAL)
                .text_size(px(CAPTION))
                .line_height(px(16.))
                .text_color(color(if warning {
                    palette.warning
                } else {
                    palette.muted
                }))
                .child(detail.into()),
        )
}

/// Page title text style.
fn title_text(value: impl Into<SharedString>) -> Div {
    let value = value.into();
    div()
        .relative()
        .text_size(px(TITLE))
        .line_height(px(32.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(value.clone())
        .child(accessibility::label(Role::Heading, value.to_string()))
}

/// Section heading text style.
fn section_text(value: impl Into<SharedString>) -> Div {
    let value = value.into();
    div()
        .relative()
        .text_size(px(BODY))
        .font_weight(FontWeight::SEMIBOLD)
        .child(value.clone())
        .child(accessibility::label(Role::Heading, value.to_string()))
}

/// Muted secondary text.
fn subtle(palette: &Palette, value: impl Into<SharedString>) -> Div {
    let value = value.into();
    div()
        .relative()
        .text_size(px(CAPTION))
        .text_color(color(palette.muted))
        .child(value.clone())
        .child(accessibility::label(Role::Label, value.to_string()))
}

/// Single-line, truncated monospace path.
fn path_label(palette: &Palette, path: String) -> Div {
    path_text(palette, path).truncate()
}

/// Wrapping monospace path.
fn path_text(palette: &Palette, path: String) -> Div {
    div()
        .relative()
        .text_size(px(CAPTION))
        .line_height(px(20.))
        .font_family(MONO)
        .text_color(color(palette.muted))
        .child(path.clone())
        .child(accessibility::label(Role::Label, path))
}

/// Small status tag; `warning` switches to the warning palette.
fn tag(palette: &Palette, label: impl Into<SharedString>, warning: bool) -> Div {
    let label = label.into();
    div()
        .relative()
        .flex_shrink_0()
        .px_2()
        .py(px(1.))
        .rounded(px(INPUT_RADIUS))
        .text_size(px(CAPTION))
        .bg(color(if warning {
            palette.warning_surface
        } else {
            palette.sidebar
        }))
        .text_color(color(if warning {
            palette.warning
        } else {
            palette.muted
        }))
        .child(label.clone())
        .child(accessibility::label(Role::Label, label.to_string()))
}

/// A titled row with an optional path, used in lists and previews.
fn item(palette: &Palette, title: impl Into<SharedString>, path: String) -> Div {
    let title = title.into();
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .py_3()
        .border_b_1()
        .border_color(color(palette.line))
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .flex_1()
                .gap(px(2.))
                .child(
                    div()
                        .relative()
                        .text_size(px(BODY))
                        .font_weight(FontWeight::MEDIUM)
                        .child(title.clone())
                        .child(accessibility::label(Role::Label, title.to_string())),
                )
                .when(!path.is_empty(), |row| row.child(path_label(palette, path))),
        )
}

/// A diagnostic row: localized message plus the affected path.
fn issue(palette: &Palette, language: Language, diagnostic: &Diagnostic) -> Div {
    let message = diagnostic.message.get(language).to_owned();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .border_b_1()
        .border_color(color(palette.line))
        .pb_3()
        .child(
            div()
                .relative()
                .text_color(color(palette.warning))
                .child(message.clone())
                .child(accessibility::label(Role::Label, message)),
        )
        .when(!diagnostic.path.as_os_str().is_empty(), |row| {
            row.child(path_text(palette, diagnostic.path.display().to_string()).w_full())
        })
}

/// Scrollable content area with standard page padding.
fn scroll(id: &'static str) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .min_h_0()
        .flex_1()
        .w_full()
        .overflow_y_scroll()
        .px_6()
        .py_4()
}

/// Standard panel layout: title header, content, and fixed footer.
fn page(
    palette: &Palette,
    title: impl Into<SharedString>,
    content: impl IntoElement,
    footer: impl IntoElement,
) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .child(
            div()
                .px_6()
                .pt_5()
                .pb_3()
                .border_b_1()
                .border_color(color(palette.line))
                .child(title_text(title)),
        )
        .child(content)
        .child(
            div()
                .px_6()
                .py_3()
                .border_t_1()
                .border_color(color(palette.line))
                .child(footer),
        )
}
