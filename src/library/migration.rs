use crate::i18n::{LocalizedContext, LocalizedText as Text};

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    os::unix::fs::symlink,
    path::Path,
};

use anyhow::{Result, ensure};
use rusqlite::params;

use crate::{
    discovery::{Diagnostic, Installation, Scan, Shape},
    journal::{self, bytes, identity},
    package::{self, SKILL_FILE},
};

use super::{Choice, Entry, Library, Report, Variant, guard_root, record_deployment};

/// Progress through the preparation and link replacement work for a migration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MigrationProgress {
    Preparing { processed: usize, total: usize },
    Applying { processed: usize, total: usize },
}

impl Library {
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
        if let Some(variant) = known
            .iter()
            .find(|variant| variant.name == source.name && variant.digest == Some(digest))
        {
            return Ok(variant.clone());
        }

        let id = uuid::Uuid::new_v4().to_string();
        let skills = self.environment.data.join("skills");
        let staged = tempfile::Builder::new()
            .prefix(".import-")
            .tempdir_in(&skills)?;
        let pack = staged.path().join(&source.name);
        match source.shape {
            Shape::Directory => package::clone_entry(&target, &pack)?,
            Shape::File => {
                fs::create_dir(&pack)?;
                package::clone_entry(&target, &pack.join(SKILL_FILE))?;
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
        let stored = skills.join(&id);
        fs::rename(staged.path(), &stored)?;
        let register = (|| {
            package::sync_directory(&skills)?;
            self.db.execute(
                "INSERT INTO variants (id, name, origin) VALUES (?, ?, ?)",
                params![id, source.name, bytes(&source.path)],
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
        let variant = self.variant(id, source.name.clone(), source.path.clone());
        known.push(variant.clone());
        Ok(variant)
    }

    pub fn import(&mut self, selection: &Entry) -> Result<Variant> {
        let scan = self.scan()?;
        let mut known = self.variants()?;
        self.ensure_variant(selection, &scan, &mut known)
    }

    pub fn migrate(
        &mut self,
        selections: &[Entry],
        choice: Choice,
        finish_first_run: bool,
    ) -> Result<Report> {
        self.migrate_with_progress(selections, choice, finish_first_run, |_| {})
    }

    /// Reports preparation and application progress. Application counts include
    /// locations that already failed during preparation and require no link change.
    pub fn migrate_with_progress(
        &mut self,
        selections: &[Entry],
        choice: Choice,
        finish_first_run: bool,
        mut progress: impl FnMut(MigrationProgress),
    ) -> Result<Report> {
        let total = selections.len();
        progress(MigrationProgress::Preparing {
            processed: 0,
            total,
        });
        let scan = self.scan()?;
        let mut report = Report::default();
        let mut known = self.variants()?;
        let selected = match choice {
            Choice::KeepVersions => None,
            Choice::UseEntry(entry) => Some(self.ensure_variant(&entry, &scan, &mut known)?),
            Choice::UseVariant(id) => Some(self.find_variant(&id)?),
        };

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
    for (index, entry) in entries.iter().enumerate() {
        if order[index] == usize::MAX {
            order[index] = next + index + entries.len() * usize::from(entry.source.link.is_none());
        }
    }
    order
}
