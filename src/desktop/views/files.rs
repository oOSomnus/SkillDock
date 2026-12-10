//! Package file tree and the shared reading and editing pane.

use accesskit::Role;
use gpui::{
    AnyElement, FocusHandle, KeyDownEvent, PathBuilder, SharedString, StatefulInteractiveElement,
    canvas, img, point, prelude::FluentBuilder,
};
use gpui_component::{Selectable, StyledExt, input::Input, tooltip::Tooltip};
use skilldock::library::{PackageItem, PackageItemKind};

use super::{
    Button, Context, Desktop, Disableable, Div, InteractiveElement, IntoElement, ParentElement,
    Styled, Window, accessibility, control, div, key, primary, px, scroll, subtle,
};
use crate::desktop::{
    Tab,
    file_preview::{FilePreview, LoadedFile},
    theme::*,
};

impl Desktop {
    pub(super) fn file_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        let narrow = window.viewport_size().width < px(925.);
        let editing = self.tab == Tab::Edit
            && self.files.editable()
            && self.editor_file.as_ref().is_some_and(|(owner, path)| {
                Some(owner) == self.selection.as_ref() && Some(path) == self.files.selected.as_ref()
            });
        let dirty = self.dirty(cx);
        let path = self
            .files
            .selected
            .as_ref()
            .map(|path| path.display().to_string());
        let toolbar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .min_h(px(48.))
            .px_3()
            .border_b_1()
            .border_color(color(palette.line))
            .flex_shrink_0()
            .when(self.files.hidden, |bar| {
                bar.child(self.file_tree_toggle(cx))
            })
            .when_some(path.clone(), |bar, path| {
                let label = SharedString::from(path);
                bar.child(
                    div()
                        .id("package-file-path")
                        .flex_1()
                        .min_w(px(60.))
                        .text_ellipsis()
                        .text_size(font_rem(14.))
                        .tooltip({
                            let label = label.clone();
                            move |window, cx| Tooltip::new(label.clone()).build(window, cx)
                        })
                        .child(label.clone())
                        .child(accessibility::label(Role::Label, label.to_string())),
                )
            })
            .when(editing, |bar| {
                bar.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .when(dirty, |actions| {
                            actions.child(subtle(palette, language.text("Unsaved", "未保存")))
                        })
                        .child(
                            control("discard", language.text("Discard", "放弃更改"))
                                .tooltip(language.text("Discard changes", "放弃更改"))
                                .disabled(self.busy || !dirty)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.discard(window, cx)),
                                ),
                        )
                        .child(
                            primary(
                                "save",
                                language.text("Save  Ctrl+S", "保存  Ctrl+S"),
                                self.busy || !dirty,
                            )
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                        ),
                )
            });

        let content = if editing {
            self.file_editor(path.unwrap_or_default())
        } else {
            self.reading_file(window, cx)
        };
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .when(!self.files.hidden, |panel| {
                panel.child(self.file_tree(narrow, window, cx))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(toolbar)
                    .child(content),
            )
    }

    fn file_tree_toggle(&self, cx: &Context<Self>) -> Button {
        let language = self.language;
        let label = if self.files.hidden {
            language.text("Show files", "显示文件")
        } else {
            language.text("Hide", "隐藏")
        };
        control("toggle-files", label)
            .tooltip(language.text("Toggle file sidebar", "切换文件侧栏"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.files.hidden = !this.files.hidden;
                cx.notify();
            }))
    }

    fn file_tree(&self, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let language = self.language;
        let palette = Palette::current(cx);
        let title = language.text("Files", "文件");
        let rows = self
            .files
            .visible()
            .map(|item| {
                let focus = window.use_keyed_state(
                    key(format!("file-focus:{:?}", item.path)),
                    cx,
                    |_, cx| cx.focus_handle(),
                );
                (item.clone(), focus.read(cx).clone())
            })
            .collect::<Vec<_>>();
        let tab_stop = rows
            .iter()
            .position(|(_, focus)| focus.is_focused(window))
            .or_else(|| {
                rows.iter()
                    .position(|(item, _)| self.files.selected.as_ref() == Some(&item.path))
            })
            .unwrap_or(0);
        let list = div()
            .id("package-tree-scroll")
            .track_scroll(&self.files.scroll)
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .px_1()
            .pb_2()
            .children(rows.iter().enumerate().map(|(index, (item, focus))| {
                self.file_tree_row(item, focus.clone(), index == tab_stop, cx)
            }))
            .on_key_down(cx.listener(move |this, event, window, cx| {
                this.navigate_file_tree(&rows, event, window, cx);
            }));
        div()
            .w(px(if narrow { 158. } else { 212. }))
            .flex()
            .flex_col()
            .flex_shrink_0()
            .min_h_0()
            .bg(color(palette.sidebar))
            .border_r_1()
            .border_color(color(palette.line))
            .child(
                div()
                    .h(px(48.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .font_semibold()
                    .child(title)
                    .child(self.file_tree_toggle(cx)),
            )
            .child(
                accessibility::region("package-file-tree", Role::Tree, title, list)
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0(),
            )
    }

    fn file_tree_row(
        &self,
        item: &PackageItem,
        focus: FocusHandle,
        tab_stop: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let palette = Palette::current(cx);
        let depth = item.path.components().count().saturating_sub(1);
        let name = item
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let path = item.path.display().to_string();
        let mut description = match &item.issue {
            Some(issue) => format!("{path}\n{}", issue.get(self.language)),
            None => path,
        };
        let is_folder = item.kind == PackageItemKind::Directory;
        let expanded = self.files.expanded.contains(&item.path);
        if is_folder {
            // The AT-SPI bridge does not expose AccessKit's expanded property.
            description.push('\n');
            description.push_str(if expanded {
                self.language.text("Expanded", "已展开")
            } else {
                self.language.text("Collapsed", "已折叠")
            });
        }
        let selected = self.files.selected.as_ref() == Some(&item.path);
        let item = item.clone();
        control(key(format!("package-item:{:?}", item.path)), name.clone())
            .tree_item(focus, tab_stop, depth, is_folder.then_some(expanded))
            .row(description.clone())
            .tooltip(description)
            .selected(selected)
            .disabled(self.busy)
            .w_full()
            .h(px(34.))
            .pl(px(depth.min(6) as f32 * 11.))
            .child(tree_glyph(item.kind, expanded, palette))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .text_size(font_rem(13.))
                    .text_ellipsis()
                    .child(name),
            )
            .on_click(
                cx.listener(move |this, _, window, cx| {
                    this.activate_package_item(&item, window, cx)
                }),
            )
    }

    fn navigate_file_tree(
        &mut self,
        rows: &[(PackageItem, FocusHandle)],
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || event.keystroke.modifiers.modified() {
            return;
        }
        let Some(index) = rows.iter().position(|(_, focus)| focus.is_focused(window)) else {
            return;
        };
        let item = &rows[index].0;
        let folder = item.kind == PackageItemKind::Directory;
        let expanded = self.files.expanded.contains(&item.path);
        let next = match event.keystroke.key.as_str() {
            "up" => index.checked_sub(1),
            "down" => Some(index + 1),
            "home" => Some(0),
            "end" => Some(rows.len() - 1),
            "right" if folder && !expanded => {
                self.activate_package_item(item, window, cx);
                None
            }
            "right" if folder => rows
                .get(index + 1)
                .filter(|(child, _)| child.path.parent() == Some(&item.path))
                .map(|_| index + 1),
            "left" if folder && expanded => {
                self.activate_package_item(item, window, cx);
                None
            }
            "left" => rows
                .iter()
                .position(|(parent, _)| item.path.parent() == Some(&parent.path)),
            _ => return,
        };
        if let Some(index) = next
            && let Some((_, focus)) = rows.get(index)
        {
            focus.focus(window);
            self.files.scroll.scroll_to_item(index);
            cx.notify();
        }
        cx.stop_propagation();
    }

    fn file_editor(&self, path: String) -> AnyElement {
        let disabled = self.busy || !self.files.editable();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .p_3()
            .child(
                Input::new(&self.editor)
                    .h_full()
                    .disabled(disabled)
                    .font_family(MONO)
                    .text_size(font_rem(14.))
                    .line_height(font_rem(22.)),
            )
            .child(accessibility::text_input(
                "skill-editor",
                path,
                self.editor.clone(),
                Role::MultilineTextInput,
                disabled,
            ))
            .into_any_element()
    }

    fn reading_file(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let palette = Palette::current(cx);
        let language = self.language;
        let content = match &self.files.active {
            Some(Ok(file)) => match &file.preview {
                FilePreview::Markdown { frontmatter, body } => {
                    let open = self.files.frontmatter_open;
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .when_some(frontmatter.as_ref(), |column, yaml| {
                            let toggle = if open {
                                language.text("Hide YAML front matter", "隐藏 YAML 元数据")
                            } else {
                                language.text("Show YAML front matter", "显示 YAML 元数据")
                            };
                            column
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .child(
                                            control("front-matter", toggle)
                                                .outline()
                                                .selected(open)
                                                .disabled(self.busy)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.files.frontmatter_open =
                                                        !this.files.frontmatter_open;
                                                    cx.notify();
                                                })),
                                        ),
                                )
                                .when(open, |column| {
                                    column.child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .p_3()
                                            .border_1()
                                            .border_color(color(palette.line))
                                            .bg(color(palette.sidebar))
                                            .font_family(MONO)
                                            .text_size(font_rem(14.))
                                            .line_height(font_rem(22.))
                                            .child(yaml.clone())
                                            .child(accessibility::label(
                                                Role::Label,
                                                yaml.to_string(),
                                            )),
                                    )
                                })
                        })
                        .child(body.render(window, cx))
                }
                FilePreview::Text(text) => div()
                    .font_family(MONO)
                    .text_size(font_rem(14.))
                    .line_height(font_rem(22.))
                    .child(text.clone())
                    .child(accessibility::label(Role::Label, text.to_string())),
                FilePreview::Image(image) => {
                    let extent = image.size(0);
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap_3()
                        .child(
                            img(image.clone())
                                .w(px(extent.width.0 as f32))
                                .max_w_full()
                                .h(px((extent.height.0 as f32).min(420.))),
                        )
                        .children(self.files.selected.as_ref().map(|path| {
                            accessibility::label(Role::Image, path.display().to_string())
                        }))
                        .child(self.attachment_details(file, None, cx))
                }
                FilePreview::ImageError => self.attachment_details(
                    file,
                    Some(language.text("This image could not be previewed.", "无法预览此图片。")),
                    cx,
                ),
                FilePreview::Attachment => self.attachment_details(file, None, cx),
                FilePreview::TooLarge => self.attachment_details(
                    file,
                    Some(language.text(
                        "This file exceeds the 8 MiB preview limit.",
                        "此文件超过 8 MiB 的预览上限。",
                    )),
                    cx,
                ),
            },
            Some(Err(error)) => self.file_load_error(error.get(language), cx),
            None if self.busy => subtle(palette, language.text("Loading files…", "正在加载文件…")),
            None => match &self.files.listing_error {
                Some(error) => self.file_load_error(error.get(language), cx),
                None => subtle(
                    palette,
                    language.text("No readable file is selected.", "请选择可读取的文件。"),
                ),
            },
        };
        scroll("package-reading")
            .track_scroll(&self.files.reading_scroll)
            .child(content)
            .into_any_element()
    }

    fn file_load_error(&self, message: &str, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap_2()
            .child(subtle(Palette::current(cx), message.to_owned()))
            .child(
                control("retry-file", self.language.text("Retry", "重试"))
                    .outline()
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.load_selected(window, cx))),
            )
    }

    fn attachment_details(
        &self,
        file: &LoadedFile,
        message: Option<&str>,
        cx: &Context<Self>,
    ) -> Div {
        let palette = Palette::current(cx);
        let language = self.language;
        let size = if file.size < 1024 {
            format!("{} B", file.size)
        } else if file.size < 1024 * 1024 {
            format!("{:.1} KiB", file.size as f64 / 1024.)
        } else {
            format!("{:.1} MiB", file.size as f64 / (1024. * 1024.))
        };
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .child(subtle(palette, size))
            .when_some(message, |view, message| {
                view.child(subtle(palette, message.to_owned()))
            })
            .child(
                control(
                    "open-attachment",
                    language.text("Open in system app", "用系统应用打开"),
                )
                .outline()
                .disabled(self.busy)
                .on_click(cx.listener(|this, _, window, cx| this.open_package_file(window, cx))),
            )
    }
}

