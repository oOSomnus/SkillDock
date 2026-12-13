//! Preview and application of permanent deletions.
//!
//! A plan captures path identities and package digests. Applying re-plans and
//! requires the whole plan to match, so a path that changed after the preview
//! is never deleted under stale data.

use std::{
    collections::BTreeSet,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Result, bail, ensure};

use crate::{
    discovery::{self, Diagnostic, Scan, Shape},
    i18n::{LocalizedContext, LocalizedText as Text},
    journal::{self, ChangeOutcome, bytes, identity},
    package,
};

use super::{Library, Report, guard_root};

/// What the user asked to delete.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeleteTarget {
    /// A library variant and every managed link that points at it.
    Variant(String),
    /// One installation or link found in a tool directory.
    Source(PathBuf),
}

/// One path that deletion will remove, with the evidence used to confirm it
/// still refers to the same entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeleteLocation {
    /// Path to remove.
    pub path: PathBuf,
    /// Tools that read the path, shown in the confirmation view.
    pub readers: Vec<String>,
    /// Filesystem identity captured at planning time.
    stamp: Option<String>,
    /// Raw link target; `None` for a real directory or file.
    link: Option<PathBuf>,
}

/// Everything a deletion needs: the main location, its managed links, and the
/// digests that must still match when the user confirms.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeletePlan {
    /// Skill name.
    pub name: String,
    /// Primary path to remove.
    pub location: DeleteLocation,
    /// Managed links removed first.
    pub links: Vec<DeleteLocation>,
    /// What kind of target this plan was built for.
    target: DeleteTarget,
    /// Shape of the package.
    shape: Shape,
    /// Package digest expected at apply time.
    digest: Option<blake3::Hash>,
}

impl DeletePlan {
    /// Whether this plan deletes a library variant.
    pub fn is_variant(&self) -> bool {
        matches!(self.target, DeleteTarget::Variant(_))
    }

    /// Whether the primary location is a symlink rather than a package.
    pub fn is_link(&self) -> bool {
        self.location.link.is_some()
    }
}

