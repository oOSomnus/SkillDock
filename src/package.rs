use crate::i18n::{LocalizedContext, LocalizedText as Text};

use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
};

use anyhow::{Result, bail, ensure};

use crate::discovery::Shape;

pub(crate) const SKILL_FILE: &str = "SKILL.md";
const DOCUMENT_LIMIT: u64 = 8 * 1024 * 1024;

pub(crate) struct Metadata {
    pub name: String,
    pub description: String,
}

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

pub(crate) fn regular_file(path: &Path) -> Result<File> {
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
    if !file.metadata()?.is_file() {
        bail!(Text::new(
            format!("Expected a regular file at {}", path.display()),
            format!("不是普通文件：{}", path.display())
        ));
    }
    Ok(file)
}

pub(crate) fn read_document(path: &Path) -> Result<String> {
    let mut text = String::new();
    regular_file(path)?
        .take(DOCUMENT_LIMIT + 1)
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

pub(crate) fn document_parts(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (marker, remainder) = text.split_once('\n')?;
    if marker.trim_end_matches('\r') != "---" {
        return None;
    }
    let mut offset = 0;
    for line in remainder.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Some((&remainder[..offset], &remainder[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

pub(crate) fn parse_metadata(text: &str) -> Result<Metadata> {
    let (frontmatter, _) = document_parts(text).localized(Text::new(
        "YAML front matter is missing",
        "缺少 YAML frontmatter",
    ))?;
    let value: serde_yaml_ng::Value = serde_yaml_ng::from_str(frontmatter).localized(Text::new(
        "Could not parse the YAML front matter",
        "YAML frontmatter 无法解析",
    ))?;
    let name = value
        .get("name")
        .and_then(serde_yaml_ng::Value::as_str)
        .localized(Text::new("The skill name is missing", "缺少技能名称"))?;
    let description = value
        .get("description")
        .and_then(serde_yaml_ng::Value::as_str)
        .unwrap_or_default();
    Ok(Metadata {
        name: name.to_owned(),
        description: description.to_owned(),
    })
}

pub(crate) fn read_metadata(path: &Path) -> Result<Metadata> {
    parse_metadata(&read_document(path)?)
}

pub(crate) fn revision(source: &Path, shape: Shape) -> Result<blake3::Hash> {
    package_revision(source, shape, true)
}

pub(crate) fn deletion_revision(source: &Path, shape: Shape) -> Result<blake3::Hash> {
    let info = fs::symlink_metadata(source)?;
    ensure!(
        match shape {
            Shape::Directory => info.is_dir(),
            Shape::File => info.is_file(),
        },
        Text::new("The package type changed", "软件包类型已更改")
    );
    package_revision(source, shape, false)
}

fn package_revision(source: &Path, shape: Shape, validate_links: bool) -> Result<blake3::Hash> {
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
            visit_pack(source, source, &mut hasher, validate_links)?;
        }
        Shape::File => {
            hash_record(&mut hasher, b'd', Path::new(""), 0);
            hash_file(&mut hasher, source, Path::new(SKILL_FILE))?;
        }
    }
    Ok(hasher.finalize())
}

fn visit_pack(
    root: &Path,
    path: &Path,
    hasher: &mut blake3::Hasher,
    validate_links: bool,
) -> Result<()> {
    let relative = path.strip_prefix(root)?;
    let info = fs::symlink_metadata(path)?;
    if info.is_dir() {
        // Directory permissions do not describe package content. File executable bits do.
        hash_record(hasher, b'd', relative, 0);
        for child in children(path)? {
            visit_pack(root, &child, hasher, validate_links)?;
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
        hash_file(hasher, path, relative)?;
    } else {
        bail!(Text::new(
            format!("Unsupported file type at {}", relative.display()),
            format!("不支持的文件类型：{}", relative.display())
        ));
    }
    Ok(())
}

pub(crate) fn resolve_link(
    base: &Path,
    link: &Path,
    allow: impl FnMut(&Path) -> bool,
) -> io::Result<PathBuf> {
    resolve_link_with(base, link, allow, symlink_target)
}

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

fn symlink_target(path: &Path) -> io::Result<Option<PathBuf>> {
    if fs::symlink_metadata(path)?.is_symlink() {
        Ok(Some(fs::read_link(path)?))
    } else {
        Ok(None)
    }
}

fn resolve_link_with(
    base: &Path,
    link: &Path,
    mut allow: impl FnMut(&Path) -> bool,
    mut read_link: impl FnMut(&Path) -> io::Result<Option<PathBuf>>,
) -> io::Result<PathBuf> {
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

fn hash_file(hasher: &mut blake3::Hasher, path: &Path, relative: &Path) -> Result<()> {
    let mut file = regular_file(path)?;
    hash_record(hasher, b'f', relative, file.metadata()?.mode() & 0o777);
    let mut contents = blake3::Hasher::new();
    io::copy(&mut file, &mut contents)?;
    hasher.update(contents.finalize().as_bytes());
    Ok(())
}

fn hash_record(hasher: &mut blake3::Hasher, kind: u8, relative: &Path, mode: u32) {
    hasher.update(&[kind]);
    hash_field(hasher, relative.as_os_str().as_bytes());
    hasher.update(&mode.to_le_bytes());
}

fn hash_field(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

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

fn children(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.sort_unstable();
    Ok(paths)
}

pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}
