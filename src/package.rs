//! Package inspection, hashing, and copying.
//!
//! A package is either a skill directory or a single Markdown document.
//! Revisions are content hashes used as optimistic locks: they must change
//! whenever something a reader can observe changes, and stay stable otherwise.

use crate::i18n::{LocalizedContext, LocalizedText as Text};

use std::{
    fmt,
    fs::{self, File},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
};

use anyhow::{Result, bail, ensure};
use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, Visitor},
};

use crate::discovery::Shape;

mod cache;
pub(crate) use cache::FileCache;

/// The document every directory package must contain.
pub(crate) const SKILL_FILE: &str = "SKILL.md";
/// Upper bound for one document, so a bogus package cannot exhaust memory.
pub(crate) const DOCUMENT_LIMIT: u64 = 8 * 1024 * 1024;
/// Upper bound for YAML front matter, so parsing and extraction stay small.
///
/// Real metadata is a few hundred bytes; the extra room keeps unusually long
/// descriptions valid without letting a crafted document spend the whole
/// document limit on YAML.
pub(crate) const FRONTMATTER_LIMIT: usize = 1024 * 1024;

/// The parts of the YAML front matter SkillDock reads.
#[derive(Clone)]
pub(crate) struct Metadata {
    /// Declared skill name; see [`valid_name`].
    pub name: String,
    /// Optional human-readable summary.
    pub description: String,
}

/// Returns whether `name` is a portable skill name: 1-64 bytes of lowercase
/// ASCII letters, digits, and single interior hyphens.
///
/// The name becomes a path component under tool roots, so separators, dots,
/// case variants, and whitespace are rejected.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Opens `path` as a regular file without following a final symlink.
///
/// `NONBLOCK` keeps a FIFO from hanging the open; the `is_file` check then
/// rejects everything that is not a regular file.
pub(crate) fn regular_file(path: &Path) -> Result<File> {
    regular_file_with_metadata(path).map(|(file, _)| file)
}

fn regular_file_with_metadata(path: &Path) -> Result<(File, fs::Metadata)> {
    use rustix::fs::{Mode, OFlags, open};

    let fd = open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .with_localized(|| {
        Text::new(
            format!("Could not read {}", path.display()),
            format!("无法读取 {}", path.display()),
        )
    })?;
    let file = File::from(fd);
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!(Text::new(
            format!("Expected a regular file at {}", path.display()),
            format!("不是普通文件：{}", path.display())
        ));
    }
    Ok((file, metadata))
}

/// Reads a UTF-8 document of at most [`DOCUMENT_LIMIT`] bytes.
///
/// Reads one byte past the limit so a document of exactly the limit stays
/// valid while anything larger is rejected.
pub(crate) fn read_document(path: &Path) -> Result<String> {
    read_open_document(regular_file(path)?, path)
}

fn read_open_document(file: impl Read, path: &Path) -> Result<String> {
    let mut text = String::new();
    file.take(DOCUMENT_LIMIT + 1)
        .read_to_string(&mut text)
        .with_localized(|| {
            Text::new(
                format!("Could not read {} as UTF-8", path.display()),
                format!("无法读取 UTF-8 文档 {}", path.display()),
            )
        })?;
    if text.len() as u64 > DOCUMENT_LIMIT {
        bail!(Text::new("The document exceeds 8 MiB", "文档超过 8 MiB"));
    }
    Ok(text)
}

/// The parts of a document needed by a snapshot.
#[derive(Clone)]
pub(crate) struct DocumentSummary {
    pub revision: blake3::Hash,
    pub metadata: std::result::Result<Metadata, Text>,
}

pub(crate) fn document_summary(
    path: &Path,
    files: Option<&mut FileCache>,
) -> Result<DocumentSummary> {
    if let Some(files) = files {
        files.document(path)
    } else {
        summarize_document(regular_file(path)?, path)
    }
}

fn summarize_document(file: impl Read, path: &Path) -> Result<DocumentSummary> {
    let text = read_open_document(file, path)?;
    Ok(DocumentSummary {
        revision: blake3::hash(text.as_bytes()),
        metadata: parse_metadata(&text).map_err(|error| Text::from_error(&error)),
    })
}

