//! Selection, loading, and saving for the skill package file browser.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use gpui::{AppContext, Context, Focusable, RenderImage, ScrollHandle, Window, point, px};
use gpui_component::input::InputState;
use skilldock::{
    i18n::LocalizedText as Text,
    library::{Document, Entry, Library, PackageItem, PackageItemKind, PackageSource},
};

use super::{
    Desktop, Selection, Tab,
    file_preview::{FilePreview, LoadedFile},
};

type FileRead = Result<LoadedFile, Text>;

#[derive(Default)]
pub(super) struct FileBrowser {
    owner: Option<Selection>,
    pub items: Vec<PackageItem>,
    pub selected: Option<PathBuf>,
    pub expanded: BTreeSet<PathBuf>,
    pub listed: bool,
    pub listing_error: Option<Text>,
    pub active: Option<FileRead>,
    pub hidden: bool,
    pub scroll: ScrollHandle,
    pub reading_scroll: ScrollHandle,
    retired_image: Option<Arc<RenderImage>>,
}

impl FileBrowser {
    pub fn invalidate(&mut self, selection: &Option<Selection>) {
        self.listed = false;
        self.listing_error = None;
        self.clear_active();
        if self.owner != *selection {
            self.owner = selection.clone();
            self.items.clear();
            self.selected = None;
            self.expanded.clear();
            self.scroll.set_offset(point(px(0.), px(0.)));
            self.reset_reading_scroll();
        }
    }

    fn clear_active(&mut self) {
        if let Some(Ok(file)) = self.active.take()
            && let FilePreview::Image(image) = file.preview
        {
            self.retired_image = Some(image);
        }
    }

    fn reset_reading_scroll(&self) {
        self.reading_scroll.set_offset(point(px(0.), px(0.)));
    }

    pub fn document(&self) -> Option<&Document> {
        self.active.as_ref()?.as_ref().ok()?.document.as_ref()
    }

    pub fn editable(&self) -> bool {
        matches!(&self.active, Some(Ok(file)) if file.editable)
    }

    pub fn visible(&self) -> impl Iterator<Item = &PackageItem> {
        self.items.iter().filter(|item| {
            item.path
                .ancestors()
                .skip(1)
                .take_while(|path| !path.as_os_str().is_empty())
                .all(|parent| self.expanded.contains(parent))
        })
    }
}

enum SelectedPackage {
    Variant(String),
    Entry(Box<Entry>),
}

impl SelectedPackage {
    fn source(&self) -> PackageSource<'_> {
        match self {
            Self::Variant(id) => PackageSource::Variant(id),
            Self::Entry(entry) => PackageSource::Entry(entry),
        }
    }
}

struct Listing {
    items: Vec<PackageItem>,
    selected: Option<(PathBuf, FileRead)>,
}

fn list_and_read(
    library: &Library,
    source: PackageSource<'_>,
    current: Option<&Path>,
) -> Result<Listing> {
    let items = library.package_files(source)?;
    let selected = current
        .filter(|path| {
            items
                .iter()
                .any(|item| item.path == *path && item.kind != PackageItemKind::Directory)
        })
        .or_else(|| {
            items
                .iter()
                .find(|item| {
                    item.path == Path::new("SKILL.md") && item.kind != PackageItemKind::Directory
                })
                .map(|item| item.path.as_path())
        })
        .map(|path| (path.to_owned(), read_file(library, source, path)))
        .or_else(|| {
            items
                .iter()
                .filter(|item| matches!(item.kind, PackageItemKind::File | PackageItemKind::Link))
                .find_map(|item| {
                    read_file(library, source, &item.path)
                        .ok()
                        .map(|file| (item.path.clone(), Ok(file)))
                })
        });
    Ok(Listing { items, selected })
}

fn read_file(library: &Library, source: PackageSource<'_>, path: &Path) -> FileRead {
    library
        .read_package_file(source, path)
        .map(|file| LoadedFile::new(path, file))
        .map_err(|error| Text::from_error(&error))
}

impl Desktop {
    fn selected_package(&self) -> Option<SelectedPackage> {
        match self.selection.as_ref()? {
            Selection::Library(id) => Some(SelectedPackage::Variant(id.clone())),
            Selection::Source(path) => self
                .group()?
                .entries
                .iter()
                .find(|entry| entry.source.path == *path)
                .map(|entry| SelectedPackage::Entry(Box::new(entry.clone()))),
        }
    }

    /// Lists the selected package and opens its active file in one background job.
    pub(super) fn load_selected(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.files.invalidate(&self.selection);
        let Some(package) = self.selected_package() else {
            return;
        };
        let current = self.files.selected.clone();
        self.work(
            window,
            cx,
            move |library| Ok(list_and_read(library, package.source(), current.as_deref())),
            |this, result, window, cx| {
                this.files.listed = true;
                let listing = match result {
                    Ok(listing) => listing,
                    Err(error) => {
                        this.files.listing_error = Some(Text::from_error(&error));
                        this.files.items.clear();
                        this.show_file(None, window, cx);
                        return;
                    }
                };
                this.show_listing(listing, window, cx);
            },
        );
    }

