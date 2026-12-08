use gpui::{Context, Div, ParentElement, Styled, div};
use gpui_component::{Disableable, Sizable, Size};
use skilldock::{i18n::Language, library::SkillGroup};

use super::{Desktop, Filter, Palette, Panel, control, key, section_text, subtle};
use crate::desktop::Tab;

#[derive(Clone, Copy)]
enum ToolSkill<'a> {
    Managed { shared: bool },
    External,
    Unreadable,
    Available(&'a str),
    ChooseVersion,
    DamagedLibrary,
}

impl<'a> ToolSkill<'a> {
    fn for_group(group: &'a SkillGroup, tool: &str) -> Self {
        let mut installed = false;
        let mut readable = false;
        let mut external = false;
        let mut shared = false;
        for entry in &group.entries {
            let source = &entry.source;
            if !source.readers.iter().any(|reader| reader == tool) {
                continue;
            }
            installed = true;
            let can_read = source.target.is_some() && source.warning.is_none();
            readable |= can_read;
            external |= source.target.is_some() && entry.owned_by.is_none();
            shared |= can_read && source.readers.len() > 1;
        }
        if external && readable {
            return Self::External;
        }
        if readable {
            return Self::Managed { shared };
        }
        if installed {
            return Self::Unreadable;
        }

        let mut versions = group
            .variants
            .iter()
            .filter(|variant| variant.digest.is_some());
        match (versions.next(), versions.next()) {
            (Some(variant), None) => Self::Available(&variant.id),
            (Some(_), Some(_)) => Self::ChooseVersion,
            _ => Self::DamagedLibrary,
        }
    }

    fn enabled(self) -> bool {
        matches!(self, Self::Managed { .. } | Self::External)
    }

    fn copy(self, language: Language) -> (&'static str, &'static str, bool) {
        match self {
            Self::Managed { shared: true } => (
                language.text("Shared folder", "共享目录"),
                language.text("Disable", "停用"),
                false,
            ),
            Self::Managed { shared: false } => (
                language.text("Managed link", "托管链接"),
                language.text("Disable", "停用"),
                false,
            ),
            Self::External => (
                language.text("External copy", "外部副本"),
                language.text("Sources", "来源"),
                false,
            ),
            Self::Unreadable => (
                language.text("Unreadable source", "来源无法读取"),
                language.text("Sources", "来源"),
                true,
            ),
            Self::Available(_) => (
                language.text("In library", "资料库"),
                language.text("Enable", "启用"),
                false,
            ),
            Self::ChooseVersion => (
                language.text("Multiple versions", "多个版本"),
                language.text("Choose version", "选择版本"),
                false,
            ),
            Self::DamagedLibrary => (
                language.text("Library copy unreadable", "资料库副本无法读取"),
                language.text("Sources", "来源"),
                true,
            ),
        }
    }
}

impl Desktop {
    pub(super) fn tool_skill_list(
        &self,
        groups: &[&SkillGroup],
        tool: &str,
        searching: bool,
        cx: &Context<Self>,
    ) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        let (enabled, disabled): (Vec<_>, Vec<_>) = groups
            .iter()
            .map(|group| (*group, ToolSkill::for_group(group, tool)))
            .partition(|(_, skill)| skill.enabled());
        let sections = [
            (
                language.text("Enabled", "已启用"),
                language.text("This tool has no enabled skills", "此工具暂无已启用的技能"),
                enabled,
            ),
            (
                language.text("Not enabled", "未启用"),
                language.text("No additional library skills", "资料库暂无其他技能"),
                disabled,
            ),
        ];
        div()
            .flex()
            .flex_col()
            .gap_4()
            .children(sections.into_iter().map(|(title, empty, rows)| {
                let heading = div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .pb_1()
                    .child(section_text(title))
                    .child(subtle(palette, rows.len().to_string()));
                let section = div().child(heading);
                if rows.is_empty() {
                    section.child(div().px_3().py_2().child(subtle(
                        palette,
                        if searching {
                            language.text("No matching skills", "没有匹配的技能")
                        } else {
                            empty
                        },
                    )))
                } else {
                    section.children(rows.into_iter().map(|(group, skill)| {
                        let (state, action, warning) = skill.copy(language);
                        let row =
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .pr_2()
                                .child(self.skill_list_row(
                                    group,
                                    self.skill_button(group, state, warning, cx),
                                    cx,
                                ));
                        if self.bulk_selection.is_some() {
                            return row;
                        }
                        let name = group.name.clone();
                        let tool = tool.to_owned();
                        row.child(
                            control(key(format!("tool-action-{name}")), action)
                                .outline()
                                .with_size(Size::Small)
                                .flex_shrink_0()
                                .disabled(self.busy || !matches!(self.panel, Panel::Detail))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let Some(group) = this
                                        .snapshot
                                        .groups
                                        .iter()
                                        .find(|group| group.name == name)
                                    else {
                                        return;
                                    };
                                    let plan = match ToolSkill::for_group(group, &tool) {
                                        ToolSkill::Managed { .. } => {
                                            this.snapshot.plan_tool_disable(&name, &tool)
                                        }
                                        ToolSkill::Available(id) => this.snapshot.plan_links(
                                            &name,
                                            id,
                                            std::slice::from_ref(&tool),
                                            true,
                                        ),
                                        _ => {
                                            this.open_skill(
                                                name.clone(),
                                                Some(Tab::Sources),
                                                window,
                                                cx,
                                            );
                                            return;
                                        }
                                    };
                                    this.apply_tool_links(plan, &tool, window, cx);
                                })),
                        )
                    }))
                }
            }))
    }

    pub(super) fn tool_choosing_version(&self, group: &SkillGroup) -> Option<&str> {
        let Filter::Harness(tool) = &self.filter else {
            return None;
        };
        matches!(ToolSkill::for_group(group, tool), ToolSkill::ChooseVersion)
            .then_some(tool.as_str())
    }
}