/// Splits the optional YAML front matter from the Markdown body.
///
/// Returns `None` unless the first line is `---` and a later unindented line
/// closes it with `---` or `...`. A UTF-8 BOM, CRLF line endings, spaces or
/// tabs after a delimiter, and a closing line at the end of the file are
/// accepted; the delimiters themselves are not part of either returned slice.
pub(crate) fn document_parts(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (marker, remainder) = text.split_once('\n')?;
    if marker.trim_end_matches(['\r', ' ', '\t']) != "---" {
        return None;
    }
    let mut offset = 0;
    for line in remainder.split_inclusive('\n') {
        let closed = line.trim_end_matches(['\r', '\n', ' ', '\t']);
        if closed == "---" || closed == "..." {
            return Some((&remainder[..offset], &remainder[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

/// Splits the front matter the preview may show from the Markdown body.
///
/// Returns `None` unless the front matter is a YAML mapping within
/// [`FRONTMATTER_LIMIT`]. Values are skipped while validating, so YAML
/// aliases never expand; anything else stays in the Markdown preview.
pub(crate) fn frontmatter_parts(text: &str) -> Option<(&str, &str)> {
    let (frontmatter, body) = document_parts(text)?;
    (frontmatter.len() <= FRONTMATTER_LIMIT && is_mapping(frontmatter))
        .then_some((frontmatter, body))
}

/// Whether `frontmatter` parses as a top-level YAML mapping.
fn is_mapping(frontmatter: &str) -> bool {
    serde_yaml_ng::from_str::<AnyMapping>(frontmatter).is_ok()
}

/// Accepts any YAML mapping and discards its entries.
///
/// Unlike [`serde_yaml_ng::Value`], skipped values are never materialized, so
/// alias expansion is bounded by the frontmatter length.
struct AnyMapping;

impl<'de> Deserialize<'de> for AnyMapping {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct MappingVisitor;

        impl<'de> Visitor<'de> for MappingVisitor {
            type Value = AnyMapping;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a YAML mapping")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(AnyMapping)
            }
        }

        deserializer.deserialize_any(MappingVisitor)
    }
}

/// The front matter fields the library reads; other fields are skipped.
#[derive(Deserialize)]
struct MetadataFields {
    name: Option<String>,
    description: Option<String>,
}

/// Parses `name` (required) and `description` (optional) from the front
/// matter. Other fields are ignored.
pub(crate) fn parse_metadata(text: &str) -> Result<Metadata> {
    let (frontmatter, _) = document_parts(text).localized(Text::new(
        "YAML front matter is missing",
        "缺少 YAML frontmatter",
    ))?;
    ensure!(
        frontmatter.len() <= FRONTMATTER_LIMIT,
        Text::new(
            "The YAML front matter is too large",
            "YAML frontmatter 过大"
        )
    );
    let fields: MetadataFields = serde_yaml_ng::from_str(frontmatter).localized(Text::new(
        "Could not parse the YAML front matter",
        "YAML frontmatter 无法解析",
    ))?;
    let name = fields
        .name
        .localized(Text::new("The skill name is missing", "缺少技能名称"))?;
    Ok(Metadata {
        name,
        description: fields.description.unwrap_or_default(),
    })
}

/// Hashes a package for change detection and linking.
///
/// Symlinks are validated: every link and the `SKILL.md` document must
/// resolve inside a directory package.
pub(crate) fn revision(source: &Path, shape: Shape) -> Result<blake3::Hash> {
    revision_with_cache(source, shape, None)
}

pub(crate) fn revision_with_cache(
    source: &Path,
    shape: Shape,
    files: Option<&mut FileCache>,
) -> Result<blake3::Hash> {
    package_revision(source, shape, true, files)
}

/// Hashes a package for deletion confirmation without validating links.
///
/// Deletion must still work when a package contains a broken or outward link,
/// because SkillDock would otherwise be unable to remove that entry.
pub(crate) fn deletion_revision(source: &Path, shape: Shape) -> Result<blake3::Hash> {
    let info = fs::symlink_metadata(source)?;
    ensure!(
        match shape {
            Shape::Directory => info.is_dir(),
            Shape::File => info.is_file(),
        },
        Text::new("The package type changed", "软件包类型已更改")
    );
    package_revision(source, shape, false, None)
}

/// Shared revision implementation. `validate_links` additionally enforces
/// that `SKILL.md` and all symlinks stay inside a directory package.
fn package_revision(
    source: &Path,
    shape: Shape,
    validate_links: bool,
    mut files: Option<&mut FileCache>,
) -> Result<blake3::Hash> {
    let mut hasher = blake3::Hasher::new();
    match shape {
        Shape::Directory => {
            let canonical;
            let source = if validate_links {
                canonical = source.canonicalize()?;
                let document = canonical.join(SKILL_FILE).canonicalize()?;
                if !document.starts_with(&canonical) || !document.is_file() {
                    bail!(Text::new(
                        "SKILL.md must be inside the skill folder",
                        "SKILL.md 必须位于技能目录内"
                    ));
                }
                canonical.as_path()
            } else {
                source
            };
            visit_pack(source, source, &mut hasher, validate_links, &mut files)?;
        }
        Shape::File => {
            hash_record(&mut hasher, b'd', Path::new(""), 0);
            hash_file(&mut hasher, source, Path::new(SKILL_FILE), files)?;
        }
    }
    Ok(hasher.finalize())
}

/// Adds one filesystem entry to the package hash.
///
/// Hidden invariants:
/// - children are visited in sorted order, so the digest does not depend on
///   directory order;
/// - directory mode bits are ignored, but file executable bits are hashed
///   because tools may execute package scripts;
/// - a symlink is hashed by its raw target bytes, never by resolved content;
/// - every entry is a length-prefixed record, so moving bytes between a name
///   and its content cannot produce the same digest.
fn visit_pack(
    root: &Path,
    path: &Path,
    hasher: &mut blake3::Hasher,
    validate_links: bool,
    files: &mut Option<&mut FileCache>,
) -> Result<()> {
    let relative = path.strip_prefix(root)?;
    let info = fs::symlink_metadata(path)?;
    if info.is_dir() {
        // Directory permissions do not describe package content. File executable bits do.
        hash_record(hasher, b'd', relative, 0);
        for child in children(path)? {
            visit_pack(root, &child, hasher, validate_links, files)?;
        }
    } else if info.is_symlink() {
        let link = fs::read_link(path)?;
        if validate_links
            && (link.is_absolute()
                || !path
                    .canonicalize()
                    .is_ok_and(|actual| actual.starts_with(root))
                || !resolve_link(
                    path.parent().expect("package link has a parent"),
                    &link,
                    |part| {
                        // Allow ../<this package>/... without visiting any other entry in its parent.
                        part.starts_with(root) || root.parent() == Some(part)
                    },
                )
                .is_ok_and(|actual| actual.starts_with(root)))
        {
            bail!(Text::new(
                format!(
                    "A link points outside the package or is broken: {}",
                    relative.display()
                ),
                format!("软件包中的链接指向外部或无法解析：{}", relative.display())
            ));
        }
        hash_record(hasher, b'l', relative, 0);
        hash_field(hasher, link.as_os_str().as_bytes());
    } else if info.is_file() {
        if relative == Path::new(SKILL_FILE)
            && let Some(digest) = files
                .as_deref()
                .and_then(|files| files.digest_seen_this_scan(path, &info))
        {
            hash_file_record(hasher, relative, info.mode(), digest);
        } else {
            hash_file(hasher, path, relative, files.as_deref_mut())?;
        }
    } else {
        bail!(Text::new(
            format!("Unsupported file type at {}", relative.display()),
            format!("不支持的文件类型：{}", relative.display())
        ));
    }
    Ok(())
}

/// Resolves `link` against `base` in a lexical walk.
///
/// `allow` is called for every intermediate path and can reject traversal;
/// at most 40 symlinks are followed. This is deliberately not
/// `canonicalize`: callers can observe and veto paths a link would traverse,
/// including paths that no longer exist.
pub(crate) fn resolve_link(
    base: &Path,
    link: &Path,
    allow: impl FnMut(&Path) -> bool,
) -> io::Result<PathBuf> {
    resolve_link_with(base, link, allow, symlink_target)
}

/// Resolves `alias` as if the symlink at `destination` pointed at
/// `replacement`.
///
/// Returns `None` when the walk never reaches `destination`, so the caller can
/// distinguish "replacement is irrelevant" from "resolution failed".
pub(crate) fn resolve_link_after_replacement(
    alias: &Path,
    destination: &Path,
    replacement: &Path,
) -> Option<io::Result<PathBuf>> {
    let mut affected = false;
    let resolved = resolve_link_with(
        Path::new("/"),
        alias,
        |_| true,
        |path| {
            if path == destination {
                affected = true;
                Ok(Some(replacement.to_owned()))
            } else {
                symlink_target(path)
            }
        },
    );
    affected.then_some(resolved)
}

/// Returns the raw target when `path` is a symlink, `None` otherwise.
fn symlink_target(path: &Path) -> io::Result<Option<PathBuf>> {
    if fs::symlink_metadata(path)?.is_symlink() {
        Ok(Some(fs::read_link(path)?))
    } else {
        Ok(None)
    }
}

/// Testable core of [`resolve_link`]; `read_link` supplies symlink targets so
/// callers can simulate a filesystem change.
///
/// Hidden invariants:
/// - `..` and a trailing slash require the current path to be a directory,
///   matching kernel path resolution;
/// - `allow` is checked after every component, including the root;
/// - the link budget prevents cycles.
fn resolve_link_with(
    base: &Path,
    link: &Path,
    mut allow: impl FnMut(&Path) -> bool,
    mut read_link: impl FnMut(&Path) -> io::Result<Option<PathBuf>>,
) -> io::Result<PathBuf> {
    /// Walks one path fragment, resolving links as they are encountered.
    fn walk(
        current: &mut PathBuf,
        path: &Path,
        remaining_links: &mut usize,
        allow: &mut impl FnMut(&Path) -> bool,
        read_link: &mut impl FnMut(&Path) -> io::Result<Option<PathBuf>>,
    ) -> io::Result<()> {
        use std::path::Component;
        for component in path.components() {
            match component {
                Component::RootDir => *current = PathBuf::from("/"),
                Component::ParentDir => {
                    require_directory(current)?;
                    current.pop();
                }
                Component::Normal(name) => current.push(name),
                _ => continue,
            }
            if !allow(current) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "link crosses a forbidden path",
                ));
            }
            if matches!(component, Component::Normal(_))
                && let Some(link) = read_link(current)?
            {
                *remaining_links = remaining_links
                    .checked_sub(1)
                    .ok_or_else(|| io::Error::other("too many symbolic links"))?;
                current.pop();
                walk(current, &link, remaining_links, allow, read_link)?;
            }
        }
        let bytes = path.as_os_str().as_bytes();
        if bytes.ends_with(b"/") || bytes.ends_with(b"/.") {
            require_directory(current)?;
        }
        Ok(())
    }

    /// Requires `path` to resolve to a directory, matching the kernel's
    /// treatment of `..` and a trailing slash.
    fn require_directory(path: &Path) -> io::Result<()> {
        if !fs::metadata(path)?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(())
    }

    let mut current = base.to_owned();
    walk(&mut current, link, &mut 40, &mut allow, &mut read_link)?;
    Ok(current)
}

/// Hashes a regular file's executable bits and contents as one record.
///
/// The contents go through a nested hasher first, so file bytes cannot be
/// confused with the framing of later records.
fn hash_file(
    hasher: &mut blake3::Hasher,
    path: &Path,
    relative: &Path,
    files: Option<&mut FileCache>,
) -> Result<()> {
    let (mut file, metadata) = regular_file_with_metadata(path)?;
    let digest = match files {
        Some(files) => files.digest(path, &mut file, &metadata)?,
        None => hash_contents(&mut file, metadata.len())?,
    };
    hash_file_record(hasher, relative, metadata.mode(), digest);
    Ok(())
}

fn hash_file_record(hasher: &mut blake3::Hasher, relative: &Path, mode: u32, digest: blake3::Hash) {
    hash_record(hasher, b'f', relative, mode & 0o777);
    hasher.update(digest.as_bytes());
}

fn hash_contents(file: &mut File, len: u64) -> Result<blake3::Hash> {
    let mut contents = blake3::Hasher::new();
    // The wider BLAKE3 read buffer pays off for attachments. Small files
    // avoid initializing that buffer.
    if len >= 64 * 1024 {
        contents.update_reader(file)?;
    } else {
        io::copy(file, &mut contents)?;
    }
    Ok(contents.finalize())
}

/// Writes a `(kind, relative path, mode)` record with fixed-width kind and
/// mode fields.
fn hash_record(hasher: &mut blake3::Hasher, kind: u8, relative: &Path, mode: u32) {
    hasher.update(&[kind]);
    hash_field(hasher, relative.as_os_str().as_bytes());
    hasher.update(&mode.to_le_bytes());
}

/// Writes a length-prefixed byte field, making record boundaries unambiguous.
fn hash_field(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// Copies one package entry, preserving symlinks and permission bits.
///
/// Files are opened with `create_new`, so a copy never overwrites existing
/// data. Files and directories are fsynced; a directory's modes are applied
/// after its children so the copy can still write into it.
pub(crate) fn clone_entry(source: &Path, destination: &Path) -> Result<()> {
    let info = fs::symlink_metadata(source)?;
    if info.is_symlink() {
        symlink(fs::read_link(source)?, destination)?;
    } else if info.is_dir() {
        fs::create_dir(destination)?;
        for child in children(source)? {
            clone_entry(
                &child,
                &destination.join(
                    child
                        .file_name()
                        .localized(Text::new("The file has no name", "缺少文件名"))?,
                ),
            )?;
        }
        let directory = File::open(destination)?;
        directory.set_permissions(fs::Permissions::from_mode(info.mode() & 0o777))?;
        directory.sync_all()?;
    } else if info.is_file() {
        let mut input = regular_file(source)?;
        let mut output = File::options()
            .write(true)
            .create_new(true)
            .open(destination)?;
        io::copy(&mut input, &mut output)?;
        output.set_permissions(fs::Permissions::from_mode(info.mode() & 0o777))?;
        output.sync_all()?;
    } else {
        bail!(Text::new(
            format!("Unsupported file type at {}", source.display()),
            format!("不支持的文件类型：{}", source.display())
        ));
    }
    Ok(())
}

/// Lists a directory's children in sorted order for deterministic walking.
fn children(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.sort_unstable();
    Ok(paths)
}

/// Fsyncs a directory so prior creates, renames, and unlinks are durable.
pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BOM, CRLF, padded delimiters, a folded description, a block scalar that
    /// contains `---`, and a `...` closer.
    const FULL_DOCUMENT: &str = "\u{feff}--- \t\r\nname: wide-preview\r\ndescription: >-\r\n  A folded\r\n  description.\r\nmetadata:\r\n  tags:\r\n    - one\r\n  example: |\r\n    ---\r\n... \r\n# Body\r\n";

    /// Splits a document the way the desktop preview does.
    fn split(text: &str) -> (Option<String>, String) {
        let document = crate::library::Document {
            text: text.to_owned(),
            revision: blake3::hash(text.as_bytes()),
        };
        let (frontmatter, body) = document.markdown_parts();
        (frontmatter.map(str::to_owned), body.to_owned())
    }

    #[test]
    fn frontmatter_splits_bom_crlf_and_dot_closer() {
        let (frontmatter, body) = document_parts(FULL_DOCUMENT).expect("front matter");
        assert_eq!(
            frontmatter,
            "name: wide-preview\r\ndescription: >-\r\n  A folded\r\n  description.\r\nmetadata:\r\n  tags:\r\n    - one\r\n  example: |\r\n    ---\r\n"
        );
        assert_eq!(body, "# Body\r\n");
        assert_eq!(
            split(FULL_DOCUMENT),
            (Some(frontmatter.to_owned()), body.to_owned())
        );
        let metadata = parse_metadata(FULL_DOCUMENT).expect("metadata");
        assert_eq!(metadata.name, "wide-preview");
        assert_eq!(metadata.description, "A folded description.");
    }

    #[test]
    fn frontmatter_accepts_a_closing_marker_at_the_end_of_the_file() {
        assert_eq!(
            document_parts("---\nname: solo\n---"),
            Some(("name: solo\n", ""))
        );
        assert_eq!(split("---\nname: solo\n---\n"), (Some("name: solo\n".into()), String::new()));
    }

    #[test]
    fn frontmatter_falls_back_to_the_whole_document() {
        for text in [
            "---\nThis starts with a rule.\n\n---\n# Still visible\n",
            "---\nname: open\n",
            "---\ntags: [x\n---\n# bad\n",
            "---\n---\n# empty\n",
            "---\njust a scalar\n---\n# scalar\n",
            "---\n- one\n- two\n---\n# sequence\n",
            "Intro\n\n---\nname: x\n---\n",
        ] {
            assert_eq!(split(text), (None, text.to_owned()), "{text:?}");
        }
    }

    #[test]
    fn frontmatter_keeps_cyclic_aliases_raw() {
        let text = "---\nname: aliased\ndescription: Aliases stay raw.\nmetadata: &loop [*loop]\n---\n# Body\n";
        let (frontmatter, body) = split(text);
        assert_eq!(
            frontmatter.as_deref(),
            Some("name: aliased\ndescription: Aliases stay raw.\nmetadata: &loop [*loop]\n")
        );
        assert_eq!(body, "# Body\n");
        assert_eq!(parse_metadata(text).expect("metadata").name, "aliased");
    }

    #[test]
    fn metadata_resolves_scalar_aliases() {
        let text = "---\nshared: &summary An aliased description.\nname: alias-meta\ndescription: *summary\n---\n";
        let metadata = parse_metadata(text).expect("metadata");
        assert_eq!(metadata.name, "alias-meta");
        assert_eq!(metadata.description, "An aliased description.");
    }

    #[test]
    fn frontmatter_over_the_budget_is_previewed_as_markdown() {
        let text = format!(
            "---\nname: oversized\n# {}\n---\n# Body\n",
            "x".repeat(FRONTMATTER_LIMIT)
        );
        assert_eq!(split(&text), (None, text.clone()));
        assert!(parse_metadata(&text).is_err());
    }
}