impl Library {
    /// Builds a deletion plan after verifying identities and contents.
    ///
    /// For a variant, only links that still point at that variant are
    /// included. For a source, a SkillDock-managed link is rejected so the
    /// user disables or deletes its deployment instead.
    pub fn plan_delete(&self, target: DeleteTarget) -> Result<DeletePlan> {
        let scan = self.scan()?;
        let deployments = self.deployments()?;
        let plan = match &target {
            DeleteTarget::Variant(id) => {
                ensure!(
                    uuid::Uuid::parse_str(id).is_ok(),
                    Text::new("Invalid library package location", "资料库软件包位置无效")
                );
                let variant = self.find_variant(id)?;
                ensure!(
                    package::valid_name(&variant.name),
                    Text::new("Invalid library package name", "资料库软件包名称无效")
                );
                let path = variant.link_target(Shape::Directory);
                verify_parent(path)?;
                let stamp = identity(path)?;
                let digest = stamp
                    .as_ref()
                    .map(|_| package::deletion_revision(path, Shape::Directory))
                    .transpose()?;
                let mut links = Vec::new();
                for deployment in deployments.iter().filter(|record| record.variant == *id) {
                    let link = raw_link(&deployment.path)?;
                    // Only remove links that still point at this variant. A
                    // link retargeted outside SkillDock is not ours to delete.
                    if link.as_deref() != Some(variant.link_target(deployment.shape)) {
                        continue;
                    }
                    guard_root(&deployment.root, &deployment.path)?;
                    verify_parent(&deployment.path)?;
                    let readers = scan
                        .roots
                        .iter()
                        .find(|root| root.path == deployment.root)
                        .map_or_else(Vec::new, |root| {
                            let depth = deployment
                                .path
                                .strip_prefix(&root.path)
                                .expect("deployment is under its root")
                                .components()
                                .count();
                            root.readers_for(deployment.shape, depth)
                        });
                    links.push(DeleteLocation {
                        path: deployment.path.clone(),
                        readers,
                        stamp: Some(identity(&deployment.path)?.localized(changed())?),
                        link,
                    });
                }
                DeletePlan {
                    name: variant.name.clone(),
                    location: DeleteLocation {
                        path: path.to_owned(),
                        readers: Vec::new(),
                        stamp,
                        link: None,
                    },
                    links,
                    target,
                    shape: Shape::Directory,
                    digest,
                }
            }
            DeleteTarget::Source(path) => {
                let mut matches = scan
                    .installations
                    .iter()
                    .filter(|source| source.path == *path);
                let source = matches
                    .next()
                    .localized(Text::new("The skill source is missing", "技能来源不存在"))?;
                let mut readers = source.readers.clone();
                for reader in matches.flat_map(|source| &source.readers) {
                    if !readers.contains(reader) {
                        readers.push(reader.clone());
                    }
                }
                guard_root(&source.root, path)?;
                verify_parent(path)?;
                let stamp = identity(path)?.localized(changed())?;
                let link = raw_link(path)?;
                ensure!(link == source.link, changed());
                if let Some(deployment) = deployments.iter().find(|record| record.path == *path)
                    && let Some(link) = &link
                {
                    let variant = self.find_variant(&deployment.variant)?;
                    ensure!(
                        link != variant.link_target(deployment.shape),
                        Text::new(
                            "This link is managed by SkillDock. Delete its library version or disable its deployment.",
                            "此链接由 SkillDock 管理。请删除对应的资料库版本或停用部署。"
                        )
                    );
                }
                let digest = if link.is_none() {
                    ensure!(source.target.as_deref() == Some(path), changed());
                    Some(package::deletion_revision(path, source.shape)?)
                } else {
                    None
                };
                DeletePlan {
                    name: source.name.clone(),
                    location: DeleteLocation {
                        path: path.clone(),
                        readers,
                        stamp: Some(stamp),
                        link,
                    },
                    links: Vec::new(),
                    target,
                    shape: source.shape,
                    digest,
                }
            }
        };
        check_dependents(&scan, &plan)?;
        Ok(plan)
    }

    /// Applies a previously previewed deletion.
    ///
    /// Hidden invariant: the plan is rebuilt and compared field-for-field, so
    /// any path, link, reader, identity, or content change since the preview
    /// aborts the deletion. Managed links are removed before the package; if a
    /// link fails, the package is kept and the removed links are reported.
    pub fn apply_delete(&mut self, plan: DeletePlan) -> Result<Report> {
        let current = self.plan_delete(plan.target.clone())?;
        ensure!(current == plan, changed());
        let mut report = Report::default();
        for link in &plan.links {
            report.record_deletion(&link.path, self.remove_link(link));
            if !report.notes.is_empty() {
                break;
            }
        }
        if report.notes.is_empty() {
            report.record_deletion(&plan.location.path, self.remove_package(&plan));
        }
        if !report.notes.is_empty() {
            report.notes.extend(
                plan.links
                    .iter()
                    .take(report.changed)
                    .map(|link| Diagnostic {
                        path: link.path.clone(),
                        message: Text::new("Managed link removed", "已移除托管链接"),
                    }),
            );
        }
        Ok(report)
    }

    /// Removes one managed link and its deployment row through the journal.
    fn remove_link(&mut self, link: &DeleteLocation) -> Result<ChangeOutcome> {
        journal::change(
            &mut self.db,
            &link.path,
            false,
            link.stamp.clone(),
            |_, _| Ok(()),
            |tx, original| {
                ensure!(raw_link(original)? == link.link, changed());
                tx.execute(
                    "DELETE FROM deployments WHERE path = ?",
                    [bytes(&link.path)],
                )?;
                Ok(())
            },
        )
    }

