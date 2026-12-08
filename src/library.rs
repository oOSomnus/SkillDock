use crate::i18n::{LocalizedContext, LocalizedText as Text};

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    discovery::{self, CustomRoot, Diagnostic, Environment, Installation, Scan, Shape},
    i18n::Language,
    journal::{self, bytes, identity},
    package::{self, SKILL_FILE},
};

mod deletion;
mod links;
mod migration;

pub use deletion::{DeleteLocation, DeletePlan, DeleteTarget};
pub use links::{LinkChange, LinkPlan};
pub use migration::MigrationProgress;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS settings (name TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS roots (harness TEXT NOT NULL, path BLOB NOT NULL, PRIMARY KEY (harness, path));
    CREATE TABLE IF NOT EXISTS variants (id TEXT PRIMARY KEY, name TEXT NOT NULL, origin BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS deployments (
        path BLOB PRIMARY KEY, root BLOB NOT NULL, variant TEXT NOT NULL REFERENCES variants (id), file BOOLEAN NOT NULL
    );
    CREATE TABLE IF NOT EXISTS migrations (
        id TEXT PRIMARY KEY, path BLOB NOT NULL, root BLOB NOT NULL, variant TEXT NOT NULL REFERENCES variants (id),
        file BOOLEAN NOT NULL, restored BOOLEAN NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS deleted_variants (
        id TEXT PRIMARY KEY NOT NULL REFERENCES variants (id)
    );
";

#[derive(Clone, Debug)]
pub struct Variant {
    pub id: String,
    pub name: String,
    pub document: PathBuf,
    pub origin: PathBuf,
    pub description: String,
    pub digest: Option<blake3::Hash>,
    pub document_revision: Option<blake3::Hash>,
}

impl Variant {
    fn link_target(&self, shape: Shape) -> &Path {
        match shape {
            Shape::Directory => self.document.parent().expect("library package location"),
            Shape::File => &self.document,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub source: Installation,
    pub digest: Option<blake3::Hash>,
    pub owned_by: Option<String>,
    pub issue: Option<Text>,
    pub deletion_issue: Option<Text>,
    stamp: Option<String>,
    deployed_shape: Option<Shape>,
}

impl Entry {
    pub fn adoptable(&self) -> bool {
        self.owned_by.is_none() && self.digest.is_some() && package::valid_name(&self.source.name)
    }

    pub fn deletable(&self) -> bool {
        self.owned_by.is_none()
            && self.stamp.is_some()
            && self.deletion_issue.is_none()
            && (self.source.link.is_some()
                || self.source.target.as_ref() == Some(&self.source.path))
    }
}

#[derive(Clone, Debug, Default)]
pub struct SkillGroup {
    pub name: String,
    pub variants: Vec<Variant>,
    pub entries: Vec<Entry>,
}

impl SkillGroup {
    pub fn conflict(&self) -> bool {
        let digests = self
            .variants
            .iter()
            .filter_map(|item| item.digest)
            .chain(self.entries.iter().filter_map(|item| item.digest));
        let mut digests = digests;
        let Some(first) = digests.next() else {
            return false;
        };
        if !digests.any(|digest| digest != first) {
            return false;
        }

        let mut deployed_to = BTreeMap::new();
        self.entries.iter().any(|entry| {
            let Some(digest) = entry.digest else {
                return false;
            };
            entry.owned_by.is_none()
                || entry.source.readers.iter().any(|reader| {
                    deployed_to
                        .insert(reader, digest)
                        .is_some_and(|other| other != digest)
                })
        })
    }

    pub fn description(&self) -> &str {
        self.variants
            .iter()
            .map(|variant| variant.description.as_str())
            .chain(
                self.entries
                    .iter()
                    .map(|entry| entry.source.description.as_str()),
            )
            .find(|description| !description.is_empty())
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug)]
pub struct MigrationRecord {
    pub id: String,
    pub path: PathBuf,
    pub root: PathBuf,
    pub variant: String,
    pub shape: Shape,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub scan: Scan,
    pub groups: Vec<SkillGroup>,
    pub history: Vec<MigrationRecord>,
    pub first_run: bool,
}

impl Snapshot {
    pub fn pending_migration_count(&self) -> usize {
        self.groups
            .iter()
            .flat_map(|group| &group.entries)
            .filter(|entry| entry.adoptable())
            .map(|entry| &entry.source.path)
            .collect::<BTreeSet<_>>()
            .len()
    }

    pub fn suggested_migrations(&self) -> Vec<Entry> {
        let mut result = Vec::new();
        let mut included = BTreeSet::new();
        for group in self.groups.iter().filter(|group| !group.conflict()) {
            let known_targets: BTreeSet<_> = group
                .entries
                .iter()
                .filter(|entry| {
                    (entry.adoptable() && entry.source.link.is_none()) || entry.owned_by.is_some()
                })
                .filter_map(|entry| entry.source.target.as_deref())
                .chain(
                    group
                        .variants
                        .iter()
                        .map(|variant| variant.link_target(Shape::Directory)),
                )
                .collect();
            result.extend(
                group
                    .entries
                    .iter()
                    .filter(|entry| {
                        entry.adoptable()
                            && entry.source.warning.is_none()
                            && (entry.source.link.is_none()
                                || entry
                                    .source
                                    .target
                                    .as_deref()
                                    .is_some_and(|target| known_targets.contains(target)))
                    })
                    .filter(|entry| included.insert(&entry.source.path))
                    .cloned(),
            );
        }
        result
    }

    pub fn present_targets(&self) -> Vec<String> {
        let mut names: Vec<_> = self
            .scan
            .harnesses
            .iter()
            .filter(|harness| harness.present)
            .map(|harness| harness.name.clone())
            .collect();
        if names.is_empty()
            && self
                .scan
                .roots
                .iter()
                .any(|root| root.available && root.readers.iter().any(|name| name == "Codex"))
        {
            // The shared Agent Skills directory remains usable without a detected executable.
            names.push("Codex".to_owned());
        }
        names
    }
}

#[derive(Clone, Debug)]
pub enum Choice {
    KeepVersions,
    UseEntry(Box<Entry>),
    UseVariant(String),
}

#[derive(Clone, Debug)]
pub struct Document {
    pub text: String,
    pub revision: blake3::Hash,
}

impl Document {
    pub fn body(&self) -> &str {
        package::document_parts(&self.text).map_or(self.text.as_str(), |(_, body)| body)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub changed: usize,
    pub notes: Vec<Diagnostic>,
    pub pending_cleanup: Vec<Diagnostic>,
}

impl Report {
    pub fn has_notices(&self) -> bool {
        !self.notes.is_empty() || !self.pending_cleanup.is_empty()
    }

    fn attempt(&mut self, path: PathBuf, job: impl FnOnce() -> Result<()>) {
        match job() {
            Ok(()) => self.changed += 1,
            Err(error) => self.notes.push(Diagnostic {
                path,
                message: Text::from_error(&error),
            }),
        }
    }
}

#[derive(Clone, Debug)]
struct Deployment {
    path: PathBuf,
    root: PathBuf,
    variant: String,
    shape: Shape,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

pub struct Library {
    environment: Environment,
    db: Connection,
    _lock: File,
}

impl Library {
    pub fn open(mut environment: Environment) -> Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&environment.data)
            .with_localized(|| {
                let path = environment.data.display();
                Text::new(
                    format!("Could not create the library at {path}"),
                    format!("无法创建资料库 {path}"),
                )
            })?;
        environment.data = environment.data.canonicalize()?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(environment.data.join("lock"))?;
        lock.try_lock().localized(Text::new(
            "Another SkillDock window is using this library",
            "另一个 SkillDock 实例正在使用资料库",
        ))?;
        let db = Connection::open(environment.data.join("library.sqlite3"))?;
        db.execute_batch(
            "PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;",
        )?;
        db.execute_batch(SCHEMA)?;
        journal::initialize(&db)?;
        for folder in ["skills", "backups"] {
            fs::create_dir_all(environment.data.join(folder))?;
        }
        Ok(Self {
            db,
            environment,
            _lock: lock,
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.environment.data
    }

    pub fn appearance(&self) -> Result<Appearance> {
        let value: Option<String> = self
            .db
            .query_row(
                "SELECT value FROM settings WHERE name = 'appearance'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(match value.as_deref() {
            Some("light") => Appearance::Light,
            Some("dark") => Appearance::Dark,
            _ => Appearance::System,
        })
    }

    pub fn set_appearance(&self, appearance: Appearance) -> Result<()> {
        let value = match appearance {
            Appearance::System => "system",
            Appearance::Light => "light",
            Appearance::Dark => "dark",
        };
        self.db.execute(
            "INSERT INTO settings (name, value) VALUES ('appearance', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
            [value],
        )?;
        Ok(())
    }

    pub fn language(&self) -> Result<Option<Language>> {
        let value: Option<String> = self
            .db
            .query_row(
                "SELECT value FROM settings WHERE name = 'language'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(match value.as_deref() {
            Some("en") => Some(Language::English),
            Some("zh-CN") => Some(Language::Chinese),
            _ => None,
        })
    }

    pub fn set_language(&self, language: Language) -> Result<()> {
        self.db.execute(
            "INSERT INTO settings (name, value) VALUES ('language', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
            [language.key()],
        )?;
        Ok(())
    }

    pub fn add_root(&self, harness: &str, path: &Path) -> Result<()> {
        let harness = harness.trim();
        ensure!(
            !harness.is_empty()
                && harness.chars().count() <= 64
                && !harness.chars().any(char::is_control),
            Text::new(
                "Enter a tool name from 1 to 64 characters",
                "请输入 1 到 64 个字符的工具名称"
            )
        );
        let expanded = path
            .strip_prefix("~")
            .map_or_else(|_| path.to_owned(), |tail| self.environment.home.join(tail));
        let path = discovery::canonical_location(&expanded)?;
        ensure!(
            path.is_dir(),
            Text::new(
                "Choose a readable skills directory",
                "请选择一个可读取的技能目录"
            )
        );
        fs::read_dir(&path).localized(Text::new(
            "Could not list the skills directory",
            "无法读取技能目录内容",
        ))?;
        ensure!(
            !path.starts_with(&self.environment.data) && !self.environment.data.starts_with(&path),
            Text::new(
                "This directory cannot overlap the library",
                "目录不能与资料库重叠"
            )
        );
        ensure!(
            path.parent().is_some() && path != self.environment.home,
            Text::new("Choose a specific skills directory", "请选择具体的技能目录")
        );
        ensure!(
            !path.join(SKILL_FILE).is_file(),
            Text::new(
                "Choose a directory that contains skills",
                "请选择包含技能的目录，而非单个技能"
            )
        );
        let scan = self.scan()?;
        ensure!(
            !scan.roots.iter().any(|root| path != root.path
                && (path.starts_with(&root.path) || root.path.starts_with(&path))),
            Text::new(
                "Choose a path outside the directories already tracked",
                "请选择与已检测目录不重叠的路径"
            )
        );
        let harness = scan
            .harnesses
            .iter()
            .find(|item| item.name.eq_ignore_ascii_case(harness))
            .map_or(harness, |item| item.name.as_str());
        self.db.execute(
            "INSERT OR IGNORE INTO roots (harness, path) VALUES (?, ?)",
            params![harness, bytes(&path)],
        )?;
        Ok(())
    }

    pub fn finish_first_run(&self) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO settings (name, value) VALUES ('first_run_complete', '1')",
            [],
        )?;
        Ok(())
    }

    fn scan(&self) -> Result<Scan> {
        let mut query = self
            .db
            .prepare("SELECT harness, path FROM roots ORDER BY harness, path")?;
        let roots = query
            .query_map([], |row| {
                Ok(CustomRoot {
                    harness: row.get(0)?,
                    path: journal::path(row.get(1)?),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(discovery::scan(&self.environment, &roots))
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let recovery = journal::recover(&self.db)?;
        let mut scan = self.scan()?;
        scan.diagnostics.extend(
            recovery
                .into_iter()
                .map(|(path, message)| Diagnostic { path, message }),
        );
        let mut groups: BTreeMap<String, SkillGroup> = BTreeMap::new();
        let variants = self.variants()?;
        let named: BTreeMap<_, _> = variants
            .iter()
            .map(|variant| (variant.id.as_str(), variant))
            .collect();
        let deployments = self.deployments()?;
        let deployed: BTreeMap<_, _> = deployments
            .iter()
            .map(|deployment| (deployment.path.as_path(), deployment))
            .collect();
        let mut digests = BTreeMap::new();
        let mut deletion_issues = BTreeMap::new();
        for source in &scan.installations {
            let stamp = identity(&source.path).unwrap_or_default();
            let deployment = deployed.get(source.path.as_path()).filter(|deployment| {
                if deployment.root != source.root {
                    return false;
                }
                named
                    .get(deployment.variant.as_str())
                    .is_some_and(|variant| {
                        source.link.as_deref() == Some(variant.link_target(deployment.shape))
                    })
            });
            let owned_by = deployment.map(|deployment| deployment.variant.clone());
            let mut issue = source.warning.clone();
            let digest = source.target.as_ref().and_then(|target| {
                match digests.entry(target.clone()).or_insert_with(|| {
                    package::revision(target, source.shape)
                        .map_err(|error| Text::from_error(&error))
                }) {
                    Ok(digest) => Some(*digest),
                    Err(error) => {
                        issue = Some(error.clone());
                        None
                    }
                }
            });
            let deletion_issue = if owned_by.is_none()
                && stamp.is_some()
                && source.link.is_none()
                && source.target.as_ref() == Some(&source.path)
                && digest.is_none()
            {
                // A successful package digest already validates the files in a direct source.
                // Deletion can also accept packages with broken or outward links.
                deletion_issues
                    .entry(&source.path)
                    .or_insert_with(|| {
                        package::deletion_revision(&source.path, source.shape)
                            .err()
                            .map(|error| Text::from_error(&error))
                    })
                    .clone()
            } else {
                None
            };
            let name = owned_by
                .as_deref()
                .and_then(|id| named.get(id))
                .map_or(source.name.as_str(), |variant| &variant.name);
            groups
                .entry(name.to_owned())
                .or_insert_with(|| SkillGroup {
                    name: name.to_owned(),
                    ..Default::default()
                })
                .entries
                .push(Entry {
                    source: source.clone(),
                    digest,
                    owned_by,
                    issue,
                    deletion_issue,
                    stamp,
                    deployed_shape: deployment.map(|deployment| deployment.shape),
                });
        }
        for variant in variants {
            groups
                .entry(variant.name.clone())
                .or_insert_with(|| SkillGroup {
                    name: variant.name.clone(),
                    ..Default::default()
                })
                .variants
                .push(variant);
        }
        let first_run = !self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE name = 'first_run_complete')",
            [],
            |row| row.get::<_, bool>(0),
        )?;
        Ok(Snapshot {
            scan,
            groups: groups.into_values().collect(),
            history: self.history()?,
            first_run,
        })
    }

    fn variants(&self) -> Result<Vec<Variant>> {
        let mut query = self.db.prepare(
            "SELECT id, name, origin FROM variants
                      WHERE id NOT IN (SELECT id FROM deleted_variants) ORDER BY rowid",
        )?;
        let variants = query
            .query_map([], |row| {
                let id: String = row.get(0)?;
                let name: String = row.get(1)?;
                let origin = journal::path(row.get(2)?);
                Ok((id, name, origin))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(variants
            .into_iter()
            .map(|(id, name, origin)| self.variant(id, name, origin))
            .collect())
    }

    fn variant(&self, id: String, name: String, origin: PathBuf) -> Variant {
        let pack = self.environment.data.join("skills").join(&id).join(&name);
        let document = pack.join(SKILL_FILE);
        let contents = document
            .canonicalize()
            .ok()
            .filter(|actual| actual.starts_with(&pack))
            .and_then(|actual| read(&actual).ok());
        let document_revision = contents.as_ref().map(|document| document.revision);
        let description = contents
            .and_then(|document| package::parse_metadata(&document.text).ok())
            .map(|metadata| metadata.description)
            .unwrap_or_default();
        Variant {
            id,
            name,
            origin,
            document,
            description,
            digest: package::revision(&pack, Shape::Directory).ok(),
            document_revision,
        }
    }

    fn find_variant(&self, id: &str) -> Result<Variant> {
        let row = self
            .db
            .query_row(
                "SELECT name, origin FROM variants
                 WHERE id = ? AND id NOT IN (SELECT id FROM deleted_variants)",
                [id],
                |row| Ok((row.get(0)?, journal::path(row.get(1)?))),
            )
            .optional()?
            .localized(Text::new(
                "This library version is missing",
                "资料库版本不存在",
            ))?;
        Ok(self.variant(id.to_owned(), row.0, row.1))
    }

    fn deployments(&self) -> Result<Vec<Deployment>> {
        let mut query = self
            .db
            .prepare("SELECT path, root, variant, file FROM deployments ORDER BY path")?;
        Ok(query
            .query_map([], |row| {
                Ok(Deployment {
                    path: journal::path(row.get(0)?),
                    root: journal::path(row.get(1)?),
                    variant: row.get(2)?,
                    shape: shape(row.get(3)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn history(&self) -> Result<Vec<MigrationRecord>> {
        let mut query = self.db.prepare("SELECT id, path, root, variant, file FROM migrations WHERE restored = 0 ORDER BY rowid DESC")?;
        Ok(query
            .query_map([], |row| {
                Ok(MigrationRecord {
                    id: row.get(0)?,
                    path: journal::path(row.get(1)?),
                    root: journal::path(row.get(2)?),
                    variant: row.get(3)?,
                    shape: shape(row.get(4)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn read_entry(&self, entry: &Entry) -> Result<Document> {
        let document = entry.source.document().localized(Text::new(
            "Could not read the skill path",
            "技能路径无法读取",
        ))?;
        let actual = document.canonicalize()?;
        ensure!(
            entry.source.shape == Shape::File
                || actual.starts_with(entry.source.target.as_ref().unwrap()),
            Text::new(
                "The skill document points outside the skill folder",
                "技能文档指向目录外"
            )
        );
        read(&actual)
    }

    pub fn read_variant(&self, id: &str) -> Result<Document> {
        let variant = self.find_variant(id)?;
        let actual = variant.document.canonicalize()?;
        let pack = variant.link_target(Shape::Directory);
        ensure!(
            actual.starts_with(pack),
            Text::new(
                "The library document points outside the skill folder",
                "资料库技能文档指向目录外"
            )
        );
        read(&actual)
    }

    pub fn save(&mut self, id: &str, revision: blake3::Hash, text: &str) -> Result<Document> {
        let variant = self.find_variant(id)?;
        let pack = variant.link_target(Shape::Directory);
        let actual = variant.document.canonicalize()?;
        ensure!(
            actual.starts_with(pack),
            Text::new(
                "The library document points outside the skill folder",
                "资料库技能文档指向目录外"
            )
        );
        ensure!(
            text.len() <= 8 * 1024 * 1024,
            Text::new("The document exceeds 8 MiB", "文档超过 8 MiB")
        );
        ensure!(
            package::parse_metadata(text)?.name == variant.name,
            Text::new(
                format!(
                    "Keep the name {} because existing deployments use it",
                    variant.name
                ),
                format!("名称需保持为 {}，已部署的目录使用这个名称", variant.name)
            )
        );
        let stamp = identity(&actual)?;
        let permission_bits = fs::metadata(&actual)?.mode() & 0o777;
        ensure_unchanged_document(&actual, revision)?;
        journal::change(
            &mut self.db,
            &actual,
            false,
            stamp,
            |staged, _| {
                let mut output = File::options().write(true).create_new(true).open(staged)?;
                output.set_permissions(fs::Permissions::from_mode(permission_bits))?;
                output.write_all(text.as_bytes())?;
                output.sync_all()?;
                Ok(())
            },
            |_, original| ensure_unchanged_document(original, revision),
        )?;
        read(&actual)
    }
}

fn record_deployment(
    db: &Connection,
    path: &Path,
    root: &Path,
    variant: &str,
    shape: Shape,
) -> Result<()> {
    db.execute("INSERT INTO deployments (path, root, variant, file) VALUES (?, ?, ?, ?)
        ON CONFLICT (path) DO UPDATE SET root = excluded.root, variant = excluded.variant, file = excluded.file",
        params![bytes(path), bytes(root), variant, shape == Shape::File])?;
    Ok(())
}

fn read(path: &Path) -> Result<Document> {
    let text = package::read_document(path)?;
    Ok(Document {
        revision: blake3::hash(text.as_bytes()),
        text,
    })
}

fn ensure_unchanged_document(path: &Path, revision: blake3::Hash) -> Result<()> {
    ensure!(
        read(path)?.revision == revision,
        Text::new(
            "The file changed outside SkillDock. Copy your edits before reopening the document.",
            "文档已在应用外修改。编辑内容仍在，请先复制更改，再重新读取文档"
        )
    );
    Ok(())
}

fn shape(file: bool) -> Shape {
    if file { Shape::File } else { Shape::Directory }
}

fn guard_root(root: &Path, destination: &Path) -> Result<()> {
    let parent = destination.parent().localized(Text::new(
        "The destination has no parent directory",
        "缺少目标父目录",
    ))?;
    ensure!(
        parent.starts_with(root),
        Text::new(
            "The destination directory moved or its link changed",
            "目标目录已移动或链接发生变化"
        )
    );
    Ok(())
}
