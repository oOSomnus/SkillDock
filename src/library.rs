//! The SkillDock library: SQLite index, variants, deployments, and operations
//! that keep them consistent with the filesystem.
//!
//! The database is the source of truth for which links SkillDock manages and
//! where they point. Filesystem contents are re-hashed whenever a snapshot is
//! built, so a library version can be unreadable, but is never silently
//! trusted.

use crate::i18n::{LocalizedContext, LocalizedText as Text};

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, TryLockError},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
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

/// Database shape. `deployments` records every managed link; `migrations`
/// keeps the backup history; `deleted_variants` tombstones ids that must not
/// reappear even if a file lingers on disk.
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

/// A copied skill package stored under `data/skills/<id>/<name>`.
#[derive(Clone, Debug)]
pub struct Variant {
    /// UUID used as the package directory name and deployment reference.
    pub id: String,
    /// Skill name; must match the document front matter.
    pub name: String,
    /// The `SKILL.md` inside the package.
    pub document: PathBuf,
    /// The original source path shown to the user.
    pub origin: PathBuf,
    /// Description parsed from the document.
    pub description: String,
    /// Revision of the whole library package; `None` when unreadable.
    pub digest: Option<blake3::Hash>,
    /// Revision of the document text, used as the save optimistic lock.
    pub document_revision: Option<blake3::Hash>,
}

impl Variant {
    /// Returns the path a deployment link points at for `shape`: the package
    /// folder for directory skills, the document for single-file skills.
    fn link_target(&self, shape: Shape) -> &Path {
        match shape {
            Shape::Directory => self.document.parent().expect("library package location"),
            Shape::File => &self.document,
        }
    }
}

/// One installation seen in a tool root, joined with library state.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Discovery result for this entry.
    pub source: Installation,
    /// Package digest, or `None` when the package cannot be hashed.
    pub digest: Option<blake3::Hash>,
    /// Variant id when this entry is a SkillDock-managed deployment.
    pub owned_by: Option<String>,
    /// Problem that prevents some operations, such as an unreadable document.
    pub issue: Option<Text>,
    /// Problem that additionally prevents permanent deletion.
    pub deletion_issue: Option<Text>,
    /// Filesystem identity captured during the snapshot, used as a stale
    /// plan guard.
    stamp: Option<String>,
    /// Shape recorded when the deployment was created; may differ from the
    /// scanned shape for a broken link.
    deployed_shape: Option<Shape>,
}

impl Entry {
    /// Whether migration can take over this entry: not already managed, the
    /// package hashes cleanly, and its name is valid.
    pub fn adoptable(&self) -> bool {
        self.owned_by.is_none() && self.digest.is_some() && package::valid_name(&self.source.name)
    }

    /// Whether permanent deletion was validated for this entry. Broken links
    /// and packages with unreadable content are still deletable because the
    /// deletion revision does not require a clean package.
    pub fn deletable(&self) -> bool {
        self.owned_by.is_none()
            && self.stamp.is_some()
            && self.deletion_issue.is_none()
            && (self.source.link.is_some()
                || self.source.target.as_ref() == Some(&self.source.path))
    }
}

/// All variants and installations sharing a skill name.
#[derive(Clone, Debug, Default)]
pub struct SkillGroup {
    /// Skill name.
    pub name: String,
    /// Library copies.
    pub variants: Vec<Variant>,
    /// Tool-folder entries.
    pub entries: Vec<Entry>,
}

impl SkillGroup {
    /// Reports whether the group contains more than one distinct package
    /// digest and at least one unmanaged copy or a tool that would read two
    /// different digests.
    ///
    /// Same-content duplicates are not conflicts: they can be migrated into
    /// one variant without changing what any tool reads.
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

    /// Returns the first non-empty description among variants and entries.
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

/// One completed migration whose original can be restored.
#[derive(Clone, Debug)]
pub struct MigrationRecord {
    /// Backup directory name.
    pub id: String,
    /// Original destination path.
    pub path: PathBuf,
    /// Canonical root that contained the destination.
    pub root: PathBuf,
    /// Variant the original was replaced with.
    pub variant: String,
    /// Shape of the original entry.
    pub shape: Shape,
}

/// One consistent view of the library and the filesystem.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Discovery result.
    pub scan: Scan,
    /// Skills grouped by name.
    pub groups: Vec<SkillGroup>,
    /// Restorable migrations, newest first.
    pub history: Vec<MigrationRecord>,
    /// Whether the initial setup has not been completed.
    pub first_run: bool,
}