fn tree_glyph(kind: PackageItemKind, expanded: bool, palette: &Palette) -> impl IntoElement {
    let ink = color(palette.muted);
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let at = |x, y| bounds.origin + point(px(x), px(y));
            let mut glyph = PathBuilder::stroke(px(1.3));
            match kind {
                PackageItemKind::Directory if expanded => {
                    glyph.move_to(at(3., 6.));
                    glyph.line_to(at(7., 10.));
                    glyph.line_to(at(11., 6.));
                }
                PackageItemKind::Directory => {
                    glyph.move_to(at(5., 3.));
                    glyph.line_to(at(9., 7.));
                    glyph.line_to(at(5., 11.));
                }
                PackageItemKind::Link => {
                    glyph.move_to(at(3., 11.));
                    glyph.line_to(at(11., 3.));
                    glyph.move_to(at(5., 3.));
                    glyph.line_to(at(11., 3.));
                    glyph.line_to(at(11., 9.));
                }
                _ => {
                    glyph.move_to(at(3., 2.));
                    glyph.line_to(at(8., 2.));
                    glyph.line_to(at(11., 5.));
                    glyph.line_to(at(11., 12.));
                    glyph.line_to(at(3., 12.));
                    glyph.close();
                    glyph.move_to(at(8., 2.));
                    glyph.line_to(at(8., 5.));
                    glyph.line_to(at(11., 5.));
                }
            }
            if let Ok(path) = glyph.build() {
                window.paint_path(path, ink);
            }
        },
    )
    .size(px(14.))
    .flex_shrink_0()
}