    /// Removes the planned package or link and its database references.
    ///
    /// A missing location with no captured identity only needs its rows
    /// deleted. Otherwise the deletion revision is rechecked inside the
    /// journal callback, before the package is exchanged away.
    fn remove_package(&mut self, plan: &DeletePlan) -> Result<ChangeOutcome> {
        let location = &plan.location;
        if plan.is_link() {
            return self.remove_link(location);
        }
        let record = |tx: &rusqlite::Transaction<'_>| -> Result<()> {
            match &plan.target {
                DeleteTarget::Variant(id) => {
                    tx.execute("DELETE FROM deployments WHERE variant = ?", [id])?;
                    tx.execute("INSERT INTO deleted_variants (id) VALUES (?)", [id])?;
                    tx.execute("DELETE FROM skill_set_members WHERE variant_id = ?", [id])?;
                }
                DeleteTarget::Source(_) => {
                    tx.execute(
                        "DELETE FROM deployments WHERE path = ?",
                        [bytes(&location.path)],
                    )?;
                }
            }
            Ok(())
        };
        if location.stamp.is_none() {
            ensure!(identity(&location.path)?.is_none(), changed());
            let tx = self.db.transaction()?;
            record(&tx)?;
            tx.commit()?;
            return Ok(ChangeOutcome::Complete);
        }
        journal::change(
            &mut self.db,
            &location.path,
            false,
            location.stamp.clone(),
            |_, _| Ok(()),
            |tx, original| {
                ensure!(
                    Some(package::deletion_revision(original, plan.shape)?) == plan.digest,
                    changed()
                );
                record(tx)
            },
        )
    }
}

impl Report {
    /// Adds a deletion outcome to the report, distinguishing a still-pending
    /// staging cleanup from a real failure.
    fn record_deletion(&mut self, path: &Path, result: Result<ChangeOutcome>) {
        match result {
            Ok(ChangeOutcome::Complete) => self.changed += 1,
            Ok(ChangeOutcome::CleanupPending { staging, error }) => {
                self.changed += 1;
                self.pending_cleanup.push(Diagnostic {
                    path: staging,
                    message: Text::from_error(&error).prefixed(Text::new(
                        "Permanent deletion is awaiting staging cleanup",
                        "永久删除仍在等待清理暂存文件",
                    )),
                });
            }
            Err(error) => self.notes.push(Diagnostic {
                path: path.to_owned(),
                message: Text::from_error(&error),
            }),
        }
    }
}

/// Rejects a deletion that would break another installation.
///
/// A dependency exists when another source lives under a removed path, or
/// when its symlink resolves through one. Links are resolved lexically so a
/// broken dependent is still detected.
fn check_dependents(scan: &Scan, plan: &DeletePlan) -> Result<()> {
    let removed: BTreeSet<_> = std::iter::once(&plan.location)
        .chain(&plan.links)
        .map(|location| location.path.as_path())
        .collect();
    for source in &scan.installations {
        if removed.contains(source.path.as_path()) {
            continue;
        }
        let mut depends = removed.iter().any(|path| source.path.starts_with(path));
        if !depends && let (Some(link), Some(_)) = (&source.link, &source.target) {
            let parent = source.path.parent().expect("skill source has a parent");
            let _ = package::resolve_link(parent, link, |part| {
                depends = removed.iter().any(|path| part.starts_with(path));
                !depends
            });
        }
        if depends {
            let path = source.path.display();
            bail!(Text::new(
                format!("Another skill depends on this location: {path}"),
                format!("其他技能依赖此位置：{path}")
            ));
        }
    }
    Ok(())
}

/// Reads a raw symlink target, treating a non-link (`EINVAL`) and a missing
/// path the same way: `None`.
fn raw_link(path: &Path) -> Result<Option<PathBuf>> {
    match fs::read_link(path) {
        Ok(link) => Ok(Some(link)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) => {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

/// Confirms the parent still canonicalizes to itself, so the planned path is
/// not behind a symlink that was retargeted after the preview.
fn verify_parent(path: &Path) -> Result<()> {
    let parent = path.parent().localized(changed())?;
    ensure!(discovery::canonical_location(parent)? == parent, changed());
    Ok(())
}

/// The standard message for a path that changed since the preview.
fn changed() -> Text {
    Text::new(
        "The skill or its links changed. Rescan and review the deletion again.",
        "技能或链接发生变化。请重新扫描并确认删除。",
    )
}
