use crate::i18n::{LocalizedContext, LocalizedText as Text};

use std::{fs, os::unix::fs::symlink};

use anyhow::{Result, ensure};
use rusqlite::params;

use crate::{
    discovery::{Diagnostic, Installation, Scan, Shape},
    journal::{self, bytes, identity},
    package::{self, SKILL_FILE},
};

use super::{Choice, Entry, Library, Report, Variant, guard_root, outside_root, record_deployment};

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
        package::sync_directory(&skills)?;
        self.db.execute(
            "INSERT INTO variants (id, name, origin) VALUES (?, ?, ?)",
            params![id, source.name, bytes(&source.path)],
        )?;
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
        for selection in selections {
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
        }
        // Replace link aliases first, so even a mixed success leaves the remaining names resolvable.
        prepared.sort_by_key(|(entry, _)| entry.source.link.is_none());
        for (entry, original) in prepared {
            report.attempt(entry.source.path.clone(), || {
                self.adopt(entry, selected.as_ref().unwrap_or(&original), &scan)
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
        let backup = backups.join(&id);
        fs::create_dir(&backup)?;
        let original = backup.join("entry");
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
        package::sync_directory(&backup)?;
        package::sync_directory(&backups)?;
        guard_root(&source.root, &source.path)?;
        let outside = outside_root(&source.path, &scan.roots)?;
        journal::change(
            &mut self.db,
            &source.path,
            &outside,
            entry.stamp.clone(),
            |staged| Ok(symlink(target, staged)?),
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
        )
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
        // Restore an alias only if its original destination still resolves. Its original directory
        // can be restored first when the two entries were migrated together.
        let backup = self
            .environment
            .data
            .join("backups")
            .join(&entry.id)
            .join("entry");
        if let Ok(link) = fs::read_link(&backup) {
            let original_target = entry
                .path
                .parent()
                .localized(Text::new(
                    "The original path has no parent directory",
                    "缺少原目录",
                ))?
                .join(link);
            ensure!(
                original_target.exists(),
                Text::new(
                    "Restore the original link target first",
                    "原链接的目标仍不可用，请先恢复原目标"
                )
            );
        }
        let scan = self.scan()?;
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
        let outside = outside_root(&entry.path, &scan.roots)?;
        journal::change(
            &mut self.db,
            &entry.path,
            &outside,
            stamp,
            |staged| package::clone_entry(&backup, staged),
            |tx, _| {
                tx.execute(
                    "DELETE FROM deployments WHERE path = ?",
                    [bytes(&entry.path)],
                )?;
                tx.execute("UPDATE migrations SET restored = 1 WHERE id = ?", [id])?;
                Ok(())
            },
        )
    }
}
