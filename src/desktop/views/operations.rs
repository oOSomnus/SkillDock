//! Full-page operation panels: migration, deletion, tools and folders,
//! add-folder, link preview, history, and notices.

use std::collections::BTreeSet;

use accesskit::{Live, Node, Role};
use gpui::{StatefulInteractiveElement, prelude::FluentBuilder};
use gpui_component::{Selectable, progress::Progress};
use skilldock::{
    i18n::Language,
    library::{Appearance, Choice, DeletePlan, FontSize, LinkPlan, MigrationProgress, SkillGroup},
};

use super::{
    Button, Context, Desktop, Disableable, Div, ParentElement, Styled, control, display_path, div,
    issue, item, library_version, page, path_label, primary, px, row_text, scroll, section_text,
    subtle, tag, text_field,
};
use crate::desktop::{BulkLinkPreview, Migration, MigrationStatus, Panel, accessibility, theme::*};

impl Desktop {
    /// Migration preview: version strategy, selectable sources, groups that
    /// need separate review, and the progress footer.
    ///
    /// `plan.batch` makes the skip button return to the parent batch instead
    /// of leaving the migration flow.
    pub(super) fn migration(&self, plan: &Migration, cx: &Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        let count = plan.checked.len();
        let included: BTreeSet<_> = plan
            .entries
            .iter()
            .map(|entry| &entry.source.path)
            .collect();
        let mut review = self
            .snapshot
            .groups
            .iter()
            .filter(|group| {
                group
                    .entries
                    .iter()
                    .any(|entry| entry.adoptable() && !included.contains(&entry.source.path))
            })
            .peekable();
        let review_any = review.peek().is_some();
        let title = if plan.group.is_some() {
            language.text("Choose sources to migrate", "选择要迁移的来源")
        } else if plan.first_run {
            language.text("Migrate existing skills", "将现有技能迁入资料库")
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
        let first_run = plan.first_run;
        let back_to_batch = plan.batch.is_some();
        let skip_label = if back_to_batch {
            language.text("Back", "返回")
        } else if first_run {
            language.text("Later", "稍后处理")
        } else {
            language.text("Cancel", "取消")
        };
        let empty = if plan.group.is_some() {
            language.text(
                "This skill has no sources that can be migrated.",
                "此技能没有可迁移的来源。",
            )
        } else if review_any {
            language.text(
                "No sources are ready for bulk migration. Review the skills below individually.",
                "没有可批量迁移的来源，请在下方逐个查看。",
            )
        } else {
            language.text(
                "No eligible external sources were found. Check a skill’s Sources & versions for details about its installations.",
                "未找到可迁移的外部来源。可在技能的「来源与版本」查看安装详情。",
            )
        };
        page(palette, title,
            scroll("migration-scroll").track_scroll(&self.migration_scroll).flex().flex_col().gap_4()
                .child(subtle(palette, language.text("Migration replaces the original entries with links. Restore the originals from migration history.", "迁移后，原位置会改为链接。可以在迁移记录中恢复原件。")))
                .when(plan.entries.is_empty(), |view| view.child(subtle(palette, empty)))
                .when(show_versions, |view| view.child(div().flex().flex_col().gap_2()
                    .child(div().flex().items_center().gap_2()
                        .child(section_text(language.text("Version to deploy", "迁移时使用的版本")))
                        .child(control("keep-versions", language.text("Keep separate versions", "保留各版本")).outline().disabled(self.busy)
                            .when(matches!(plan.choice, Choice::KeepVersions), |button| button.selected(true))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Panel::Migration(plan) = &mut this.panel { plan.choice = Choice::KeepVersions; }
                                cx.notify();
                            }))))
                    .children(versions.into_iter().flat_map(|group| group.variants.iter().enumerate()).map(|(index, variant)| {
                        let id = variant.id.clone();
                        let chosen = matches!(&plan.choice, Choice::UseVariant(current) if current == &id);
                        item(palette, library_version(language, index + 1), display_path(&variant.origin))
                            .child(control(("migration-use-variant", index), if chosen { language.text("Selected version", "已选作统一版本") } else { language.text("Use this version", "选作统一版本") })
                                .outline().disabled(self.busy).when(chosen, |button| button.selected(true))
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
                    let name = entry.source.name.clone();
                    let location = display_path(&path);
                    let folder = path.parent().unwrap_or(&path);
                    let short_folder = folder.ancestors().nth(2)
                        .filter(|prefix| prefix.parent().is_some())
                        .and_then(|prefix| folder.strip_prefix(prefix).ok())
                        .map_or_else(|| display_path(folder), |tail| format!("…/{}", display_path(tail)));
                    div().flex().items_center().gap_2().border_b_1().border_color(color(palette.line))
                        .child(control(gpui::ElementId::Path(path.clone().into()), name.clone())
                            .row(location.clone()).checked(checked).disabled(self.busy)
                            .tooltip(location)
                            .reveal_in(&self.migration_scroll)
                            .h(px(56.)).flex_1().min_w_0()
                            .child(row_text(palette, name, short_folder, false))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Panel::Migration(plan) = &mut this.panel { plan.set_checked(path.clone()); }
                                cx.notify();
                            })))
                        .when(show_versions, |row| row.child(control(("migration-use-source", index),
                                if chosen { language.text("Selected version", "已选作统一版本") } else { language.text("Use this version", "选作统一版本") })
                                .disabled(self.busy).selected(chosen)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Panel::Migration(plan) = &mut this.panel {
                                        plan.choice = Choice::UseEntry(Box::new(source.clone()));
                                    }
                                    cx.notify();
                                }))))
                })))
                .when(plan.group.is_none(), |view| {
                    if !review_any {
                        return view;
                    }
                    view.child(div().flex().flex_col().gap_1()
                        .child(section_text(language.text("Review separately", "单独处理")))
                        .children(review.enumerate().map(|(index, group)| {
                            let name = group.name.clone();
                            let reason = if group.conflict() {
                                language.text("Name conflict", "同名冲突")
                            } else {
                                language.text("Choose sources", "选择来源")
                            };
                            item(palette, name.clone(), reason.to_owned())
                            .child(control(("review-migration", index), language.text("Review", "查看"))
                                .outline().disabled(self.busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Panel::Migration(plan) = &this.panel {
                                        let batch = Box::new(plan.clone());
                                        this.show_migration(first_run, Some(name.clone()), Some(batch));
                                    }
                                    cx.notify();
                                })))
                        })))
                }),
            div().flex().items_center().justify_end().gap_4()
                .when_some(self.migration_status, |footer, status| {
                    footer.child(self.migration_progress(status, palette))
                })
                .child(div().flex().items_center().gap_2().flex_shrink_0()
                .child(control("migration-skip", skip_label).disabled(self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if back_to_batch {
                            if let Panel::Migration(plan) = &mut this.panel
                                && let Some(batch) = plan.batch.take()
                            {
                                this.panel = Panel::Migration(*batch);
                            }
                            cx.notify();
                        } else if first_run {
                            this.skip_first_run(window, cx);
                        } else {
                            this.open_panel(Panel::Detail, window, cx);
                        }
                    })))
                .child(primary( "migrate", match language {
                    Language::English => format!("Migrate {}", language.count(count, "item", "items", "")),
                    Language::Chinese => format!("迁移 {count} 项"),
                }, count == 0 || self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.run_migration(window, cx))))),
        )
    }

    /// Linear progress with phase label and counts.
    ///
    /// Preparation maps to the first half of the bar and applying to the
    /// second half, so the bar never moves backward between phases.
    fn migration_progress(&self, status: MigrationStatus, palette: &Palette) -> Div {
        let language = self.language;
        let (phase, count, percentage) = match status {
            MigrationStatus::Running(MigrationProgress::Preparing { processed, total }) => (
                language.text("Preparing sources…", "正在准备来源…"),
                Some(format!("{processed} / {total}")),
                50. * processed as f32 / total as f32,
            ),
            MigrationStatus::Running(MigrationProgress::Applying { processed, total }) => (
                language.text("Replacing links…", "正在替换链接…"),
                Some(format!("{processed} / {total}")),
                50. + 50. * processed as f32 / total as f32,
            ),
            MigrationStatus::Refreshing => (
                language.text("Refreshing the library…", "正在刷新资料库…"),
                None,
                100.,
            ),
        };
        let mut progress = Node::new(Role::ProgressIndicator);
        progress.set_label(phase);
        progress.set_min_numeric_value(0.);
        progress.set_max_numeric_value(100.);
        progress.set_numeric_value(percentage as f64);
        progress.set_live(Live::Polite);
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_size(font_rem(12.))
                    .text_color(color(palette.muted))
                    .child(div().min_w_0().truncate().child(phase))
                    .when_some(count, |row, count| {
                        row.child(div().flex_shrink_0().child(count))
                    }),
            )
            .child(Progress::new().bg(color(palette.accent)).value(percentage))
            .child(accessibility::node(
                Some("migration-progress".into()),
                progress,
            ))
    }

    /// Confirmation page for a deletion plan.
    ///
    /// The explanation distinguishes deleting a library variant (which also
    /// removes its managed links) from deleting a link (which keeps its
    /// target) or an unmanaged installation.
    pub(super) fn delete_preview(&self, plan: &DeletePlan, cx: &Context<Self>) -> Div {
        let palette = Palette::current(cx);
        let language = self.language;
        let explanation = if plan.is_variant() {
            language.text(
                "The library version and its listed links will be permanently deleted. Migration history retains any original backups.",
                "此资料库版本及下列链接将被永久删除。已有的原件备份仍可从迁移记录恢复。",
            )
        } else if plan.is_link() {
            language.text(
                "The selected link will be permanently deleted. Its target stays in place.",
                "所选链接将被永久删除。链接指向的内容会保留。",
            )
        } else {
            language.text(
                "The selected installation will be permanently deleted.",
                "所选安装将被永久删除。",
            )
        };
        page(
            palette,
            language.text("Delete skill", "删除技能"),
            scroll("delete-preview")
                .flex()
                .flex_col()
                .gap_3()
                .child(subtle(palette, explanation))
                .child(
                    item(
                        palette,
                        plan.name.clone(),
                        display_path(&plan.location.path),
                    )
                    .when(!plan.location.readers.is_empty(), |row| {
                        row.child(subtle(
                            palette,
                            plan.location.readers.join(language.text(", ", "、")),
                        ))
                    }),
                )
                .when(!plan.links.is_empty(), |view| {
                    view.child(section_text(language.text("Managed links", "托管链接")))
                        .children(plan.links.iter().map(|link| {
                            let readers = if link.readers.is_empty() {
                                language.text("Managed link", "托管链接").to_owned()
                            } else {
                                link.readers.join(language.text(", ", "、"))
                            };
                            item(palette, readers, display_path(&link.path))
                        }))
                }),
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    control("cancel-delete", language.text("Cancel", "取消"))
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_panel(Panel::Detail, window, cx)
                        })),
                )
                .child(
                    control(
                        "confirm-delete",
                        language.text("Delete permanently", "永久删除"),
                    )
                    .danger()
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.apply_delete(window, cx))),
                ),
        )
    }

    /// Settings page: appearance, language, and registered skill folders.
    ///
    /// Roots are shown when they are usable, blocked, or read by a present
    /// tool; an absent tool's empty directory is omitted.
    pub(super) fn settings(&self, cx: &Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        page(
            palette,
            language.text("Settings", "设置"),
            scroll("settings-scroll")
                .flex()
                .flex_col()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(section_text(language.text("Appearance", "外观")))
                        .child(self.appearance_switch(cx)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(section_text(language.text("Font size", "字体大小")))
                        .child(self.font_size_switch(cx)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(section_text(language.text("Language", "语言")))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .child(
                                    control("language-en", "English")
                                        .outline()
                                        .disabled(self.busy)
                                        .selected(language == Language::English)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.choose_language(Language::English, window, cx)
                                        })),
                                )
                                .child(
                                    control("language-zh", "简体中文")
                                        .outline()
                                        .disabled(self.busy)
                                        .selected(language == Language::Chinese)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.choose_language(Language::Chinese, window, cx)
                                        })),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(section_text(language.text("Tools & folders", "工具与目录")))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    control(
                                        "batch",
                                        language.text("Preview migration", "预览迁移"),
                                    )
                                    .outline()
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.review_pending(window, cx);
                                    })),
                                )
                                .child(
                                    control(
                                        "history",
                                        language.text("Migration history", "迁移记录"),
                                    )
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
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(section_text(language.text("Skills folders", "技能目录")))
                                .child(
                                    primary(
                                        "add",
                                        language.text("Add folder", "添加目录"),
                                        self.busy,
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_panel(
                                            Panel::AddRoot {
                                                picked_path: None,
                                                back_to_settings: true,
                                            },
                                            window,
                                            cx,
                                        )
                                    })),
                                ),
                        )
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

    /// OpenBridge palettes plus a system-following mode.
    fn appearance_switch(&self, cx: &Context<Self>) -> Div {
        let language = self.language;
        div().flex().flex_wrap().items_center().gap_1().children(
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
                control(id, label)
                    .outline()
                    .disabled(self.busy)
                    .selected(self.appearance == mode)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_appearance(mode, window, cx)
                    }))
            }),
        )
    }

    /// Three interface sizes; Default restores the 16 px baseline.
    fn font_size_switch(&self, cx: &Context<Self>) -> Div {
        let language = self.language;
        div().flex().flex_wrap().items_center().gap_1().children(
            [
                (
                    FontSize::Small,
                    "font-size-small",
                    language.text("Small", "小"),
                ),
                (
                    FontSize::Default,
                    "font-size-default",
                    language.text("Default", "默认"),
                ),
                (
                    FontSize::Large,
                    "font-size-large",
                    language.text("Large", "大"),
                ),
            ]
            .into_iter()
            .map(|(size, id, label)| {
                control(id, label)
                    .outline()
                    .disabled(self.busy)
                    .selected(self.font_size == size)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_font_size(size, window, cx)
                    }))
            }),
        )
    }

    /// Add-folder form: tool name, path input, and folder picker.
    pub(super) fn add_root_view(&self, cx: &Context<Self>, back_to_settings: bool) -> Div {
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
                        .child(text_field(
                            "tool-name",
                            language.text("Tool name", "工具名称"),
                            &self.harness_field,
                            Role::TextInput,
                            self.busy,
                            cx,
                        )),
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
                                .child(div().flex_1().min_w_0().child(text_field(
                                    "folder-path",
                                    language.text("Folder path", "目录路径"),
                                    &self.path_field,
                                    Role::TextInput,
                                    self.busy,
                                    cx,
                                )))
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
                .child(self.back(cx, back_to_settings))
                .child(
                    primary(
                        "submit-root",
                        language.text("Add and scan", "添加并扫描"),
                        self.busy,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.add_folder(window, cx))),
                ),
        )
    }

    /// Confirmation page for link changes, grouped by skill in bulk mode.
    ///
    /// Every change lists all affected readers; a row that changes a shared
    /// directory is tagged so the user knows more than one tool is affected.
    pub(super) fn link_preview(
        &self,
        plan: &LinkPlan,
        bulk: Option<&BulkLinkPreview>,
        cx: &Context<Self>,
    ) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        let title = match bulk {
            Some(preview) if preview.enable => {
                language.text("Enable selected skills", "批量启用技能")
            }
            Some(_) => language.text("Disable selected skills", "批量停用技能"),
            None => language.text("Confirm deployment changes", "确认部署变更"),
        };
        page(
            palette,
            title,
            scroll("link-preview")
                .flex()
                .flex_col()
                .gap_4()
                .children(bulk.map(|preview| {
                    subtle(
                        palette,
                        preview.tool.clone().unwrap_or_else(|| {
                            language
                                .text("All detected tools", "所有已检测到的工具")
                                .into()
                        }),
                    )
                }))
                .when(plan.changes.is_empty(), |view| {
                    view.child(subtle(
                        palette,
                        language.text("No links need updating.", "没有需要修改的链接。"),
                    ))
                })
                .children(
                    plan.changes
                        .chunk_by(|a, b| a.skill_name == b.skill_name)
                        .map(|changes| {
                            div()
                                .when(bulk.is_some(), |section| {
                                    section.child(section_text(changes[0].skill_name.clone()))
                                })
                                .children(changes.iter().map(|change| {
                                    let readers = change.readers.join(language.text(", ", "、"));
                                    let action = if change.replacing() {
                                        match language {
                                            Language::English => {
                                                format!("Switch version for {readers}")
                                            }
                                            Language::Chinese => {
                                                format!("为 {readers} 切换版本")
                                            }
                                        }
                                    } else if change.enabling() {
                                        format!("{} {readers}", language.text("Enable", "启用"))
                                    } else {
                                        format!("{} {readers}", language.text("Disable", "停用"))
                                    };
                                    item(palette, action, display_path(&change.path))
                                    .when(
                                        change.readers.len() > 1,
                                        |row| {
                                            row.child(tag(
                                                palette,
                                                language.text("Multiple tools", "影响多个工具"),
                                                false,
                                            ))
                                        },
                                    )
                                }))
                        }),
                )
                .when(
                    plan.changes.iter().any(|change| change.replacing()),
                    |view| {
                        view.child(subtle(
                            palette,
                            language.text(
                                "Switching changes the tool’s link. Both versions stay in the library.",
                                "切换会更改工具的链接，两个版本都会保留在资料库。",
                            ),
                        ))
                    },
                )
                .children(plan.notes.iter().map(|item| issue(palette, language, item))),
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(self.back(cx, false))
                .child(
                    primary(
                        "apply-links",
                        language.text("Apply changes", "应用变更"),
                        self.busy || plan.changes.is_empty(),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.apply_links(window, cx))),
                ),
        )
    }

    /// Restorable migration history with one restore action per record.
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

    /// Scan diagnostics followed by the last operation's notes and pending
    /// cleanup messages.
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
                    self.snapshot.scan.diagnostics.is_empty() && !self.report.has_notices(),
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
                        .chain(&self.report.pending_cleanup)
                        .chain(&self.snapshot.scan.diagnostics)
                        .map(|item| issue(palette, language, item)),
                ),
            self.back(cx, false),
        )
    }

    /// Back button; `settings` selects the settings page instead of the
    /// detail view.
    pub(super) fn back(&self, cx: &Context<Self>, settings: bool) -> Button {
        let language = self.language;
        control("back", language.text("Back", "返回"))
            .disabled(self.busy)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_panel(
                    if settings {
                        Panel::Settings
                    } else {
                        Panel::Detail
                    },
                    window,
                    cx,
                );
            }))
    }
}
