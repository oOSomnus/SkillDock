use gpui::prelude::FluentBuilder;
use gpui_component::{Selectable, input::Input};
use skilldock::{
    i18n::Language,
    library::{Choice, LinkPlan, SkillGroup},
};

use super::{
    Button, ButtonVariants, Context, Desktop, Disableable, Div, ParentElement, Styled, control,
    display_path, div, issue, item, library_version, page, path_label, primary, px, scroll,
    section_text, subtle, tag,
};
use crate::desktop::{Migration, Panel, theme::*};

impl Desktop {
    pub(super) fn migration(&self, plan: &Migration, cx: &Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        let count = plan.checked.len();
        let conflict_count = self
            .snapshot
            .groups
            .iter()
            .filter(|group| group.conflict())
            .count();
        let title = if plan.first_run {
            language.text("Migrate existing skills", "将现有技能迁入资料库")
        } else if plan.group.is_some() {
            language.text("Choose sources to migrate", "选择要迁移的来源")
        } else {
            language.text("Migrate new skills", "迁移新发现的技能")
        };
        let versions = plan.group.as_ref().and_then(|name| {
            self.snapshot
                .groups
                .iter()
                .find(|group| &group.name == name)
        });
        let show_versions = versions.is_some_and(SkillGroup::conflict);
        let skip_label = if plan.first_run {
            language.text("Later", "稍后处理")
        } else {
            language.text("Cancel", "取消")
        };
        page(palette, title,
            scroll("migration-scroll").flex().flex_col().gap_4()
                .child(subtle(palette, language.text("Migration replaces the original entries with links. Restore the originals from migration history.", "迁移后，原位置会改为链接。可以在迁移记录中恢复原件。")))
                .when(plan.group.is_none() && conflict_count > 0, |view| view.child(
                    div().p_3().bg(color(palette.warning_surface)).rounded_md().text_color(color(palette.warning))
                        .child(match language {
                            Language::English => format!("Skipped {}. Open the affected skills to review them.", language.count(conflict_count, "name conflict", "name conflicts", "")),
                            Language::Chinese => format!("{conflict_count} 个同名冲突已跳过。可从左侧技能列表打开并处理。"),
                        })))
                .when(plan.entries.is_empty(), |view| view.child(subtle(palette, language.text("No skills are ready for bulk migration.", "没有可批量迁移的技能。"))))
                .when(show_versions, |view| view.child(div().flex().flex_col().gap_2()
                    .child(div().flex().items_center().gap_2()
                        .child(section_text(language.text("Version to deploy", "迁移时使用的版本")))
                        .child(control("keep-versions", language.text("Keep separate versions", "保留各版本")).outline().disabled(self.busy)
                            .when(matches!(plan.choice, Choice::KeepVersions), |button| button.selected(true).bg(color(palette.selection)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Panel::Migration(plan) = &mut this.panel { plan.choice = Choice::KeepVersions; }
                                cx.notify();
                            }))))
                    .children(versions.into_iter().flat_map(|group| group.variants.iter().enumerate()).map(|(index, variant)| {
                        let id = variant.id.clone();
                        let chosen = matches!(&plan.choice, Choice::UseVariant(current) if current == &id);
                        item(palette, library_version(language, index + 1), display_path(&variant.origin))
                            .child(control(("migration-use-variant", index), if chosen { language.text("Selected version", "已选作统一版本") } else { language.text("Use this version", "选作统一版本") })
                                .outline().disabled(self.busy).when(chosen, |button| button.selected(true).bg(color(palette.selection)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Panel::Migration(plan) = &mut this.panel { plan.choice = Choice::UseVariant(id.clone()); }
                                    cx.notify();
                                })))
                    }))))
                .child(div().flex().flex_col().children(plan.entries.iter().enumerate().map(|(index, entry)| {
                    let path = entry.source.path.clone();
                    let checked = plan.checked.contains(&path);
                    let source = entry.clone();
                    let chosen = matches!(&plan.choice, Choice::UseEntry(current) if current.source.path == path);
                    item(palette, entry.source.name.clone(), display_path(&path))
                        .child(div().flex().items_center().gap_2()
                            .when(show_versions, |row| row.child(control(("migration-use-source", index),
                                if chosen { language.text("Selected version", "已选作统一版本") } else { language.text("Use this version", "选作统一版本") }).ghost()
                                .disabled(self.busy).when(chosen, |button| button.selected(true).bg(color(palette.selection)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Panel::Migration(plan) = &mut this.panel {
                                        plan.choice = Choice::UseEntry(Box::new(source.clone()));
                                    }
                                    cx.notify();
                                }))))
                            .child(control(("migration-checked", index), if checked { language.text("Selected", "已选中") } else { language.text("Skip", "跳过") })
                                .outline().disabled(self.busy).when(checked, |button| button.selected(true).bg(color(palette.selection)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Panel::Migration(plan) = &mut this.panel { plan.set_checked(path.clone()); }
                                    cx.notify();
                                }))))
                }))),
            div().flex().items_center().justify_end().gap_2()
                .child(control("migration-skip", skip_label).ghost().disabled(self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if matches!(&this.panel, Panel::Migration(plan) if plan.first_run) {
                            this.skip_first_run(window, cx);
                        } else {
                            this.open_panel(Panel::Detail, window, cx);
                        }
                    })))
                .child(primary(palette, "migrate", match language {
                    Language::English => format!("Migrate {}", language.count(count, "item", "items", "")),
                    Language::Chinese => format!("迁移 {count} 项"),
                }, count == 0 || self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.run_migration(window, cx)))),
        )
    }

    pub(super) fn targets(&self, cx: &Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        page(
            palette,
            language.text("Tools & folders", "工具与目录"),
            scroll("targets-scroll")
                .flex()
                .flex_col()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            control("batch", language.text("Preview migration", "预览迁移"))
                                .outline()
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_migration(false, None);
                                    cx.notify();
                                })),
                        )
                        .child(
                            control("history", language.text("Migration history", "迁移记录"))
                                .outline()
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_panel(Panel::History, window, cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(section_text(language.text("Skills folders", "技能目录")))
                        .children(
                            self.snapshot
                                .scan
                                .roots
                                .iter()
                                .filter(|root| {
                                    root.available
                                        || root.blocked
                                        || self.snapshot.scan.harnesses.iter().any(|harness| {
                                            harness.present && root.readers.contains(&harness.name)
                                        })
                                })
                                .map(|root| {
                                    item(
                                        palette,
                                        root.readers.join(language.text(", ", "、")),
                                        display_path(&root.path),
                                    )
                                    .child(tag(
                                        palette,
                                        if root.blocked {
                                            language.text("Unavailable", "不可用")
                                        } else if root.available {
                                            language.text("Found", "已找到")
                                        } else {
                                            language.text("Will be created", "待创建")
                                        },
                                        root.blocked,
                                    ))
                                }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(section_text(
                            language.text("Library location", "资料库位置"),
                        ))
                        .child(path_label(palette, display_path(&self.data))),
                ),
            self.back(cx, false),
        )
    }

    pub(super) fn add_root_view(&self, cx: &Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        page(
            palette,
            language.text("Add a skills folder", "添加技能目录"),
            scroll("add-root-content")
                .flex()
                .flex_col()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .max_w(px(570.))
                        .child(section_text(language.text("Tool name", "工具名称")))
                        .child(Input::new(&self.harness_field).w_full()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .max_w(px(650.))
                        .child(section_text(language.text("Folder path", "目录路径")))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&self.path_field).w_full()),
                                )
                                .child(
                                    control(
                                        "choose-folder",
                                        language.text("Choose folder…", "选择目录…"),
                                    )
                                    .outline()
                                    .disabled(self.busy || self.folder_picker_visit.is_some())
                                    .on_click(cx.listener(
                                        |this, _, window, cx| this.choose_folder(window, cx),
                                    )),
                                ),
                        ),
                ),
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(self.back(cx, false))
                .child(
                    primary(
                        palette,
                        "submit-root",
                        language.text("Add and scan", "添加并扫描"),
                        self.busy,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.add_folder(window, cx))),
                ),
        )
    }

    pub(super) fn link_preview(&self, plan: &LinkPlan, cx: &Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        page(
            palette,
            language.text("Confirm deployment changes", "确认部署变更"),
            scroll("link-preview")
                .flex()
                .flex_col()
                .gap_4()
                .when(plan.changes.is_empty(), |view| {
                    view.child(subtle(
                        palette,
                        language.text("No links need updating.", "没有需要修改的链接。"),
                    ))
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .children(plan.changes.iter().map(|change| {
                            let action = if change.replacing() {
                                language.text("Use this version", "换用此版本")
                            } else if change.enabling() {
                                language.text("Enable", "启用")
                            } else {
                                language.text("Disable", "停用")
                            };
                            item(
                                palette,
                                format!(
                                    "{action} {}",
                                    change.readers.join(language.text(", ", "、"))
                                ),
                                display_path(&change.path),
                            )
                            .when(change.readers.len() > 1, |row| {
                                row.child(tag(
                                    palette,
                                    language.text("Shared folder", "共享目录"),
                                    false,
                                ))
                            })
                        })),
                )
                .children(plan.notes.iter().map(|item| issue(palette, language, item))),
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(self.back(cx, false))
                .child(
                    primary(
                        palette,
                        "apply-links",
                        language.text("Apply changes", "应用变更"),
                        self.busy || plan.changes.is_empty(),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.apply_links(window, cx))),
                ),
        )
    }

    pub(super) fn history_view(&self, cx: &Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        page(
            palette,
            language.text("Migration history", "迁移记录"),
            scroll("history-list")
                .flex()
                .flex_col()
                .gap_2()
                .when(self.snapshot.history.is_empty(), |view| {
                    view.child(subtle(
                        palette,
                        language.text("No migrations to restore.", "暂无可恢复的记录。"),
                    ))
                })
                .children(
                    self.snapshot
                        .history
                        .iter()
                        .enumerate()
                        .map(|(index, record)| {
                            let id = record.id.clone();
                            item(
                                palette,
                                record
                                    .path
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned(),
                                display_path(&record.path),
                            )
                            .child(
                                control(
                                    ("restore", index),
                                    language.text("Restore original", "恢复原位置"),
                                )
                                .outline()
                                .disabled(self.busy)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| this.restore(id.clone(), window, cx),
                                )),
                            )
                        }),
                ),
            self.back(cx, true),
        )
    }

    pub(super) fn issues_view(&self, cx: &Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        page(
            palette,
            language.text("Scan and operation notices", "操作与扫描提示"),
            scroll("issues-scroll")
                .flex()
                .flex_col()
                .gap_3()
                .when(
                    self.snapshot.scan.diagnostics.is_empty() && self.report.notes.is_empty(),
                    |view| {
                        view.child(subtle(
                            palette,
                            language.text("No notices to review.", "没有需要处理的提示。"),
                        ))
                    },
                )
                .children(
                    self.report
                        .notes
                        .iter()
                        .chain(&self.snapshot.scan.diagnostics)
                        .map(|item| issue(palette, language, item)),
                ),
            self.back(cx, false),
        )
    }

    pub(super) fn back(&self, cx: &Context<Self>, targets: bool) -> Button {
        let language = self.language;
        control("back", language.text("Back", "返回"))
            .ghost()
            .disabled(self.busy)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_panel(
                    if targets {
                        Panel::Targets
                    } else {
                        Panel::Detail
                    },
                    window,
                    cx,
                );
            }))
    }
}