impl Snapshot {
    /// Counts distinct source paths that can be migrated.
    ///
    /// Paths are de-duplicated because one directory can be visible through
    /// several tool roots.
    pub fn pending_migration_count(&self) -> usize {
        self.groups
            .iter()
            .flat_map(|group| &group.entries)
            .filter(|entry| entry.adoptable())
            .map(|entry| &entry.source.path)
            .collect::<BTreeSet<_>>()
            .len()
    }

    /// Selects entries that are safe to migrate in bulk.
    ///
    /// Hidden invariants:
    /// - conflicted groups are left for manual review;
    /// - a symlinked entry is only selected when its target is already known,
    ///   so bulk migration cannot change which package an alias resolves to;
    /// - entries with warnings are skipped; each path is included once.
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

    /// Returns tool names to offer as deployment targets.
    ///
    /// The shared Agent Skills directory stays usable without a detected
    /// executable, so Codex is offered whenever that directory is available.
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

/// How a migration resolves the versions of the selected skills.
#[derive(Clone, Debug)]
pub enum Choice {
    /// Keep each source's own package as a separate variant.
    KeepVersions,
    /// Copy this entry's package and use it for every selection.
    UseEntry(Box<Entry>),
    /// Use an existing library variant for every selection.
    UseVariant(String),
}

/// A document read from disk together with its revision.
#[derive(Clone, Debug)]
pub struct Document {
    /// Full text, including front matter.
    pub text: String,
    /// Hash of `text`, used to detect external edits before saving.
    pub revision: blake3::Hash,
}

impl Document {
    /// Returns the Markdown body without the YAML front matter.
    pub fn body(&self) -> &str {
        package::document_parts(&self.text).map_or(self.text.as_str(), |(_, body)| body)
    }
}

/// Outcome of a bulk operation.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Number of paths changed successfully.
    pub changed: usize,
    /// Failures the user must review.
    pub notes: Vec<Diagnostic>,
    /// Committed changes whose staging cleanup is still pending.
    pub pending_cleanup: Vec<Diagnostic>,
}

impl Report {
    /// Whether the operation produced anything the user should see.
    pub fn has_notices(&self) -> bool {
        !self.notes.is_empty() || !self.pending_cleanup.is_empty()
    }

    /// Runs one job, counting success and collecting the error otherwise.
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

/// A managed link recorded in the database.
#[derive(Clone, Debug)]
struct Deployment {
    /// Link path in a tool root.
    path: PathBuf,
    /// Root the link belongs to, used to reject a root moved after planning.
    root: PathBuf,
    /// Variant the link points at.
    variant: String,
    /// Shape recorded when the link was created.
    shape: Shape,
}

/// Persisted appearance preference.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Appearance {
    /// Follow the desktop appearance.
    #[default]
    System,
    /// OpenBridge Bright.
    Bright,
    /// OpenBridge Day.
    Light,
    /// OpenBridge Dusk.
    Dark,
    /// OpenBridge Night.
    Night,
}

/// An open library.
///
/// The exclusive file lock prevents two app instances from mutating the same
/// data directory; the SQLite connection owns all index state.
pub struct Library {
    /// Filesystem locations used for discovery and storage.
    environment: Environment,
    /// Index database.
    db: Connection,
    /// Kept open for the lifetime of this library handle.
    _lock: File,
}

impl Library {
    /// Opens or creates the library, taking an exclusive lock before touching
    /// the database.
    ///
    /// `synchronous = FULL` is required because the journal relies on a
    /// committed row surviving a crash.
    pub fn open(environment: Environment) -> Result<Self> {
        Self::open_wait(environment, Duration::ZERO)
    }

    /// Waits for another library operation to finish up to `timeout`.
    pub fn open_wait(environment: Environment, timeout: Duration) -> Result<Self> {
        Self::open_inner(environment, timeout)?.localized(Text::new(
            "The SkillDock library is busy. Try again shortly.",
            "SkillDock 资料库正忙，请稍后重试。",
        ))
    }

    /// Opens the library if idle. `None` means another operation holds the lock.
    pub fn try_open(environment: Environment) -> Result<Option<Self>> {
        Self::open_inner(environment, Duration::ZERO)
    }

