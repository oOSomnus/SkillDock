//! Adoption of discovered installations into the library.
//!
//! Migration copies the package, records a backup, then replaces the original
//! entry with a link to the library copy. Alias links must be migrated before
//! the paths they resolve through, otherwise their content changes silently.

use crate::i18n::{LocalizedContext, LocalizedText as Text};

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use rusqlite::params;

use crate::{
    discovery::{Diagnostic, Installation, Scan, Shape},
    journal::{self, bytes, identity},
    package::{self, SKILL_FILE},
};

use super::{
    Choice, Entry, Library, Report, SkillSet, SkillSetMember, Variant, guard_root,
    record_deployment, sets,
};

/// Progress through the preparation and link replacement work for a
/// migration.
///
/// Preparation counts every selection, including ones that will fail before
/// their link is touched; application counts include those skipped failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MigrationProgress {
    /// Copying and validating packages into the library.
    Preparing {
        /// Selections prepared so far.
        processed: usize,
        /// Total selections.
        total: usize,
    },
    /// Replacing source entries with links to their library copies.
    Applying {
        /// Selections applied so far, including skipped failures.
        processed: usize,
        /// Total selections.
        total: usize,
    },
}

/// A local package whose input and content were validated before any copy.
struct PreparedInstall {
    /// Canonical package directory.
    source: PathBuf,
    /// Skill name from `SKILL.md`.
    name: String,
    /// Whole-package revision checked twice during preparation.
    digest: blake3::Hash,
}

