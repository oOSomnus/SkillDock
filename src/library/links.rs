use crate::i18n::{LocalizedContext, LocalizedText as Text};

use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use rusqlite::OptionalExtension;

use crate::{
    discovery::{Diagnostic, Root, Scan, Shape},
    journal::{self, bytes, identity},
};

use super::{Entry, Library, Report, Snapshot, guard_root, outside_root, record_deployment};

#[derive(Clone, Debug)]
pub struct LinkChange {
    pub path: PathBuf,
    pub readers: Vec<String>,
    root: PathBuf,
    previous: Option<String>,
    next: Option<String>,
    shape: Shape,
    stamp: Option<String>,
}

impl LinkChange {
    pub fn enabling(&self) -> bool {
        self.next.is_some()
    }
    pub fn replacing(&self) -> bool {
        self.next.is_some() && self.previous.is_some()
    }
}

#[derive(Clone, Debug, Default)]
pub struct LinkPlan {
    pub changes: Vec<LinkChange>,
    pub notes: Vec<Diagnostic>,
}

impl Library {
    pub fn apply_links(&mut self, plan: LinkPlan) -> Result<Report> {
        let scan = self.scan()?;
        let mut report = Report {
            changed: 0,
            notes: plan.notes,
        };
        for change in plan.changes {
            report.attempt(change.path.clone(), || self.apply_link(&change, &scan));
        }
        Ok(report)
    }

    fn apply_link(&mut self, change: &LinkChange, scan: &Scan) -> Result<()> {
        let root = scan
            .roots
            .iter()
            .find(|root| root.path == change.root)
            .localized(Text::new(
                "The destination skills directory changed",
                "目标技能目录已更改",
            ))?;
        ensure!(
            identity(&change.path)? == change.stamp,
            Text::new(
                "The destination changed after the preview. Rescan and try again.",
                "目标在预览之后发生变化，请刷新"
            )
        );
        if let Some(previous) = &change.previous {
            self.check_managed(&change.path, previous, change.shape)?;
        } else {
            ensure!(
                change.stamp.is_none(),
                Text::new("The destination is already occupied", "目标位置已被占用")
            );
        }

        let next = change
            .next
            .as_deref()
            .map(|id| self.find_variant(id))
            .transpose()?;
        if let Some(next) = &next {
            ensure!(
                next.digest.is_some(),
                Text::new(
                    "The library skill is damaged or unreadable",
                    "资料库技能已损坏或无法读取"
                )
            );
            fs::create_dir_all(&root.path)?;
        }
        guard_root(&change.root, &change.path)?;
        let outside = outside_root(&change.path, &scan.roots)?;
        journal::change(
            &mut self.db,
            &change.path,
            &outside,
            change.stamp.clone(),
            |staged| {
                if let Some(next) = &next {
                    symlink(next.link_target(change.shape), staged)?;
                }
                Ok(())
            },
            |tx, _| {
                if let Some(next) = &next {
                    record_deployment(tx, &change.path, &change.root, &next.id, change.shape)?;
                } else {
                    tx.execute(
                        "DELETE FROM deployments WHERE path = ?",
                        [bytes(&change.path)],
                    )?;
                }
                Ok(())
            },
        )
    }
    pub(super) fn check_managed(&self, path: &Path, variant: &str, shape: Shape) -> Result<()> {
        let row = self
            .db
            .query_row(
                "SELECT variant, file FROM deployments WHERE path = ?",
                [bytes(path)],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            )
            .optional()?;
        ensure!(
            row == Some((variant.to_owned(), shape == Shape::File)),
            Text::new(
                "Another skill occupies this location",
                "此位置已被其他技能占用"
            )
        );
        let variant = self.find_variant(variant)?;
        ensure!(
            fs::read_link(path).ok().as_deref() == Some(variant.link_target(shape)),
            Text::new("This path changed outside SkillDock", "此路径已在外部修改")
        );
        Ok(())
    }
}

