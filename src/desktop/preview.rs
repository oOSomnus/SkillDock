//! Markdown preview built from GPUI components.
//!
//! Lists are rendered as native rows because the component library's Markdown
//! widget collapses list-item text columns. Everything else is delegated to the
//! widget after sanitization.

use std::ops::Range;

use accesskit::{Node, Role};
use gpui::{AnyElement, App, IntoElement, ParentElement, SharedString, Styled, Window, div, px};
use gpui_component::text::{TextView, TextViewStyle};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use super::{
    accessibility,
    theme::{BODY, Palette, color, font_rem},
};
use gpui_component::ActiveTheme;

/// A parsed document: a sequence of Markdown blocks and native list rows.
pub(super) struct Preview(Vec<Block>);

/// One rendered block.
enum Block {
    /// Markdown rendered by the component library.
    Markdown(SharedString, Vec<SpokenBlock>),
    /// A native list; each row has a marker and nested content.
    List(Vec<(String, Preview)>),
}

struct SpokenBlock {
    text: String,
    heading: Option<u8>,
}

impl Block {
    fn markdown(text: &str) -> Self {
        let source = safe_markdown(text);
        let mut spoken = Vec::new();
        let mut text = String::new();
        let mut heading = None;
        for event in Parser::new_ext(&source, options()) {
            match event {
                Event::Start(Tag::Heading { level, .. }) => heading = Some(level as u8),
                Event::Text(content) | Event::Code(content) => text.push_str(&content),
                Event::SoftBreak | Event::HardBreak => text.push('\n'),
                Event::End(
                    TagEnd::Paragraph
                    | TagEnd::Heading(_)
                    | TagEnd::CodeBlock
                    | TagEnd::TableRow
                    | TagEnd::Item,
                ) => {
                    if !text.trim().is_empty() {
                        spoken.push(SpokenBlock {
                            text: std::mem::take(&mut text),
                            heading: heading.take(),
                        });
                    }
                }
                Event::End(TagEnd::TableCell) => text.push(' '),
                _ => {}
            }
        }
        if !text.trim().is_empty() {
            spoken.push(SpokenBlock { text, heading });
        }
        Self::Markdown(source.into(), spoken)
    }
}

/// Byte ranges of one outer list in the source Markdown.
struct ListSource {
    /// Range of the whole list, including its marker.
    range: Range<usize>,
    /// The list's starting number, or `None` for a bullet list.
    start: Option<u64>,
    /// Content ranges of the list's items.
    items: Vec<Range<usize>>,
}

impl Preview {
    /// Parses `markdown` into native blocks.
    pub(super) fn new(markdown: &str) -> Self {
        Self::parse(markdown, 0)
    }

    /// Recursively splits outer lists into native rows.
    ///
    /// Hidden invariants:
    /// - nesting is capped at 8; deeper content is rendered as one Markdown
    ///   block to bound recursion;
    /// - text outside lists stays a Markdown block, preserving one renderer
    ///   for headings, code, and tables;
    /// - list item text is sanitized recursively.
    fn parse(markdown: &str, nesting: usize) -> Self {
        if nesting >= 8 {
            return Self(vec![Block::markdown(markdown)]);
        }
        let mut blocks = Vec::new();
        let mut previous = 0;
        for list in outer_lists(markdown) {
            let before = &markdown[previous..list.range.start];
            if !before.trim().is_empty() {
                blocks.push(Block::markdown(before));
            }
            let rows = list
                .items
                .into_iter()
                .enumerate()
                .map(|(index, item)| {
                    let marker = list.start.map_or_else(
                        || "•".to_owned(),
                        |start| format!("{}.", start.saturating_add(index as u64)),
                    );
                    let item = strip_marker(&markdown[item]);
                    (marker, Self::parse(&item, nesting + 1))
                })
                .collect();
            blocks.push(Block::List(rows));
            previous = list.range.end;
        }
        let after = &markdown[previous..];
        if !after.trim().is_empty() {
            blocks.push(Block::markdown(after));
        }
        Self(blocks)
    }

    /// Renders the parsed document into one element tree.
    pub(super) fn render(&self, window: &mut Window, cx: &mut App) -> AnyElement {
        let mut key = 0;
        self.render_blocks(&mut key, window, cx)
    }

