//! Selection, loading, and saving for the skill package file browser.

use std::{
    collections::BTreeSet,
    fs::{File, Permissions},
    io,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use anyhow::{Result, ensure};
use gpui::{AppContext, Context, Focusable, RenderImage, ScrollHandle, Window, point, px};
use gpui_component::input::InputState;
use skilldock::{
    i18n::LocalizedText as Text,
    library::{Document, Entry, Library, PackageItem, PackageItemKind, PackageSource, Snapshot},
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
    /// Whether the YAML front matter is expanded.
    pub frontmatter_open: bool,
    pub scroll: ScrollHandle,
    pub reading_scroll: ScrollHandle,
    retired_image: Option<Arc<RenderImage>>,
    // Desktop handlers can return before their app opens the copy.
    opened_attachments: Vec<tempfile::TempDir>,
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
            self.reset_reading_view();
        }
    }

    fn clear_active(&mut self) {
        if let Some(Ok(file)) = self.active.take()
            && let FilePreview::Image(image) = file.preview
        {
            self.retired_image = Some(image);
        }
    }

    fn reset_reading_view(&mut self) {
        self.frontmatter_open = false;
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

pub(super) struct MemberFreshness {
    selection: Selection,
    path: PathBuf,
    revision: (u64, Option<blake3::Hash>),
}

impl MemberFreshness {
    pub fn is_stale(&self, library: &Library, snapshot: &Snapshot) -> bool {
        let source = match &self.selection {
            Selection::Library(id) => PackageSource::Variant(id),
            Selection::Source(path) => {
                let Some(entry) = snapshot
                    .groups
                    .iter()
                    .flat_map(|group| &group.entries)
                    .find(|entry| &entry.source.path == path)
                else {
                    return true;
                };
                PackageSource::Entry(entry)
            }
        };
        library
            .read_package_file(source, &self.path)
            .map_or(true, |file| file.preview_revision() != self.revision)
    }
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
            let mut first_failure = None;
            for item in items
                .iter()
                .filter(|item| matches!(item.kind, PackageItemKind::File | PackageItemKind::Link))
            {
                match read_file(library, source, &item.path) {
                    Ok(file) => return Some((item.path.clone(), Ok(file))),
                    Err(error) => {
                        first_failure.get_or_insert_with(|| (item.path.clone(), Err(error)));
                    }
                }
            }
            first_failure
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

    pub(super) fn active_member_freshness(&self) -> Option<MemberFreshness> {
        let path = self.files.selected.as_ref()?;
        let file = self.files.active.as_ref()?.as_ref().ok()?;
        if path == Path::new("SKILL.md") && file.document.is_some() {
            return None; // The scan already reads the primary document.
        }
        Some(MemberFreshness {
            selection: self.selection.clone()?,
            path: path.clone(),
            revision: file.revision,
        })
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
        self.work_result(
            window,
            cx,
            move |library, _| list_and_read(library, package.source(), current.as_deref()),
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
            self.files.reset_reading_view();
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
        self.files.reset_reading_view();
        self.work_result(
            window,
            cx,
            move |library, _| {
                Ok(match issue {
                    Some(issue) => Err(issue),
                    None => read_file(library, package.source(), &path),
                })
            },
            |this, result, window, cx| {
                let file = result.unwrap_or_else(|error| Err(Text::from_error(&error)));
                this.show_file(Some(file), window, cx);
            },
        );
    }

    fn show_file(&mut self, active: Option<FileRead>, window: &mut Window, cx: &mut Context<Self>) {
        self.files.clear_active();
        if let Some(image) = self.files.retired_image.take() {
            cx.drop_image(image, Some(window));
        }
        self.files.active = active;
        let read_only = match &self.files.active {
            Some(Ok(file)) => !file.editable,
            Some(Err(_)) => false,
            None => self.files.listing_error.is_none(),
        };
        if self.tab == Tab::Edit && read_only {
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
            move |library| {
                let file = library.open_package_file(package.source(), &path)?;
                Ok((file, path))
            },
            |_, (mut file, path), window, cx| {
                let task = cx.background_executor().spawn(async move {
                    let directory = tempfile::Builder::new()
                        .prefix("skilldock-open-")
                        .permissions(Permissions::from_mode(0o700))
                        .tempdir()?;
                    let copy = directory
                        .path()
                        .join(path.file_name().expect("validated file name"));
                    let mut output = File::options()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&copy)?;
                    io::copy(&mut file, &mut output)?;
                    drop(output);
                    let status = Command::new("xdg-open").arg(&copy).status()?;
                    ensure!(status.success(), "xdg-open: {status}");
                    Ok::<_, anyhow::Error>(directory)
                });
                cx.spawn_in(window, async move |view, cx| {
                    let result = task.await;
                    let _ = cx.update(|_, cx| {
                        view.update(cx, |this, cx| match result {
                            Ok(directory) => this.files.opened_attachments.push(directory),
                            Err(error) => {
                                this.notice = Some((
                                    Text::from_error(&error).prefixed(Text::new(
                                        "Could not open this file in a system app",
                                        "无法用系统应用打开此文件",
                                    )),
                                    true,
                                ));
                                cx.notify();
                            }
                        })
                    });
                })
                .detach();
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skilldock::discovery::Environment;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn default_selection_preserves_the_first_error_only_when_no_file_opens() -> Result<()> {
        let home = tempfile::tempdir()?;
        let pack = home.path().join(".agents/skills/demo");
        fs::create_dir_all(&pack)?;
        fs::write(pack.join("SKILL.md"), "---\nname: demo\n---\n")?;
        let library = Library::open(Environment::under(home.path().to_owned(), None))?;
        let snapshot = library.snapshot()?;
        let source = PackageSource::Entry(&snapshot.groups[0].entries[0]);
        fs::remove_file(pack.join("SKILL.md"))?;
        symlink("missing-first", pack.join("a.md"))?;
        symlink("missing-second", pack.join("b.md"))?;
        let (path, result) = list_and_read(&library, source, None)?.selected.unwrap();
        assert_eq!(path, Path::new("a.md"));
        assert!(result.is_err());

        fs::write(pack.join("usable.txt"), "Usable")?;
        let (path, result) = list_and_read(&library, source, None)?.selected.unwrap();
        assert_eq!(path, Path::new("usable.txt"));
        assert!(result.is_ok());
        Ok(())
    }

    #[test]
    fn member_freshness_uses_the_opened_bytes_when_scan_digests_match() -> Result<()> {
        let home = tempfile::tempdir()?;
        let pack = home.path().join(".agents/skills/demo");
        fs::create_dir_all(&pack)?;
        fs::write(pack.join("SKILL.md"), "---\nname: demo\n---\n")?;
        let path = PathBuf::from("attachment");
        fs::write(pack.join(&path), b"\0A")?;
        let library = Library::open(Environment::under(home.path().to_owned(), None))?;
        let before = library.snapshot()?;
        let entry = &before.groups[0].entries[0];

        fs::write(pack.join(&path), b"\0B")?;
        let file = library.read_package_file(PackageSource::Entry(entry), &path)?;
        let member = MemberFreshness {
            selection: Selection::Source(entry.source.path.clone()),
            path: path.clone(),
            revision: file.preview_revision(),
        };
        fs::write(pack.join(path), b"\0A")?;
        let after = library.snapshot()?;
        assert_eq!(entry.digest, after.groups[0].entries[0].digest);
        assert!(member.is_stale(&library, &after));
        Ok(())
    }
}
