//! Detail pane: rendered document, editor, deployment controls, and per-skill
//! source and version management.

use accesskit::Role;
use skilldock::{
    i18n::Language,
    library::{DeleteTarget, Entry, SkillGroup},
};

use super::{
    Context, Desktop, Disableable, Div, IntoElement, ParentElement, Styled, Window, control,
    display_path, div, item, key, library_version, primary, px, scroll, section_text, subtle, tag,
    title_text,
};
use gpui::{InteractiveElement, prelude::FluentBuilder};
use gpui_component::{Selectable, input::Input};

use crate::desktop::{Panel, Selection, Tab, theme::*};

impl Desktop {
    /// Renders the selected skill: title, tabs, and the active tab body.
    ///
    /// With no selection, shows the empty-state message and add-folder action.
    pub(super) fn detail(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        let Some(group) = self.group() else {
            let title = if self.busy {
                language.text("Scanning for skills", "正在扫描技能")
            } else {
                language.text("Your skill library", "你的技能库")
            };
            let explanation = if self.busy {
                language.text(
                    "Checking known user skill directories.",
                    "正在检查已知的用户技能目录。",
                )
            } else {
                language.text(
                    "Scan your tools or add a folder that contains skills.",
                    "从现有工具扫描，或添加一个包含技能的目录。",
                )
            };
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .px_6()
                .child(title_text(title))
                .child(subtle(palette, explanation))
                .when(!self.busy, |view| {
                    view.child(
                        primary("empty-add", language.text("Add folder", "添加目录"), false)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_panel(Panel::AddRoot(None), window, cx)
                            })),
                    )
                });
        };
        let managed = matches!(self.selection, Some(Selection::Library(_)));
        let selected_source = match &self.selection {
            Some(Selection::Library(id)) => group
                .variants
                .iter()
                .position(|variant| &variant.id == id)
                .map(|index| library_version(language, index + 1)),
            Some(Selection::Source(path)) => group
                .entries
                .iter()
                .find(|entry| &entry.source.path == path)
                .map(|entry| {
                    if entry.source.readers.len() == 1 {
                        let reader = &entry.source.readers[0];
                        match language {
                            Language::English => format!("Source · {reader}"),
                            Language::Chinese => format!("来源 {reader}"),
                        }
                    } else {
                        language
                            .text("Source · Shared folder", "来源 共享目录")
                            .to_owned()
                    }
                }),
            None => None,
        };
        let description = match &self.selection {
            Some(Selection::Library(id)) => group
                .variants
                .iter()
                .find(|variant| &variant.id == id)
                .map(|variant| &variant.description),
            Some(Selection::Source(path)) => group
                .entries
                .iter()
                .find(|entry| &entry.source.path == path)
                .map(|entry| &entry.source.description),
            None => None,
        }
        .filter(|description| !description.is_empty())
        .cloned();
        let tab_stop = self
            .tab_focus
            .iter()
            .position(|focus| focus.is_focused(window))
            .unwrap_or(self.tab as usize);
        let actions =
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .on_key_down(
                    cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                        if this.busy || event.keystroke.modifiers.modified() {
                            return;
                        }
                        let tabs: &[Tab] = if managed {
                            &[Tab::Read, Tab::Edit, Tab::Deploy, Tab::Sources]
                        } else {
                            &[Tab::Read, Tab::Deploy, Tab::Sources]
                        };
                        let Some(index) = tabs
                            .iter()
                            .position(|tab| this.tab_focus[*tab as usize].is_focused(window))
                        else {
                            return;
                        };
                        let next = match event.keystroke.key.as_str() {
                            "left" => (index + tabs.len() - 1) % tabs.len(),
                            "right" => (index + 1) % tabs.len(),
                            "home" => 0,
                            "end" => tabs.len() - 1,
                            _ => return,
                        };
                        this.tab_focus[tabs[next] as usize].focus(window);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .children(
                    [
                        (Tab::Read, language.text("Read", "阅读")),
                        (Tab::Edit, language.text("Edit", "编辑")),
                        (Tab::Deploy, language.text("Deploy", "部署")),
                        (
                            Tab::Sources,
                            language.text("Sources & versions", "来源与版本"),
                        ),
                    ]
                    .into_iter()
                    .map(|(tab, label)| {
                        control(key(format!("tab-{tab:?}")), label)
                            .tab(
                                self.tab_focus[tab as usize].clone(),
                                tab as usize == tab_stop,
                            )
                            .disabled(self.busy || (tab == Tab::Edit && !managed))
                            .selected(self.tab == tab)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.change_tab(tab, window, cx)
                            }))
                    }),
                );
        let body = match self.tab {
            Tab::Read => {
                let content = self
                    .rendered
                    .as_ref()
                    .map(|document| document.render(window, cx));
                scroll("reading")
                    .child(
                        div()
                            .w_full()
                            .max_w(px(690.))
                            .flex()
                            .flex_col()
                            .gap_3()
                            .children(content)
                            .when(self.rendered.is_none(), |view| {
                                view.child(subtle(
                                    palette,
                                    if self.busy {
                                        language.text("Reading SKILL.md…", "正在读取 SKILL.md…")
                                    } else {
                                        language.text(
                                            "This source has no readable document.",
                                            "此来源没有可读取的文档。",
                                        )
                                    },
                                ))
                            }),
                    )
                    .into_any_element()
            }
            Tab::Edit => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap_3()
                .px_6()
                .pt_4()
                .pb_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(subtle(
                            palette,
                            if self.dirty(cx) {
                                language.text("Unsaved changes", "有未保存的更改")
                            } else {
                                "SKILL.md"
                            },
                        ))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    control(
                                        "discard",
                                        language.text("Discard changes", "放弃更改"),
                                    )
                                    .disabled(self.busy || !self.dirty(cx))
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.discard(window, cx)),
                                    ),
                                )
                                .child(
                                    primary(
                                        "save",
                                        language.text("Save  Ctrl+S", "保存  Ctrl+S"),
                                        self.busy || !self.dirty(cx),
                                    )
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.save(window, cx)),
                                    ),
                                ),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(
                            Input::new(&self.editor)
                                .h_full()
                                .disabled(self.busy || self.document.is_none())
                                .font_family(MONO)
                                .text_size(px(14.))
                                .line_height(px(22.)),
                        )
                        .child(crate::desktop::accessibility::text_input(
                            "skill-editor",
                            language.text("Skill Markdown", "技能 Markdown"),
                            self.editor.clone(),
                            Role::MultilineTextInput,
                            self.busy || self.document.is_none(),
                        )),
                )
                .into_any_element(),
            Tab::Deploy => self.deploy_view(group, cx).into_any_element(),
            Tab::Sources => self.sources(group, cx).into_any_element(),
        };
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
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(title_text(group.name.clone()).min_w_0().truncate())
                            .when(group.conflict(), |header| {
                                header.child(tag(
                                    palette,
                                    language.text("Name conflict", "同名冲突"),
                                    true,
                                ))
                            }),
                    )
                    .children(description.map(|description| {
                        subtle(palette, description)
                            .max_h(px(44.))
                            .overflow_hidden()
                    }))
                    .children(selected_source.map(|item| subtle(palette, item)))
                    .child(crate::desktop::accessibility::region(
                        "details-tabs",
                        Role::TabList,
                        language.text("Skill views", "技能视图"),
                        actions,
                    )),
            )
            .child(
                div()
                    .h(px(1.))
                    .w_full()
                    .bg(color(palette.line))
                    .flex_shrink_0(),
            )
            .child(body)
    }

    /// Lists library versions and tool-folder entries with migrate, read,
    /// enable, and delete actions.
    ///
    /// A version's enable action only appears in tool-filter mode, where the
    /// target tool is unambiguous. Deletion requires a fresh plan; the button
    /// opens the confirmation panel instead of deleting immediately.
    fn sources(&self, group: &SkillGroup, cx: &Context<Self>) -> gpui::Stateful<Div> {
        let language = self.language;
        let palette = Palette::current(cx);
        let name = group.name.clone();
        let tool = self.tool_choosing_version(group);
        scroll("source-list")
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(section_text(
                        language.text("Sources & versions", "来源与版本"),
                    ))
                    .when(group.entries.iter().any(Entry::adoptable), |row| {
                        let name = name.clone();
                        row.child(
                            primary(
                                "migrate-group",
                                if group.conflict() {
                                    language.text("Resolve name conflict", "解决同名冲突")
                                } else {
                                    language.text("Migrate skill", "迁移此技能")
                                },
                                self.busy,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.show_migration(false, Some(name.clone()), None);
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            )
            .when(!group.variants.is_empty(), |view| {
                view.child(
                    div()
                        .flex()
                        .flex_col()
                        .child(subtle(palette, language.text("In library", "资料库")))
                        .children(group.variants.iter().enumerate().map(|(index, variant)| {
                            let target = DeleteTarget::Variant(variant.id.clone());
                            let selection = Selection::Library(variant.id.clone());
                            item(
                                palette,
                                match language {
                                    Language::English => format!("Version {}", index + 1),
                                    Language::Chinese => format!("版本 {}", index + 1),
                                },
                                display_path(&variant.origin),
                            )
                            .when_some(tool.filter(|_| variant.digest.is_some()), |row, tool| {
                                let name = name.clone();
                                let id = variant.id.clone();
                                let tool = tool.to_owned();
                                row.child(
                                    control(
                                        ("enable-version", index),
                                        language.text("Enable", "启用"),
                                    )
                                    .outline()
                                    .disabled(self.busy)
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            let plan = this.snapshot.plan_links(
                                                &name,
                                                &id,
                                                std::slice::from_ref(&tool),
                                                true,
                                            );
                                            this.apply_tool_links(plan, &tool, window, cx);
                                        },
                                    )),
                                )
                            })
                            .child(
                                control(
                                    key(format!("read-{}", variant.id)),
                                    language.text("Read", "阅读"),
                                )
                                .outline()
                                .disabled(self.busy)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.source_selected(selection.clone(), window, cx)
                                    },
                                )),
                            )
                            .child(
                                control(("delete-version", index), language.text("Delete", "删除"))
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.plan_delete(target.clone(), window, cx)
                                    })),
                            )
                        })),
                )
            })
            .when(!group.entries.is_empty(), |view| {
                view.child(
                    div()
                        .flex()
                        .flex_col()
                        .child(subtle(palette, language.text("Tool folders", "工具目录")))
                        .children(group.entries.iter().enumerate().map(|(index, entry)| {
                            let target = DeleteTarget::Source(entry.source.path.clone());
                            let selection = Selection::Source(entry.source.path.clone());
                            let source = entry.clone();
                            let title = if entry.source.readers.len() == 1 {
                                entry.source.readers[0].clone()
                            } else {
                                language.text("Shared folder", "共享目录").to_owned()
                            };
                            let row = item(palette, title, display_path(&entry.source.path))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(tag(
                                            palette,
                                            entry_state(language, entry),
                                            entry.issue.is_some(),
                                        ))
                                        .when(entry.source.target.is_some(), |row| {
                                            row.child(
                                                control(
                                                    ("source-read", index),
                                                    language.text("Read", "阅读"),
                                                )
                                                .outline()
                                                .disabled(self.busy)
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.source_selected(
                                                            selection.clone(),
                                                            window,
                                                            cx,
                                                        )
                                                    },
                                                )),
                                            )
                                        })
                                        .when(entry.adoptable(), |row| {
                                            row.child(
                                                control(
                                                    ("source-import", index),
                                                    language.text("Copy to library", "复制到库"),
                                                )
                                                .disabled(self.busy)
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.import(source.clone(), window, cx)
                                                    },
                                                )),
                                            )
                                        }),
                                )
                                .when(entry.deletable(), |row| {
                                    row.child(
                                        control(
                                            ("delete-source", index),
                                            language.text("Delete", "删除"),
                                        )
                                        .disabled(self.busy)
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.plan_delete(target.clone(), window, cx)
                                            }),
                                        ),
                                    )
                                });
                            div().child(row).when_some(
                                entry.deletion_issue.as_ref(),
                                |row, reason| {
                                    row.child(subtle(
                                        palette,
                                        format!(
                                            "{}. {}",
                                            language.text("Delete unavailable", "无法删除"),
                                            reason.get(language),
                                        ),
                                    ))
                                },
                            )
                        })),
                )
            })
    }

    /// Shows one row per detected tool with its deployment state and a toggle.
    ///
    /// The state is derived from the scanned entries, not only the database:
    /// an external copy, a different version, or an unreadable link takes
    /// precedence over "disabled". A toggle that would affect a shared folder
    /// still goes through the normal link preview.
    fn deploy_view(&self, group: &SkillGroup, cx: &Context<Self>) -> gpui::Stateful<Div> {
        let language = self.language;
        let palette = Palette::current(cx);
        let Some(Selection::Library(id)) = &self.selection else {
            return scroll("deploy-unmanaged")
                .child(subtle(
                    palette,
                    language.text(
                        "Migrate this skill to the library to enable or disable it for your tools.",
                        "迁入资料库后即可为各工具启停技能。",
                    ),
                ))
                .child(
                    control("deploy-sources", language.text("View sources", "查看来源"))
                        .outline()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.change_tab(Tab::Sources, window, cx)
                        })),
                );
        };
        let targets = self.snapshot.present_targets();
        let all_enable = targets.clone();
        let all_disable = targets.clone();
        scroll("deploy-view")
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(section_text(
                        language.text("Deploy to tools", "工具中的部署"),
                    ))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                control("disable-all", language.text("Disable all", "全部停用"))
                                    .outline()
                                    .disabled(self.busy || targets.is_empty())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.plan_links(all_disable.clone(), false, cx)
                                    })),
                            )
                            .child(
                                primary(
                                    "enable-all",
                                    language.text("Enable all", "全部启用"),
                                    self.busy || targets.is_empty(),
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.plan_links(all_enable.clone(), true, cx)
                                    },
                                )),
                            ),
                    ),
            )
            .when(targets.is_empty(), |view| {
                view.child(subtle(
                    palette,
                    language.text(
                        "Add a skills folder to deploy to your first tool.",
                        "暂无已检测的工具。添加一个技能目录后即可部署。",
                    ),
                ))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .children(targets.into_iter().enumerate().map(|(index, harness)| {
                        let visible: Vec<_> = group
                            .entries
                            .iter()
                            .filter(|entry| entry.source.readers.contains(&harness))
                            .collect();
                        let active = visible.iter().any(|entry| {
                            entry.owned_by.as_ref() == Some(id) && entry.source.target.is_some()
                        });
                        let manageable = visible
                            .iter()
                            .any(|entry| entry.owned_by.as_ref() == Some(id));
                        let external = visible
                            .iter()
                            .any(|entry| entry.owned_by.is_none() && entry.source.target.is_some());
                        let other = visible
                            .iter()
                            .any(|entry| entry.owned_by.as_ref().is_some_and(|other| other != id));
                        let shared = visible.iter().any(|entry| {
                            entry.owned_by.as_ref() == Some(id) && entry.source.readers.len() > 1
                        });
                        let status = match (active, shared, external, other, manageable) {
                            (true, true, _, _, _) => {
                                language.text("Enabled via shared folder", "由共享目录启用")
                            }
                            (true, false, _, _, _) => language.text("Enabled", "已启用"),
                            (_, _, true, _, _) => language.text("External copy", "有外部副本"),
                            (_, _, _, true, _) => {
                                language.text("Using another version", "使用其他版本")
                            }
                            (_, _, _, _, true) => language.text("Unreadable link", "链接无法读取"),
                            _ => language.text("Disabled", "未启用"),
                        };
                        let text = if manageable {
                            language.text("Disable", "停用")
                        } else if external {
                            language.text("Sources & versions", "来源与版本")
                        } else if other {
                            language.text("Use this version", "换用此版本")
                        } else {
                            language.text("Enable", "启用")
                        };
                        item(palette, harness.clone(), status.to_owned()).child(
                            control(("toggle", index), text)
                                .outline()
                                .disabled(self.busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if external && !manageable {
                                        this.change_tab(Tab::Sources, window, cx);
                                    } else {
                                        this.plan_links(vec![harness.clone()], !manageable, cx);
                                    }
                                })),
                        )
                    })),
            )
    }
}

/// Short state label for a scanned installation.
fn entry_state(language: Language, entry: &Entry) -> &'static str {
    if entry.source.target.is_none() {
        language.text("Broken link", "断开")
    } else if entry.owned_by.is_some() {
        language.text("Managed", "已接管")
    } else if entry.issue.is_some() {
        language.text("Needs review", "需要检查")
    } else if entry.source.link.is_some() {
        language.text("External link", "外部链接")
    } else {
        language.text("External folder", "外部目录")
    }
}