    fn show_listing(&mut self, listing: Listing, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.files.selected.take();
        self.files.items = listing.items;
        self.files.listed = true;
        self.files.listing_error = None;
        let directories: BTreeSet<_> = self
            .files
            .items
            .iter()
            .filter(|item| item.kind == PackageItemKind::Directory)
            .map(|item| &item.path)
            .collect();
        self.files
            .expanded
            .retain(|path| directories.contains(path));
        let active = listing.selected.map(|(path, file)| {
            if previous.as_ref() != Some(&path) {
                self.files.expanded.extend(
                    path.ancestors()
                        .skip(1)
                        .filter(|path| !path.as_os_str().is_empty())
                        .map(Path::to_owned),
                );
            }
            self.files.selected = Some(path);
            file
        });
        if previous != self.files.selected {
            self.files.reset_reading_scroll();
            if previous.is_some() {
                self.notice = Some((
                    Text::new(
                        "The selected file is no longer in this skill.",
                        "所选文件已不在此技能包中。",
                    ),
                    true,
                ));
            }
        }
        self.show_file(active, window, cx);
    }

    pub(super) fn activate_package_item(
        &mut self,
        item: &PackageItem,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        if item.kind == PackageItemKind::Directory {
            if let Some(issue) = &item.issue {
                self.notice = Some((issue.clone(), true));
            } else if !self.files.expanded.remove(&item.path) {
                self.files.expanded.insert(item.path.clone());
            }
            cx.notify();
            return;
        }
        if (self.files.selected.as_ref() == Some(&item.path)
            && matches!(self.files.active, Some(Ok(_))))
            || !self.may_leave(cx)
        {
            return;
        }
        let Some(package) = self.selected_package() else {
            return;
        };
        let path = item.path.clone();
        let issue = item.issue.clone();
        self.files.selected = Some(path.clone());
        self.files.clear_active();
        self.files.reset_reading_scroll();
        self.work(
            window,
            cx,
            move |library| {
                Ok(match issue {
                    Some(issue) => Err(issue),
                    None => read_file(library, package.source(), &path),
                })
            },
            |this, file, window, cx| this.show_file(Some(file), window, cx),
        );
    }

    fn show_file(&mut self, active: Option<FileRead>, window: &mut Window, cx: &mut Context<Self>) {
        self.files.clear_active();
        if let Some(image) = self.files.retired_image.take() {
            cx.drop_image(image, Some(window));
        }
        self.files.active = active;
        if self.tab == Tab::Edit && !self.files.editable() {
            self.tab = Tab::Read;
        }
        if self.files.editable() {
            self.load_editor(window, cx);
        }
    }

    fn load_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let file = self.selection.clone().zip(self.files.selected.clone());
        let Some(document) = self.files.document() else {
            return;
        };
        let editor = self.editor.read(cx);
        if self.editor_file == file && editor.value().as_ref() == document.text {
            return;
        }

        // InputState keeps its undo stack when set_value replaces the text.
        // Use a fresh editor when the file or its on-disk contents change.
        let focused = editor.focus_handle(cx).is_focused(window);
        self.editor = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .soft_wrap(true)
                .default_value(document.text.clone())
        });
        self.editor_file = file;
        self._editor_subscription = Self::watch_input(&self.editor, cx);
        if focused && self.tab == Tab::Edit {
            self.editor.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// Saves the selected file with the revision captured when it was opened.
    pub(super) fn save(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.busy || !self.files.editable() || !self.dirty(cx) {
            return;
        }
        let (Some(Selection::Library(id)), Some(path), Some(Ok(file))) = (
            self.selection.clone(),
            self.files.selected.clone(),
            self.files.active.as_ref(),
        ) else {
            return;
        };
        let revision = file
            .document
            .as_ref()
            .expect("editable file has text")
            .revision;
        let text = self.editor.read(cx).value().to_string();
        self.work(
            window,
            cx,
            move |library| {
                library.save_package_file(&id, &path, revision, &text)?;
                let snapshot = library.snapshot();
                let listing = list_and_read(library, PackageSource::Variant(&id), Some(&path));
                Ok((listing, snapshot))
            },
            |this, (listing, snapshot), window, cx| {
                let mut refresh_error = match snapshot {
                    Ok(snapshot) => {
                        this.record_scan(&snapshot);
                        this.update_snapshot(snapshot);
                        None
                    }
                    Err(error) => Some(error),
                };
                match listing {
                    Ok(listing) => this.show_listing(listing, window, cx),
                    Err(error) => {
                        this.files.invalidate(&this.selection);
                        this.show_file(None, window, cx);
                        refresh_error.get_or_insert(error);
                    }
                }
                match refresh_error {
                    None if this.notice.is_none() => {
                        this.notice = Some((
                            Text::new(
                                "Saved. Linked tools can read the updated file.",
                                "已保存。使用此版本的工具可以读取更新后的文件。",
                            ),
                            false,
                        ))
                    }
                    Some(error) => {
                        this.notice = Some((
                            Text::from_error(&error).prefixed(Text::new(
                                "Saved, but could not refresh the library",
                                "已保存，但无法刷新资料库",
                            )),
                            true,
                        ))
                    }
                    None => {}
                }
            },
        );
    }

    pub(super) fn open_package_file(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (Some(package), Some(path)) = (self.selected_package(), self.files.selected.clone())
        else {
            return;
        };
        self.work(
            window,
            cx,
            move |library| library.package_file_path(package.source(), &path),
            |_, path, _, cx| cx.open_with_system(&path),
        );
    }
}