impl Snapshot {
    pub fn plan_links(
        &self,
        name: &str,
        variant_id: &str,
        targets: &[String],
        enable: bool,
    ) -> LinkPlan {
        let mut plan = LinkPlan::default();
        let Some(group) = self.groups.iter().find(|group| group.name == name) else {
            return plan;
        };
        let Some(variant) = group
            .variants
            .iter()
            .find(|variant| variant.id == variant_id)
        else {
            return plan;
        };
        let mut changes = BTreeMap::new();
        // A harness with only a shared directory goes first, so the bulk operation can reuse it.
        let mut targets = targets
            .iter()
            .map(|target| {
                let root = self.preferred_root(target);
                let readers = root.map_or(0, |root| root.readers.len());
                (target, root, readers)
            })
            .collect::<Vec<_>>();
        targets.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(b.0)));

        for (target, root, _) in targets {
            let visible = group
                .entries
                .iter()
                .filter(|entry| entry.source.readers.contains(target))
                .collect::<Vec<_>>();
            let owned = visible
                .iter()
                .filter(|entry| entry.owned_by.as_deref() == Some(variant_id));
            if !enable {
                for entry in owned {
                    changes.insert(entry.source.path.clone(), change_for_entry(entry, None));
                }
                if visible
                    .iter()
                    .any(|entry| entry.source.target.is_some() && entry.owned_by.is_none())
                {
                    plan.notes.push(Diagnostic {
                        path: root.map_or_else(PathBuf::new, |root| root.path.clone()),
                        message: Text::new(format!("{target} still has an external copy. Migrate it before disabling it."), format!("{target} 还有外部副本，需先接管才能停用")),
                    });
                }
                continue;
            }

            let unowned: Vec<_> = visible
                .iter()
                .filter(|entry| entry.owned_by.is_none() && entry.source.target.is_some())
                .collect();
            if !unowned.is_empty() {
                plan.notes
                    .extend(unowned.into_iter().map(|entry| Diagnostic {
                        path: entry.source.path.clone(),
                        message: Text::new(format!("{target} already has an external skill with this name. Resolve its source first."), format!("{target} 已发现外部同名技能，请先解决来源")),
                    }));
                continue;
            }
            let existing: Vec<_> = visible
                .iter()
                .filter(|entry| entry.owned_by.is_some())
                .collect();
            if !existing.is_empty() {
                for entry in existing {
                    if entry.owned_by.as_deref() != Some(variant_id) {
                        changes.insert(
                            entry.source.path.clone(),
                            change_for_entry(entry, Some(variant_id.to_owned())),
                        );
                    }
                }
                continue;
            }
            if changes.values().any(|change| {
                change.next.as_deref() == Some(variant_id) && change.readers.contains(target)
            }) {
                continue;
            }

            let Some(root) = root else {
                plan.notes.push(Diagnostic {
                    path: PathBuf::new(),
                    message: Text::new(
                        format!("{target} has no configured skill directory"),
                        format!("{target} 未配置技能目录"),
                    ),
                });
                continue;
            };
            let path = root.path.join(&variant.name);
            match identity(&path) {
                Ok(None) => {
                    changes.insert(
                        path.clone(),
                        LinkChange {
                            path,
                            readers: root.readers.clone(),
                            root: root.path.clone(),
                            previous: None,
                            next: Some(variant_id.to_owned()),
                            shape: Shape::Directory,
                            stamp: None,
                        },
                    );
                }
                Ok(Some(_)) => plan.notes.push(Diagnostic {
                    path,
                    message: Text::new("The destination is already occupied", "目标位置已被占用"),
                }),
                Err(error) => plan.notes.push(Diagnostic {
                    path,
                    message: Text::from_error(&error).prefixed(Text::new(
                        "Could not check the destination",
                        "无法检查目标位置",
                    )),
                }),
            }
        }
        plan.changes = changes.into_values().collect();
        plan.notes
            .sort_by(|a, b| (&a.path, &a.message).cmp(&(&b.path, &b.message)));
        plan.notes
            .dedup_by(|a, b| a.path == b.path && a.message == b.message);
        plan
    }

    fn preferred_root(&self, harness: &str) -> Option<&Root> {
        self.scan
            .roots
            .iter()
            .filter(|root| root.preferred.iter().any(|name| name == harness))
            .min_by_key(|root| {
                (
                    root.readers.len() != 1,
                    root.readers.len(),
                    !root.available,
                    &root.path,
                )
            })
    }
}

fn change_for_entry(entry: &Entry, next: Option<String>) -> LinkChange {
    LinkChange {
        path: entry.source.path.clone(),
        readers: entry.source.readers.clone(),
        root: entry.source.root.clone(),
        previous: entry.owned_by.clone(),
        next,
        shape: entry.source.shape,
        stamp: entry.stamp.clone(),
    }
}
