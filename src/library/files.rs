//! Browsing package contents and saving text in library versions.

use std::{
    fs::{self, File, Permissions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

use anyhow::{Result, ensure};

use super::{Document, Entry, Library, Shape, Text, ensure_unchanged_document, journal, read};
use crate::{
    discovery::Installation,
    i18n::LocalizedContext,
    package::{self, DOCUMENT_LIMIT, SKILL_FILE},
};

/// The version or installation whose files are being browsed.
#[derive(Clone, Copy)]
pub enum PackageSource<'a> {
    Variant(&'a str),
    Entry(&'a Entry),
    /// A source resolved directly from discovery, without a full snapshot.
    Installation(&'a Installation),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackageItemKind {
    Directory,
    File,
    Link,
    Other,
}

/// One row of the package tree, in depth-first display order.
#[derive(Clone, Debug)]
pub struct PackageItem {
    pub path: PathBuf,
    pub kind: PackageItemKind,
    pub issue: Option<Text>,
}

/// Contents buffered for the selected file only. Large files retain metadata.
#[derive(Debug)]
pub enum PackageContents {
    Text(Document),
    Bytes(Vec<u8>),
    TooLarge,
}

#[derive(Debug)]
pub struct PackageFile {
    pub contents: PackageContents,
    pub size: u64,
    pub primary: bool,
    pub editable: bool,
}

impl PackageFile {
    /// Fingerprints what the browser can display, including the size of unbuffered files.
    pub fn preview_revision(&self) -> (u64, Option<blake3::Hash>) {
        let revision = match &self.contents {
            PackageContents::Text(document) => Some(document.revision),
            PackageContents::Bytes(bytes) => Some(blake3::hash(bytes)),
            PackageContents::TooLarge => None,
        };
        (self.size, revision)
    }
}

struct Location {
    target: PathBuf,
    shape: Shape,
    primary: PathBuf,
}

impl Location {
    fn directory(target: PathBuf) -> Self {
        Self {
            target,
            shape: Shape::Directory,
            primary: PathBuf::from(SKILL_FILE),
        }
    }

    fn resolve(&self, path: &Path) -> Result<PathBuf> {
        let rejected = Text::new("Invalid path inside this skill", "技能包内的路径无效");
        ensure!(
            !path.as_os_str().is_empty()
                && path
                    .components()
                    .all(|part| matches!(part, Component::Normal(_))),
            rejected
        );
        if self.shape == Shape::File {
            ensure!(path == self.primary, rejected);
            return Ok(self.target.clone());
        }

        let actual = if path == self.primary {
            // The main document has historically been accepted by its canonical endpoint.
            self.target.join(path).canonicalize()
        } else {
            package::resolve_link(&self.target, path, |part| {
                part.starts_with(&self.target) || self.target.starts_with(part)
            })
        }
        .localized(Text::new(
            "The file is missing, inaccessible, or links outside this skill",
            "文件已丢失、无法访问或链接到技能包外",
        ))?;
        ensure!(
            actual.starts_with(&self.target) && actual != self.target,
            rejected
        );
        Ok(actual)
    }

    fn editable(&self, path: &Path, actual: &Path) -> bool {
        path == self.primary || actual == self.target.join(path)
    }

    fn validate_member_name(
        &self,
        path: &Path,
        actual: &Path,
        name: &str,
        text: &str,
    ) -> Result<()> {
        if self
            .resolve(&self.primary)
            .is_ok_and(|primary| primary == actual)
            || path == self.primary
        {
            ensure!(
                package::parse_metadata(text)?.name == name,
                Text::new(
                    format!("Keep the name {name} because existing deployments use it"),
                    format!("名称需保持为 {name}，已部署的目录使用这个名称")
                )
            );
        }
        Ok(())
    }
}

impl Library {
    fn package_location(&self, source: PackageSource<'_>) -> Result<Location> {
        match source {
            PackageSource::Variant(id) => {
                let (name, _) = self.variant_record(id)?;
                Ok(Location::directory(self.variant_folder(id, &name)))
            }
            PackageSource::Entry(entry) => Self::installation_location(&entry.source),
            PackageSource::Installation(source) => Self::installation_location(source),
        }
    }

    fn installation_location(source: &Installation) -> Result<Location> {
        let target = source.target.clone().localized(Text::new(
            "Could not read the skill path",
            "技能路径无法读取",
        ))?;
        Ok(match source.shape {
            Shape::Directory => Location::directory(target),
            Shape::File => Location {
                target,
                shape: Shape::File,
                primary: PathBuf::from(source.path.file_name().unwrap_or_default()),
            },
        })
    }

    /// Lists the selected package without reading file contents or following directory links.
    pub fn package_files(&self, source: PackageSource<'_>) -> Result<Vec<PackageItem>> {
        let location = self.package_location(source)?;
        if location.shape == Shape::File {
            return Ok(vec![PackageItem {
                path: location.primary,
                kind: PackageItemKind::File,
                issue: None,
            }]);
        }
        let mut items = Vec::new();
        list_directory(&location.target, Path::new(""), &mut items).localized(Text::new(
            "Could not list the skill files",
            "无法列出技能文件",
        ))?;
        Ok(items)
    }

    /// Reads a package member with a bounded allocation, using its package-relative path.
    pub fn read_package_file(&self, source: PackageSource<'_>, path: &Path) -> Result<PackageFile> {
        let location = self.package_location(source)?;
        let actual = location.resolve(path)?;
        let file = open_file(&actual)?;
        let size = file.metadata()?.len();
        let primary = path == location.primary;
        let contents = if size > DOCUMENT_LIMIT {
            PackageContents::TooLarge
        } else {
            let mut bytes = Vec::with_capacity(size as usize);
            file.take(DOCUMENT_LIMIT + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > DOCUMENT_LIMIT {
                PackageContents::TooLarge
            } else if !primary && is_binary(&bytes) {
                PackageContents::Bytes(bytes)
            } else {
                match String::from_utf8(bytes) {
                    Ok(text) => PackageContents::Text(Document {
                        revision: blake3::hash(text.as_bytes()),
                        text,
                    }),
                    Err(error) => PackageContents::Bytes(error.into_bytes()),
                }
            }
        };
        Ok(PackageFile {
            editable: matches!(source, PackageSource::Variant(_))
                && matches!(contents, PackageContents::Text(_))
                && location.editable(path, &actual),
            contents,
            size,
            primary,
        })
    }

    /// Opens a validated package member without handing out a pathname to reopen.
    pub fn open_package_file(&self, source: PackageSource<'_>, path: &Path) -> Result<File> {
        open_file(&self.package_location(source)?.resolve(path)?)
    }

    /// Reads the primary document of an installation.
    pub fn read_entry(&self, entry: &Entry) -> Result<Document> {
        self.read_primary(PackageSource::Entry(entry))
    }

    /// Reads the primary document of a library variant.
    pub fn read_variant(&self, id: &str) -> Result<Document> {
        self.read_primary(PackageSource::Variant(id))
    }

    fn read_primary(&self, source: PackageSource<'_>) -> Result<Document> {
        let location = self.package_location(source)?;
        let actual = location.resolve(&location.primary)?;
        with_parent(&actual, read)
    }

    /// Saves a library variant's primary document.
    pub fn save(&mut self, id: &str, revision: blake3::Hash, text: &str) -> Result<Document> {
        self.save_package_file(id, Path::new(SKILL_FILE), revision, text)
    }

    /// Atomically saves an existing text file, checking its revision before and after exchange.
    pub fn save_package_file(
        &mut self,
        id: &str,
        path: &Path,
        revision: blake3::Hash,
        text: &str,
    ) -> Result<Document> {
        let (name, _) = self.variant_record(id)?;
        let location = Location::directory(self.variant_folder(id, &name));
        let actual = location.resolve(path)?;
        ensure!(
            location.editable(path, &actual),
            Text::new(
                "Open the linked file in the tree to edit it",
                "请在目录树中打开链接指向的文件进行编辑"
            )
        );
        ensure!(
            text.len() as u64 <= DOCUMENT_LIMIT,
            Text::new("The document exceeds 8 MiB", "文档超过 8 MiB")
        );
        location.validate_member_name(path, &actual, &name, text)?;
        let (stamp, mode) = with_parent(&actual, |anchored| {
            let file = package::regular_file(anchored)?;
            let info = file.metadata()?;
            let current = read(anchored)?;
            ensure!(
                path == location.primary
                    || (!is_binary(current.text.as_bytes()) && !is_binary(text.as_bytes())),
                Text::new("Only text files can be edited", "只能编辑文本文件")
            );
            super::ensure_document_revision(&current, revision)?;
            Ok((
                format!("{}:{}", info.dev(), info.ino()),
                info.mode() & 0o777,
            ))
        })?;
        journal::change(
            &mut self.db,
            &actual,
            false,
            Some(stamp),
            |staged, _| {
                let mut output = File::options().write(true).create_new(true).open(staged)?;
                output.set_permissions(Permissions::from_mode(mode))?;
                output.write_all(text.as_bytes())?;
                output.sync_all()?;
                Ok(())
            },
            |_, original| {
                ensure_unchanged_document(original, revision)?;
                location.validate_member_name(path, &actual, &name, text)
            },
        )?;
        Ok(Document {
            text: text.to_owned(),
            revision: blake3::hash(text.as_bytes()),
        })
    }
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes.contains(&0) || bytes.starts_with(b"%PDF-")
}

fn with_parent<T>(path: &Path, use_file: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    let parent = journal::open_directory(path.parent().expect("a resolved file has a parent"))?;
    let anchored =
        journal::directory_handle(&parent).join(path.file_name().expect("resolved file name"));
    use_file(&anchored)
}

fn open_file(path: &Path) -> Result<File> {
    with_parent(path, package::regular_file)
}

fn list_directory(root: &Path, relative: &Path, items: &mut Vec<PackageItem>) -> Result<()> {
    let directory = journal::open_directory(&root.join(relative))?;
    let mut rows = fs::read_dir(journal::directory_handle(&directory))?
        .map(|entry| {
            let entry = entry?;
            let path = relative.join(entry.file_name());
            let (kind, issue) = match entry.file_type() {
                Ok(kind) if kind.is_dir() => (PackageItemKind::Directory, None),
                Ok(kind) if kind.is_file() => (PackageItemKind::File, None),
                Ok(kind) if kind.is_symlink() => (PackageItemKind::Link, None),
                _ => (
                    PackageItemKind::Other,
                    Some(Text::new("Unsupported file type", "不支持的文件类型")),
                ),
            };
            Ok(PackageItem { path, kind, issue })
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    rows.sort_unstable_by(|a, b| {
        let priority = |item: &PackageItem| match item.kind {
            _ if item.path == Path::new(SKILL_FILE) => 0,
            PackageItemKind::Directory => 1,
            _ => 2,
        };
        priority(a)
            .cmp(&priority(b))
            .then_with(|| a.path.cmp(&b.path))
    });
    for item in rows {
        let is_directory = item.kind == PackageItemKind::Directory;
        let index = items.len();
        items.push(item);
        if is_directory {
            let child = items[index].path.clone();
            if list_directory(root, &child, items).is_err() {
                items[index].issue =
                    Some(Text::new("Could not list this folder", "无法列出此目录"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn member_name_is_checked_again_after_the_primary_link_moves() -> Result<()> {
        let root = tempfile::tempdir()?;
        let location = Location::directory(root.path().canonicalize()?);
        let path = Path::new("b.md");
        let current = "---\nname: demo\ndescription: Demo\n---\n";
        let changed = "---\nname: renamed\ndescription: Demo\n---\n";
        let target = location.target.join(path);
        let primary = location.target.join(SKILL_FILE);
        fs::write(location.target.join("a.md"), current)?;
        fs::write(&target, current)?;
        symlink("a.md", &primary)?;
        location.validate_member_name(path, &target, "demo", changed)?;

        let mut db = rusqlite::Connection::open_in_memory()?;
        journal::initialize(&db)?;
        let result = journal::change(
            &mut db,
            &target,
            false,
            journal::identity(&target)?,
            |staged, _| {
                fs::write(staged, changed)?;
                fs::remove_file(&primary)?;
                symlink(path, &primary)?;
                Ok(())
            },
            |_, _| location.validate_member_name(path, &target, "demo", changed),
        );
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&primary)?, current);
        Ok(())
    }
}