    /// Renders blocks, using `key` to give each Markdown widget a unique id.
    ///
    /// Hidden invariant: `key` must be shared across the whole tree, otherwise
    /// two list items with identical source text would reuse a widget id.
    fn render_blocks(&self, key: &mut usize, window: &mut Window, cx: &mut App) -> AnyElement {
        let palette = Palette::current(cx);
        let block_id = if cx.theme().is_dark() {
            "dark-preview-block"
        } else {
            "light-preview-block"
        };
        let heading = TextViewStyle {
            heading_base_font_size: font_rem(14.).to_pixels(cx.theme().font_size),
            ..Default::default()
        };
        let children = self
            .0
            .iter()
            .map(|block| match block {
                Block::Markdown(markdown, spoken) => {
                    *key += 1;
                    let content =
                        TextView::markdown((block_id, *key), markdown.clone(), window, cx)
                            .style(heading.clone())
                            .selectable(true)
                            .w_full()
                            .text_size(font_rem(BODY))
                            .line_height(font_rem(24.));
                    div()
                        .relative()
                        .w_full()
                        .child(content)
                        .children(spoken.iter().map(|block| {
                            let mut node = Node::new(if block.heading.is_some() {
                                Role::Heading
                            } else {
                                Role::Label
                            });
                            if let Some(level) = block.heading {
                                node.set_level(level.into());
                                node.set_label(block.text.as_str());
                            } else {
                                node.set_value(block.text.as_str());
                            }
                            accessibility::node(None, node)
                        }))
                        .into_any_element()
                }
                Block::List(rows) => div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(rows.iter().map(|(label, item)| {
                        div()
                            .w_full()
                            .flex()
                            .items_start()
                            .gap_2()
                            .line_height(font_rem(24.))
                            .child(
                                div()
                                    .min_w(px(15.))
                                    .flex_shrink_0()
                                    .text_color(color(palette.muted))
                                    .child(label.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(item.render_blocks(key, window, cx)),
                            )
                    }))
                    .into_any_element(),
            })
            .collect::<Vec<_>>();
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .children(children)
            .into_any_element()
    }
}

/// Finds byte ranges of top-level lists and their direct items.
///
/// Hidden invariant: only depth-0 lists are extracted; nested lists are left
/// inside their item's range so [`Preview::parse`] can recurse into them.
/// Ranges come from the parser's offset iterator, so slicing is always on
/// valid UTF-8 boundaries.
fn outer_lists(markdown: &str) -> Vec<ListSource> {
    let mut lists = Vec::new();
    let mut depth = 0;
    let mut active: Option<ListSource> = None;
    for (event, range) in Parser::new_ext(markdown, options()).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if let (0, Tag::List(start)) = (depth, &tag) {
                    active = Some(ListSource {
                        range: range.clone(),
                        start: *start,
                        items: Vec::new(),
                    });
                }
                if let (1, Tag::Item, Some(list)) = (depth, &tag, active.as_mut()) {
                    list.items.push(range);
                }
                depth += 1;
            }
            Event::End(_) => {
                depth -= 1;
                if depth == 0
                    && let Some(list) = active.take()
                {
                    lists.push(list);
                }
            }
            _ => {}
        }
    }
    lists
}

/// Removes a list item's marker and the indentation of its continuation lines.
///
/// A five-space pad after the marker is treated as an indented code block and
/// keeps one leading space, matching Markdown list semantics. The dedent is
/// capped at eight spaces so an unusual item cannot strip content.
fn strip_marker(markdown: &str) -> String {
    let mut lines = markdown.lines();
    let Some(first) = lines.next() else {
        return String::new();
    };
    let trimmed = first.trim_start();
    let marker_width = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    let padding = &trimmed[marker_width..];
    let content = if padding.starts_with("     ") {
        &padding[1..]
    } else {
        padding.trim_start()
    };
    let indent = " ".repeat((first.len() - content.len()).min(8));
    let mut text = content.to_owned();
    for line in lines {
        text.push('\n');
        text.push_str(line.strip_prefix(&indent).unwrap_or(line));
    }
    text
}

/// Parser options shared by sanitization and list extraction.
fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH
}

/// Re-serializes Markdown with unsafe constructs neutralized.
///
/// Raw HTML becomes inline code, and images and links are dropped so a skill
/// document cannot load remote content or navigate the preview. If
/// serialization fails, the original text is wrapped in a fenced code block to
/// display it verbatim.
fn safe_markdown(markdown: &str) -> String {
    let events = Parser::new_ext(markdown, options()).filter_map(|event| match event {
        Event::Html(text) | Event::InlineHtml(text) => Some(Event::Code(text)),
        Event::Start(Tag::Image { .. } | Tag::Link { .. })
        | Event::End(TagEnd::Image | TagEnd::Link) => None,
        event => Some(event),
    });
    let mut sanitized = String::new();
    if pulldown_cmark_to_cmark::cmark(events, &mut sanitized, options()).is_err() {
        return format!("~~~~\n{}\n~~~~", markdown.replace("~~~~", "~ ~~~"));
    }
    sanitized
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Indented code immediately after a list marker survives marker removal.
    #[test]
    fn keeps_indented_code_inside_a_list_item() {
        let document = Preview::new("-     echo hello\n");
        let Block::List(items) = &document.0[0] else {
            panic!("missing list")
        };
        let Block::Markdown(item, _) = &items[0].1.0[0] else {
            panic!("missing item text")
        };
        assert!(
            Parser::new(item.as_str())
                .any(|event| matches!(event, Event::Start(Tag::CodeBlock(_))))
        );
    }

    /// Ordered markers, text, and nested lists are preserved in native rows.
    #[test]
    fn keeps_list_text_and_nesting_in_the_native_preview() {
        let document = Preview::new("# Review\n\n3. First\n   - Nested **item**\n4. Second\n");
        let Block::List(items) = &document.0[1] else {
            panic!("missing list")
        };
        assert_eq!(items[0].0, "3.");
        assert_eq!(items[1].0, "4.");
        let Block::Markdown(first, _) = &items[0].1.0[0] else {
            panic!("missing first item")
        };
        assert_eq!(first.as_str(), "First");
        assert!(matches!(items[0].1.0[1], Block::List(_)));
    }
}
