//! Sidebar controls for selecting multiple skills and applying a link state
//! in bulk.

use std::collections::BTreeSet;

use gpui::prelude::FluentBuilder;
use skilldock::i18n::Language;

use super::{
    Button, Context, Desktop, Disableable, Div, Filter, Panel, ParentElement, SkillGroup, Styled,
    control, div, subtle,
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
                        ("bulk-enable", language.text("Enable", "批量启用"), true),
                        ("bulk-disable", language.text("Disable", "批量停用"), false),
                    ]
                    .into_iter()
                    .map(|(id, label, enable)| {
                        control(id, label)
                            .outline()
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
}
