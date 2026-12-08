//! Sidebar controls for selecting multiple skills and applying a link state
//! in bulk.

use std::collections::BTreeSet;

use gpui::prelude::FluentBuilder;
use gpui_component::checkbox::Checkbox;
use skilldock::i18n::Language;

use super::{
    Button, ButtonVariants, Context, Desktop, Disableable, Div, Filter, Panel, ParentElement,
    Sizable, Size, SkillGroup, Styled, control, div, key, subtle,
};
use crate::desktop::theme::*;

impl Desktop {
    /// Toggles bulk-selection mode; disabled outside the detail panel or when
    /// there is nothing to select.
    pub(super) fn bulk_mode_button(&self, empty: bool, cx: &Context<Self>) -> Button {
        let language = self.language;
        let selecting = self.bulk_selection.is_some();
        let label = if selecting {
            language.text("Done", "完成")
        } else {
            language.text("Select", "多选")
        };
        control("bulk-mode", label)
            .ghost()
            .with_size(Size::Small)
            .disabled(self.busy || !matches!(self.panel, Panel::Detail) || (empty && !selecting))
            .on_click(cx.listener(|this, _, _, cx| {
                this.bulk_selection = this.bulk_selection.is_none().then(BTreeSet::new);
                cx.notify();
            }))
    }

    /// Bulk selection summary, select-visible/clear actions, and enable or
    /// disable buttons.
    ///
    /// The count includes skills hidden by the current search; the summary
    /// says so, because applying a bulk action affects hidden selections too.
    pub(super) fn bulk_controls(
        &self,
        groups: &[&SkillGroup],
        selected: &BTreeSet<String>,
        cx: &Context<Self>,
    ) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        let visible: Vec<_> = groups.iter().map(|group| group.name.clone()).collect();
        let visible_selected = visible
            .iter()
            .filter(|name| selected.contains(*name))
            .count();
        let hidden = selected.len() - visible_selected;
        let count = selected.len();
        let summary = match (language, hidden) {
            (Language::English, 0) => format!("{count} selected"),
            (Language::Chinese, 0) => format!("已选 {count} 项"),
            (Language::English, _) => format!("{count} selected · {hidden} hidden by search"),
            (Language::Chinese, _) => format!("已选 {count} 项 · 搜索已隐藏 {hidden} 项"),
        };
        let disabled = self.busy || !matches!(self.panel, Panel::Detail);
        let no_targets = self.filter == Filter::All && self.snapshot.present_targets().is_empty();
        let action_disabled = disabled || selected.is_empty() || no_targets;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .pt_2()
            .pb_3()
            .border_t_1()
            .border_b_1()
            .border_color(color(palette.line))
            .child(subtle(palette, summary))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        control(
                            "bulk-select-visible",
                            language.text("Select results", "全选当前结果"),
                        )
                        .ghost()
                        .with_size(Size::Small)
                        .disabled(disabled || visible_selected == visible.len())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(selected) = &mut this.bulk_selection {
                                selected.extend(visible.iter().cloned());
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        control("bulk-clear", language.text("Clear", "清空"))
                            .ghost()
                            .with_size(Size::Small)
                            .disabled(disabled || selected.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(selected) = &mut this.bulk_selection {
                                    selected.clear();
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .child(
                div().flex().flex_wrap().gap_2().children(
                    [
                        (
                            "bulk-enable",
                            language.text("Enable selected", "批量启用"),
                            true,
                        ),
                        (
                            "bulk-disable",
                            language.text("Disable selected", "批量停用"),
                            false,
                        ),
                    ]
                    .into_iter()
                    .map(|(id, label, enable)| {
                        control(id, label)
                            .outline()
                            .with_size(Size::Small)
                            .disabled(action_disabled)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.plan_bulk_links(enable, cx);
                            }))
                    }),
                ),
            )
            .when(no_targets, |view| {
                view.child(subtle(
                    palette,
                    language.text("No detected tools", "暂无已检测的工具"),
                ))
            })
    }

    /// Wraps a skill button with a checkbox while bulk mode is active.
    pub(super) fn skill_list_row(
        &self,
        group: &SkillGroup,
        button: Button,
        cx: &Context<Self>,
    ) -> Div {
        div()
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .when_some(self.bulk_selection.as_ref(), |row, selected| {
                let name = group.name.clone();
                row.pl_2().gap_1().child(
                    Checkbox::new(key(format!("bulk-skill-{name}")))
                        .p_1()
                        .flex_shrink_0()
                        .checked(selected.contains(&name))
                        .disabled(self.busy || !matches!(self.panel, Panel::Detail))
                        .on_click(cx.listener(move |this, checked, _, cx| {
                            if let Some(selected) = &mut this.bulk_selection {
                                if *checked {
                                    selected.insert(name.clone());
                                } else {
                                    selected.remove(&name);
                                }
                                cx.notify();
                            }
                        })),
                )
            })
            .child(div().flex_1().min_w_0().child(button))
    }
}