    fn open_inner(mut environment: Environment, timeout: Duration) -> Result<Option<Self>> {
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
        // The lock file is intentionally never removed: deleting it would let
        // another instance lock a fresh inode while this one still runs.
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(environment.data.join("lock"))?;
        let started = Instant::now();
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    let remaining = timeout.saturating_sub(started.elapsed());
                    if remaining.is_zero() {
                        return Ok(None);
                    }
                    std::thread::sleep(remaining.min(Duration::from_millis(100)));
                }
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        let db = Connection::open(environment.data.join("library.sqlite3"))?;
        db.execute_batch(
            "PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;",
        )?;
        db.execute_batch(SCHEMA)?;
        journal::initialize(&db)?;
        for folder in ["skills", "backups"] {
            fs::create_dir_all(environment.data.join(folder))?;
        }
        Ok(Some(Self {
            db,
            environment,
            _lock: lock,
        }))
    }

    /// Returns the configured data directory.
    pub fn data_dir(&self) -> &Path {
        &self.environment.data
    }

    /// Reads the persisted appearance, defaulting to system.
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
            Some("bright") => Appearance::Bright,
            Some("light") => Appearance::Light,
            Some("dark") => Appearance::Dark,
            Some("night") => Appearance::Night,
            _ => Appearance::System,
        })
    }

    /// Persists the appearance choice.
    pub fn set_appearance(&self, appearance: Appearance) -> Result<()> {
        let value = match appearance {
            Appearance::System => "system",
            Appearance::Bright => "bright",
            Appearance::Light => "light",
            Appearance::Dark => "dark",
            Appearance::Night => "night",
        };
        self.db.execute(
            "INSERT INTO settings (name, value) VALUES ('appearance', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
            [value],
        )?;
        Ok(())
    }

    /// Reads the persisted language; `None` means "follow the system locale".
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

    /// Persists the language choice.
    pub fn set_language(&self, language: Language) -> Result<()> {
        self.db.execute(
            "INSERT INTO settings (name, value) VALUES ('language', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
            [language.key()],
        )?;
        Ok(())
    }

    /// Registers a custom skills directory.
    ///
    /// Validation rejects names that cannot be displayed safely, paths that
    /// overlap the library, files, and directories already covered by an
    /// existing root. The path is stored canonicalized.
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

    /// Marks the initial migration prompt as handled.
    pub fn finish_first_run(&self) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO settings (name, value) VALUES ('first_run_complete', '1')",
            [],
        )?;
        Ok(())
    }

    /// Loads custom roots from the database and scans the filesystem.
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

    /// Builds a consistent snapshot of library state and the filesystem.
    ///
    /// Hidden invariants:
    /// - recovery runs first, so a crash cannot leave a path both managed and
    ///   reported as external;
    /// - package digests are cached per target, so a shared directory is
    ///   hashed once per snapshot;
    /// - a deployment is only matched when both its root and its link target
    ///   are unchanged, otherwise the entry is treated as external;
    /// - the deletion check only runs for direct, unmanaged sources, since a
    ///   successful digest already validates every readable file.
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
        // Cache digests by target so a directory shared by several tools is
        // hashed once per snapshot.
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

    /// Lists all visible variants, newest first and excluding tombstones.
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

    /// Builds a variant view, hashing the package and parsing the document.
    /// Unreadable contents become `None` fields rather than errors, so the UI
    /// can still show and delete a damaged variant.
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

    /// Looks up a visible variant, treating a tombstoned or missing id as an
    /// expected user-facing error.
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

    /// Lists all recorded deployments.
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

    /// Lists restorable migrations, newest first.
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

    /// Reads an installation's document, rejecting a document that
    /// canonicalizes outside its package.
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

    /// Reads a library variant's document, rejecting a document that
    /// canonicalizes outside the package.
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

    /// Saves edited text to a library variant.
    ///
    /// Hidden invariants:
    /// - the on-disk document must still have `revision`, otherwise the user
    ///   would overwrite an external edit;
    /// - the declared name must stay unchanged because deployed paths and
    ///   links use it;
    /// - writing goes through the journal, so a crash leaves either the old
    ///   or the new document, never a partial file.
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

/// Inserts or updates the deployment row for a managed link.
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

/// Reads a document and hashes its text as the revision.
fn read(path: &Path) -> Result<Document> {
    let text = package::read_document(path)?;
    Ok(Document {
        revision: blake3::hash(text.as_bytes()),
        text,
    })
}

/// Fails when the document on disk no longer matches `revision`.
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

/// Maps the database's boolean `file` column back to a [`Shape`].
fn shape(file: bool) -> Shape {
    if file { Shape::File } else { Shape::Directory }
}

/// Ensures `destination` still lives directly under an allowed root.
///
/// This is a lexical check; the journal later anchors the actual operation to
/// an opened parent descriptor.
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
