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
    journal::{self, bytes, identity},
    package,
};

use super::{Library, Report, guard_root};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeleteTarget {
    Variant(String),
    Source(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeleteLocation {
    pub path: PathBuf,
    pub readers: Vec<String>,
    stamp: Option<String>,
    link: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeletePlan {
    pub name: String,
    pub location: DeleteLocation,
    pub links: Vec<DeleteLocation>,
    target: DeleteTarget,
    shape: Shape,
    digest: Option<blake3::Hash>,
}

impl DeletePlan {
    pub fn is_variant(&self) -> bool {
        matches!(self.target, DeleteTarget::Variant(_))
    }

    pub fn is_link(&self) -> bool {
        self.location.link.is_some()
    }
}

impl Library {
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
                let source = scan
                    .installations
                    .iter()
                    .find(|source| source.path == *path)
                    .localized(Text::new("The skill source is missing", "技能来源不存在"))?;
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
                        readers: source.readers.clone(),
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

    pub fn apply_delete(&mut self, plan: DeletePlan) -> Result<Report> {
        let current = self.plan_delete(plan.target.clone())?;
        ensure!(current == plan, changed());
        let mut report = Report::default();
        for link in &plan.links {
            report.attempt(link.path.clone(), || self.remove_link(link));
            if !report.notes.is_empty() {
                break;
            }
        }
        if report.notes.is_empty() {
            report.attempt(plan.location.path.clone(), || self.remove_package(&plan));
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

    fn remove_link(&mut self, link: &DeleteLocation) -> Result<()> {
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

    fn remove_package(&mut self, plan: &DeletePlan) -> Result<()> {
        let location = &plan.location;
        if plan.is_link() {
            return self.remove_link(location);
        }
        let record = |tx: &rusqlite::Transaction<'_>| -> Result<()> {
            match &plan.target {
                DeleteTarget::Variant(id) => {
                    tx.execute("DELETE FROM deployments WHERE variant = ?", [id])?;
                    tx.execute("INSERT INTO deleted_variants (id) VALUES (?)", [id])?;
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
            return Ok(tx.commit()?);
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

fn raw_link(path: &Path) -> Result<Option<PathBuf>> {
    match fs::read_link(path) {
        Ok(link) => Ok(Some(link)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) => {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn verify_parent(path: &Path) -> Result<()> {
    let parent = path.parent().localized(changed())?;
    ensure!(discovery::canonical_location(parent)? == parent, changed());
    Ok(())
}

fn changed() -> Text {
    Text::new(
        "The skill or its links changed. Rescan and review the deletion again.",
        "技能或链接发生变化。请重新扫描并确认删除。",
    )
}