impl Library {
    /// Re-reads a selected installation from a fresh scan and verifies that
    /// its path, identity, link, name, and shape are unchanged.
    fn current_entry<'a>(&self, selection: &Entry, scan: &'a Scan) -> Result<&'a Installation> {
        let source = scan
            .installations
            .iter()
            .find(|item| item.path == selection.source.path && item.root == selection.source.root)
            .localized(Text::new(
                "The skill source moved. Rescan and try again.",
                "技能来源已移动，请刷新",
            ))?;
        ensure!(
            identity(&source.path)? == selection.stamp && source.link == selection.source.link,
            Text::new(
                "The skill path changed. Rescan and try again.",
                "技能路径已改变，请刷新"
            )
        );
        ensure!(
            source.name == selection.source.name && source.shape == selection.source.shape,
            Text::new(
                "The skill details changed. Rescan and try again.",
                "技能信息已改变，请刷新"
            )
        );
        Ok(source)
    }

    /// Returns an existing variant with the same name and digest, or copies
    /// the selected package into the library and registers it.
    ///
    /// Hidden invariants:
    /// - the source digest is rechecked before and after the copy;
    /// - the staging directory lives under `data/skills`, so the final rename
    ///   stays on the same filesystem and is atomic;
    /// - the variant row is inserted only after the package is synced, and an
    ///   unregistered package is removed if the insert fails.
    fn ensure_variant(
        &mut self,
        selection: &Entry,
        scan: &Scan,
        known: &mut Vec<Variant>,
    ) -> Result<Variant> {
        let source = self.current_entry(selection, scan)?;
        let target = source.path.canonicalize()?;
        ensure!(
            package::valid_name(&source.name),
            Text::new(
                "Could not determine a valid name for this skill",
                "无法从此条目提取有效的技能名称"
            )
        );
        let digest = package::revision(&target, source.shape)?;
        ensure!(
            selection.digest == Some(digest),
            Text::new(
                "The skill changed after the preview. Rescan and try again.",
                "技能内容在预览之后发生变化，请刷新"
            )
        );
        self.store_variant(
            &source.path,
            &target,
            &source.name,
            source.shape,
            digest,
            known,
        )
    }

    fn store_variant(
        &self,
        origin: &Path,
        target: &Path,
        name: &str,
        shape: Shape,
        digest: blake3::Hash,
        known: &mut Vec<Variant>,
    ) -> Result<Variant> {
        if let Some(variant) = known
            .iter()
            .find(|variant| variant.name == name && variant.digest == Some(digest))
        {
            return Ok(variant.clone());
        }

        let staged = self.stage_variant(target, name, shape, digest)?;
        let variant = self.register_variant(origin, name, staged)?;
        known.push(variant.clone());
        Ok(variant)
    }

    /// Copies a package into a staging directory shaped like its final
    /// location, then validates the copy as it will be stored.
    ///
    /// The stage has the same package basename as `data/skills/<id>/<name>`,
    /// so a link that leaves the package and reenters it by name resolves
    /// exactly as it will after publication.
    fn stage_variant(
        &self,
        target: &Path,
        name: &str,
        shape: Shape,
        digest: blake3::Hash,
    ) -> Result<tempfile::TempDir> {
        let skills = self.environment.data.join("skills");
        let staged = tempfile::Builder::new()
            .prefix(".import-")
            .tempdir_in(&skills)?;
        let pack = staged.path().join(name);
        match shape {
            Shape::Directory => package::clone_entry(target, &pack)?,
            Shape::File => {
                fs::create_dir(&pack)?;
                package::clone_entry(target, &pack.join(SKILL_FILE))?;
                package::sync_directory(&pack)?;
            }
        }
        ensure!(
            package::revision(&pack, Shape::Directory)? == digest,
            Text::new(
                "The skill changed while it was being copied",
                "复制期间技能内容发生变化"
            )
        );
        package::sync_directory(staged.path())?;
        Ok(staged)
    }

    /// Publishes a staged package and records its version row.
    ///
    /// A failed registration removes the unregistered package again.
    fn register_variant(
        &self,
        origin: &Path,
        name: &str,
        staged: tempfile::TempDir,
    ) -> Result<Variant> {
        let id = uuid::Uuid::new_v4().to_string();
        let skills = self.environment.data.join("skills");
        let stored = skills.join(&id);
        fs::rename(staged.path(), &stored)?;
        let register = (|| {
            package::sync_directory(&skills)?;
            self.db.execute(
                "INSERT INTO variants (id, name, origin) VALUES (?, ?, ?)",
                params![id, name, bytes(origin)],
            )?;
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(error) = register {
            if let Err(cleanup) =
                fs::remove_dir_all(&stored).and_then(|()| fs::File::open(&skills)?.sync_all())
            {
                return Err(error).with_localized(|| {
                    Text::new(
                        format!(
                            "Could not remove the unregistered package at {}: {cleanup}",
                            stored.display()
                        ),
                        format!("无法移除未登记的软件包 {}：{cleanup}", stored.display()),
                    )
                });
            }
            return Err(error);
        }
        Ok(self.variant(id, name.to_owned(), origin.to_owned()))
    }

    /// Copies one installation into the library without changing its source.
    pub fn import(&mut self, selection: &Entry) -> Result<Variant> {
        let scan = self.scan()?;
        let mut known = self.variants(None)?;
        self.ensure_variant(selection, &scan, &mut known)
    }

    /// Validates a local package without copying it.
    fn prepare_install(&self, directory: &Path) -> Result<PreparedInstall> {
        let source = directory.canonicalize().with_localized(|| {
            Text::new(
                format!("Could not open skill directory {}", directory.display()),
                format!("无法打开技能目录 {}", directory.display()),
            )
        })?;
        ensure!(
            source.is_dir(),
            Text::new(
                "Expected a directory containing SKILL.md",
                "请选择包含 SKILL.md 的目录",
            )
        );
        ensure!(
            !self.environment.data.starts_with(&source),
            Text::new(
                "The source directory contains the SkillDock library. Choose the skill package directory.",
                "所选目录包含 SkillDock 资料库。请选择具体的技能目录。",
            )
        );
        let document = source.join(SKILL_FILE).canonicalize().with_localized(|| {
            Text::new(
                format!("Missing or unreadable SKILL.md in {}", source.display()),
                format!("{} 中的 SKILL.md 不存在或无法读取", source.display()),
            )
        })?;
        ensure!(
            document.starts_with(&source),
            Text::new(
                "SKILL.md must be inside the skill folder",
                "SKILL.md 必须位于技能目录内",
            )
        );
        let digest = package::revision(&source, Shape::Directory)?;
        let name = package::parse_metadata(&package::read_document(&document)?)?.name;
        ensure!(
            package::valid_name(&name),
            Text::new(
                "Invalid skill name in SKILL.md. Use lowercase letters, digits and single interior hyphens.",
                "SKILL.md 中的技能名称无效。请使用小写字母、数字和单个内部连字符。",
            )
        );
        ensure!(
            package::revision(&source, Shape::Directory)? == digest,
            Text::new(
                "The skill changed while it was being read. Try again.",
                "读取期间技能内容发生变化，请重试。",
            )
        );
        Ok(PreparedInstall {
            source,
            name,
            digest,
        })
    }

    /// Installs a local skill directory, leaving its source and tool roots intact.
    pub fn install_from_directory(&self, directory: &Path) -> Result<Variant> {
        let prepared = self.prepare_install(directory)?;
        self.store_variant(
            &prepared.source,
            &prepared.source,
            &prepared.name,
            Shape::Directory,
            prepared.digest,
            &mut self.variants(Some(&prepared.name))?,
        )
    }

    /// Installs local package directories and adds their chosen versions to a
    /// set, creating the set when needed.
    ///
    /// Preflight validates every input, every membership conflict, and every
    /// package in its stored layout before anything is registered. A failure
    /// while publishing can still leave packages registered individually,
    /// but never changes the set.
    pub fn install_skill_set(&mut self, name: &str, directories: &[PathBuf]) -> Result<SkillSet> {
        sets::validate_set_name(name)?;
        ensure!(
            !directories.is_empty(),
            Text::new(
                "Expected at least one skill directory.",
                "至少需要一个技能目录。",
            )
        );
        ensure!(
            !directories
                .iter()
                .any(|directory| directory.as_os_str().is_empty()),
            Text::new("Empty skill directory path.", "技能目录路径为空。")
        );
        let current = self.lookup_skill_set(name)?;

        let mut prepared: BTreeMap<String, PreparedInstall> = BTreeMap::new();
        for directory in directories {
            let install = self.prepare_install(directory)?;
            if let Some(existing) = prepared.get(&install.name) {
                ensure!(
                    existing.digest == install.digest,
                    Text::new(
                        format!(
                            "Multiple versions of {} were supplied. Choose one.",
                            install.name
                        ),
                        format!("同一批次提供了 {} 的多个版本，请选择一个。", install.name),
                    )
                );
                continue;
            }
            prepared.insert(install.name.clone(), install);
        }

        let mut existing_names = BTreeSet::new();
        for (skill_name, install) in &prepared {
            let Some(member) = current.as_ref().and_then(|set| {
                set.members
                    .iter()
                    .find(|item| item.skill_name == *skill_name)
            }) else {
                continue;
            };
            let variant = self.find_variant(&member.variant_id)?;
            ensure!(
                variant.digest == Some(install.digest),
                Text::new(
                    format!(
                        "Skill set {name} already has a different version of {skill_name}. Remove that member first."
                    ),
                    format!("技能集 {name} 已有 {skill_name} 的另一个版本。请先移除该成员。"),
                )
            );
            existing_names.insert(skill_name.clone());
        }

        let mut additions = BTreeMap::new();
        let mut staged = Vec::new();
        for (skill_name, install) in &prepared {
            if existing_names.contains(skill_name) {
                continue;
            }
            if let Some(variant) = self
                .variants(Some(skill_name))?
                .into_iter()
                .find(|variant| variant.digest == Some(install.digest))
            {
                additions.insert(skill_name.clone(), variant.id);
                continue;
            }
            let stage = self
                .stage_variant(
                    &install.source,
                    skill_name,
                    Shape::Directory,
                    install.digest,
                )
                .with_localized(|| {
                    Text::new(
                        format!("Could not prepare {skill_name} for storage."),
                        format!("无法为存储准备 {skill_name}。"),
                    )
                })?;
            staged.push((skill_name.clone(), install.source.clone(), stage));
        }

        for (skill_name, origin, stage) in staged {
            let variant = self
                .register_variant(&origin, &skill_name, stage)
                .with_localized(|| {
                    Text::new(
                        "The skill set was not changed. Packages already installed remain in the library.",
                        "技能集未改变。已安装的软件包仍保留在资料库中。",
                    )
                })?;
            additions.insert(skill_name, variant.id);
        }

        if current.is_none() || !additions.is_empty() {
            self.write_skill_set_additions(name, &additions, current.is_none())
                .with_localized(|| {
                    Text::new(
                        "The skill set was not changed. Packages already installed remain in the library.",
                        "技能集未改变。已安装的软件包仍保留在资料库中。",
                    )
                })?;
        }

        let mut members = current.map_or_else(Vec::new, |set| set.members);
        members.extend(
            additions
                .into_iter()
                .map(|(skill_name, variant_id)| SkillSetMember {
                    skill_name,
                    variant_id,
                }),
        );
        members.sort_by(|a, b| (&a.skill_name, &a.variant_id).cmp(&(&b.skill_name, &b.variant_id)));
        Ok(SkillSet {
            name: name.to_owned(),
            members,
        })
    }

    /// Migrates the selected installations, using each source's own package.
    pub fn migrate(
        &mut self,
        selections: &[Entry],
        choice: Choice,
        finish_first_run: bool,
    ) -> Result<Report> {
        self.migrate_inner(selections, choice, finish_first_run, None, |_| {})
    }

    /// Migrates with the digest the confirmation showed for an existing
    /// variant, rejecting an external edit before any source is prepared.
    pub fn migrate_checked(
        &mut self,
        selections: &[Entry],
        choice: Choice,
        finish_first_run: bool,
        expected_chosen_digest: Option<blake3::Hash>,
    ) -> Result<Report> {
        self.migrate_inner(
            selections,
            choice,
            finish_first_run,
            expected_chosen_digest,
            |_| {},
        )
    }

    /// Migrates selections while reporting preparation and application
    /// progress. Application counts include locations that failed during
    /// preparation and therefore needed no link change.
    ///
    /// Hidden invariants:
    /// - every selected source is snapshotted before any path is changed, so
    ///   an alias later in the list still resolves its original target;
    /// - aliases are ordered before their referents;
    /// - a selection whose referent is also selected and would change the
    ///   alias's visible package is rejected instead of silently retargeted;
    /// - failures are per-selection notes; the rest of the batch proceeds.
    pub fn migrate_with_progress(
        &mut self,
        selections: &[Entry],
        choice: Choice,
        finish_first_run: bool,
        progress: impl FnMut(MigrationProgress),
    ) -> Result<Report> {
        self.migrate_inner(selections, choice, finish_first_run, None, progress)
    }

    fn migrate_inner(
        &mut self,
        selections: &[Entry],
        choice: Choice,
        finish_first_run: bool,
        expected_chosen_digest: Option<blake3::Hash>,
        mut progress: impl FnMut(MigrationProgress),
    ) -> Result<Report> {
        let total = selections.len();
        progress(MigrationProgress::Preparing {
            processed: 0,
            total,
        });
        let scan = self.scan()?;
        let mut report = Report::default();
        let mut known = self.variants(None)?;
        let selected = match choice {
            Choice::KeepVersions => None,
            Choice::UseEntry(entry) => Some(self.ensure_variant(&entry, &scan, &mut known)?),
            Choice::UseVariant(id) => Some(self.find_variant(&id)?),
        };
        if let (Some(variant), Some(expected)) = (&selected, expected_chosen_digest) {
            ensure!(
                variant.digest == Some(expected),
                Text::new(
                    "The selected library version changed after the preview. Rescan and try again.",
                    "选用的资料库版本在预览之后发生变化，请刷新"
                )
            );
        }

        // Snapshot every selected source before changing a path that another source might link to.
        let mut prepared = Vec::new();
        let mut unmigrated_aliases: BTreeMap<_, _> = scan
            .installations
            .iter()
            .filter(|source| source.link.is_some() && source.target.is_some())
            .map(|source| (source.path.as_path(), source))
            .collect();
        for (index, selection) in selections.iter().enumerate() {
            match self.ensure_variant(selection, &scan, &mut known) {
                Ok(original) => {
                    if let Some(selected) = &selected {
                        ensure!(
                            selected.name == original.name,
                            Text::new(
                                "Only skills with the same name can use a single version",
                                "只能为同名技能选用统一版本"
                            )
                        );
                    }
                    prepared.push((selection, original));
                }
                Err(error) => report.notes.push(Diagnostic {
                    path: selection.source.path.clone(),
                    message: Text::from_error(&error),
                }),
            }
            progress(MigrationProgress::Preparing {
                processed: index + 1,
                total,
            });
        }
        let skipped = total - prepared.len();
        progress(MigrationProgress::Applying {
            processed: skipped,
            total,
        });
        let order = migration_order(prepared.iter().map(|(entry, _)| *entry).collect());
        let mut prepared: Vec<_> = prepared.into_iter().enumerate().collect();
        prepared.sort_by_key(|(index, _)| order[*index]);
        for (index, (_, (entry, original))) in prepared.into_iter().enumerate() {
            let variant = selected.as_ref().unwrap_or(&original);
            let path = &entry.source.path;
            let replacement = variant.link_target(entry.source.shape);
            let dependent = unmigrated_aliases.values().find(|alias| {
                alias.path != *path && replacement_affects_alias(alias, path, replacement)
            });
            let result = match dependent {
                Some(alias) => Err(Text::new(
                    format!("Changing this skill would break or change the version used by the unmigrated link at {}", alias.path.display()),
                    format!("变更此技能会破坏未迁移链接 {} 或改变其使用的版本", alias.path.display()),
                ).into()),
                None => self.adopt(entry, variant, &scan),
            };
            if result.is_ok() {
                unmigrated_aliases.remove(path.as_path());
            }
            report.attempt(entry.source.path.clone(), || result);
            progress(MigrationProgress::Applying {
                processed: skipped + index + 1,
                total,
            });
        }
        if finish_first_run {
            self.finish_first_run()?;
        }
        Ok(report)
    }

    /// Replaces one source entry with a link to `variant`, after copying the
    /// original into `data/backups`.
    ///
    /// Hidden invariant: the backup is kept when the original cannot be
    /// verified after a failure; otherwise it is removed so a failed attempt
    /// leaves no clutter. The migration row, deployment row, and link swap are
    /// committed together through the journal.
    fn adopt(&mut self, entry: &Entry, variant: &Variant, scan: &Scan) -> Result<()> {
        let source = self.current_entry(entry, scan)?;
        ensure!(
            entry.adoptable(),
            Text::new(
                "This skill cannot be migrated right now",
                "此技能当前无法迁移"
            )
        );
        let actual = source.path.canonicalize()?;
        ensure!(
            Some(package::revision(&actual, source.shape)?) == entry.digest,
            Text::new(
                "The skill changed. Rescan and try again.",
                "技能内容已改变，请刷新"
            )
        );
        let target = variant.link_target(source.shape);
        ensure!(
            target.exists() && variant.digest.is_some(),
            Text::new("Could not read the library copy", "资料库副本无法读取")
        );
        let id = uuid::Uuid::new_v4().to_string();
        let backups = self.environment.data.join("backups");
        // `rand_bytes(0)` makes the backup directory name exactly the
        // migration id; restore reconstructs the path from that id.
        let backup = tempfile::Builder::new()
            .prefix(&id)
            .rand_bytes(0)
            .tempdir_in(&backups)?;
        let original = backup
            .path()
            .join(source.path.file_name().expect("skill has a basename"));
        package::clone_entry(&source.path, &original)?;
        if source.link.is_none() {
            ensure!(
                Some(package::revision(&original, source.shape)?) == entry.digest,
                Text::new(
                    "The skill changed while it was being backed up",
                    "备份期间技能内容发生变化"
                )
            );
        }
        package::sync_directory(backup.path())?;
        package::sync_directory(&backups)?;
        guard_root(&source.root, &source.path)?;
        let result = journal::change(
            &mut self.db,
            &source.path,
            false,
            entry.stamp.clone(),
            |staged, _| Ok(symlink(target, staged)?),
            |tx, staged_old| {
                if source.link.is_none() {
                    ensure!(
                        Some(package::revision(staged_old, source.shape)?) == entry.digest,
                        Text::new("The skill changed during migration", "技能在迁移期间被修改")
                    );
                }
                tx.execute(
                    "INSERT INTO migrations (id, path, root, variant, file) VALUES (?, ?, ?, ?, ?)",
                    params![
                        id,
                        bytes(&source.path),
                        bytes(&source.root),
                        variant.id,
                        source.shape == Shape::File
                    ],
                )?;
                record_deployment(tx, &source.path, &source.root, &variant.id, source.shape)
            },
        );
        match result {
            Ok(_) => {
                let _ = backup.keep();
                Ok(())
            }
            Err(error) => {
                let intact = identity(&source.path).is_ok_and(|stamp| stamp == entry.stamp)
                    && match &source.link {
                        Some(link) => {
                            fs::read_link(&source.path).is_ok_and(|current| &current == link)
                        }
                        None => package::revision(&source.path, source.shape)
                            .is_ok_and(|digest| Some(digest) == entry.digest),
                    };
                if intact {
                    let backup_path = backup.path().to_owned();
                    return match backup.close() {
                        Ok(()) => Err(error),
                        Err(cleanup) => Err(error).with_localized(|| {
                            Text::new(
                                format!(
                                    "Could not remove the backup at {}: {cleanup}",
                                    backup_path.display()
                                ),
                                format!("无法移除备份 {}：{cleanup}", backup_path.display()),
                            )
                        }),
                    };
                }
                let backup_path = backup.keep();
                Err(error).with_localized(|| {
                    Text::new(
                        format!(
                            "The original could not be verified. Its backup is at {}",
                            backup_path.display()
                        ),
                        format!("无法确认原件，备份保留在 {}", backup_path.display()),
                    )
                })
            }
        }
    }

    /// Restores a migration backup to its original location.
    ///
    /// The original root must still be scanned and unblocked. If something
    /// occupies the path, it must be the managed link this migration created;
    /// an external entry blocks the restore rather than being overwritten.
    pub fn restore(&mut self, id: &str) -> Result<()> {
        let entry = self
            .history()?
            .into_iter()
            .find(|entry| entry.id == id)
            .localized(Text::new(
                "This migration record is missing",
                "迁移记录不存在",
            ))?;
        let backup = self.environment.data.join("backups").join(&entry.id);
        let named_backup = backup.join(entry.path.file_name().expect("skill has a basename"));
        let backup = match fs::symlink_metadata(&named_backup) {
            Err(error) if error.kind() == ErrorKind::NotFound => backup.join("entry"),
            _ => named_backup,
        };
        let scan = self.scan()?;
        ensure!(
            scan.roots
                .iter()
                .any(|root| root.path == entry.root && !root.blocked),
            Text::new(
                "The original skills directory changed or is unavailable",
                "原技能目录已更改或不可用"
            )
        );
        let stamp = identity(&entry.path)?;
        if stamp.is_some() {
            let deployment = self
                .deployments()?
                .into_iter()
                .find(|deployment| deployment.path == entry.path)
                .localized(Text::new(
                    "An external file or directory occupies the original location",
                    "原位置被外部内容占用",
                ))?;
            self.check_managed(&entry.path, &deployment.variant, deployment.shape)?;
        }
        guard_root(&entry.root, &entry.path)?;
        journal::change(
            &mut self.db,
            &entry.path,
            true,
            stamp,
            |staged, parent| {
                package::clone_entry(&backup, staged)?;
                if let Ok(link) = fs::read_link(staged) {
                    validate_restore_link(parent, &entry.path, &link)?;
                }
                Ok(())
            },
            |tx, _| {
                tx.execute(
                    "DELETE FROM deployments WHERE path = ?",
                    [bytes(&entry.path)],
                )?;
                tx.execute("UPDATE migrations SET restored = 1 WHERE id = ?", [id])?;
                Ok(())
            },
        )
        .map(|_| ())
    }
}

/// Validates a link that is about to be restored.
///
/// `parent` is an anchored `/proc/self/fd` handle, so a leading `..` must
/// traverse the real parent rather than the handle's synthetic parent. A link
/// that resolves through the destination itself is rejected, and the restored
/// link's target must already exist.
fn validate_restore_link(parent: &Path, destination: &Path, link: &Path) -> Result<()> {
    // Resolve logical components from the opened directory. A leading ".." should
    // traverse its real parent, not the parent of its /proc/self/fd handle.
    let actual_parent = fs::read_link(parent)?;
    ensure!(
        destination.parent() == Some(actual_parent.as_path()),
        Text::new("The destination directory moved", "目标目录已移动")
    );
    let mut crosses_destination = false;
    let resolved = package::resolve_link(&actual_parent, link, |part| {
        crosses_destination = part == destination;
        !crosses_destination
    });
    ensure!(
        !crosses_destination,
        Text::new(
            "Could not restore a link that would resolve through itself",
            "无法恢复指向自身的链接"
        )
    );
    resolved
        .and_then(|_| fs::metadata(parent.join(link)))
        .localized(Text::new(
            "Restore the original link target first",
            "原链接的目标仍不可用，请先恢复原目标",
        ))?;
    Ok(())
}

/// Whether replacing `destination` with `replacement` changes what `alias`
/// resolves to or reads.
///
/// A resolution error after the replacement counts as a change: breaking an
/// alias is not safe merely because the old content was unreadable.
fn replacement_affects_alias(alias: &Installation, destination: &Path, replacement: &Path) -> bool {
    let Some(after) =
        package::resolve_link_after_replacement(&alias.path, destination, replacement)
    else {
        return false;
    };
    let Ok(before) = alias.path.canonicalize() else {
        return false;
    };
    let Ok(after) = after else {
        return true;
    };
    if before == after {
        return false;
    }
    !package::revision(&before, alias.shape).is_ok_and(|revision| {
        package::revision(&after, alias.shape).is_ok_and(|next| next == revision)
    })
}

/// Orders entries so every symlink source is migrated before the source it
/// resolves through.
///
/// Cycles and unreadable links cannot be ordered; those entries are appended
/// in input order. Adoption rechecks all references anyway, so this ordering
/// only prevents avoidable intermediate breakage while a batch runs.
fn migration_order(entries: Vec<&Entry>) -> Vec<usize> {
    let aliases: BTreeMap<_, _> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.source.link.is_some())
        .map(|(index, entry)| (entry.source.path.as_path(), index))
        .collect();
    let mut dependencies = vec![BTreeSet::new(); entries.len()];
    let mut incoming = vec![0; entries.len()];
    for (&path, &index) in &aliases {
        let Some(parent) = path.parent() else {
            continue;
        };
        let link = entries[index]
            .source
            .link
            .as_ref()
            .expect("alias has a link");
        let _ = package::resolve_link(parent, link, |part| {
            if let Some(&referent) = aliases.get(part)
                && referent != index
                && dependencies[index].insert(referent)
            {
                incoming[referent] += 1;
            }
            true
        });
    }
    let mut ready: BTreeSet<_> = aliases
        .values()
        .copied()
        .filter(|&index| incoming[index] == 0)
        .collect();
    let mut order = vec![usize::MAX; entries.len()];
    let mut next = 0;
    while let Some(index) = ready.pop_first() {
        order[index] = next;
        next += 1;
        for &referent in &dependencies[index] {
            incoming[referent] -= 1;
            if incoming[referent] == 0 {
                ready.insert(referent);
            }
        }
    }
    // A source changed during ordering can invalidate the graph. Adoption still rechecks it.
    // Unorderable aliases are placed before unorderable direct entries so an
    // alias is still attempted before the referent it could depend on.
    for (index, entry) in entries.iter().enumerate() {
        if order[index] == usize::MAX {
            order[index] = next + index + entries.len() * usize::from(entry.source.link.is_none());
        }
    }
    order
}
