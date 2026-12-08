use crate::i18n::{LocalizedContext, LocalizedText as Text};

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use rusqlite::OptionalExtension;

use crate::{
    discovery::{Diagnostic, Installation, Root, Scan, Shape},
    journal::{self, bytes, identity},
    package,
};

use super::{Entry, Library, Report, SkillGroup, Snapshot, guard_root, record_deployment};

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

    fn readers_in(&self, root: &Root) -> Vec<String> {
        let depth = self
            .path
            .strip_prefix(&root.path)
            .expect("source in its skills directory")
            .components()
            .count();
        root.readers_for(self.shape, depth)
    }
}

#[derive(Clone, Debug, Default)]
pub struct LinkPlan {
    pub changes: Vec<LinkChange>,
    pub notes: Vec<Diagnostic>,
}

impl LinkPlan {
    fn with_changes(mut self, changes: impl Iterator<Item = LinkChange>, scan: &Scan) -> Self {
        self.changes = changes.collect();
        let aliases = link_alias_readers(scan, &self.changes);
        for change in &mut self.changes {
            include_alias_readers(&mut change.readers, aliases.get(&change.path));
        }
        self.notes
            .sort_by(|a, b| (&a.path, &a.message).cmp(&(&b.path, &b.message)));
        self.notes
            .dedup_by(|a, b| a.path == b.path && a.message == b.message);
        self
    }
}

impl Library {
    pub fn apply_links(&mut self, plan: LinkPlan) -> Result<Report> {
        let scan = self.scan()?;
        let aliases = link_alias_readers(&scan, &plan.changes);
        let mut report = Report {
            notes: plan.notes,
            ..Report::default()
        };
        for change in plan.changes {
            report.attempt(change.path.clone(), || {
                self.apply_link(&change, &scan, aliases.get(&change.path))
            });
        }
        Ok(report)
    }

    fn apply_link(
        &mut self,
        change: &LinkChange,
        scan: &Scan,
        alias_readers: Option<&BTreeSet<String>>,
    ) -> Result<()> {
        let root = scan
            .roots
            .iter()
            .find(|root| root.path == change.root)
            .localized(Text::new(
                "The destination skills directory changed",
                "目标技能目录已更改",
            ))?;
        ensure!(
            !root.blocked,
            Text::new(
                "The destination skills directory is unavailable",
                "目标技能目录不可用"
            )
        );
        guard_root(&change.root, &change.path)?;
        let readers = change.readers_in(root);
        let mut affected_readers = readers.clone();
        include_alias_readers(&mut affected_readers, alias_readers);
        ensure!(
            identity(&change.path)? == change.stamp && affected_readers == change.readers,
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
                !root.reserves(&change.path),
                Text::new(
                    "Claude Code reserves this destination",
                    "Claude Code 保留了此目标位置"
                )
            );
            ensure!(
                next.digest.is_some(),
                Text::new(
                    "The library skill is damaged or unreadable",
                    "资料库技能已损坏或无法读取"
                )
            );
            let deployments = self.deployments()?;
            if let Some(source) = same_name_sources(&next.name, &readers, scan.installations.iter())
                .find(|source| {
                    !deployments.iter().any(|record| {
                        record.path == source.path
                            && record.root == source.root
                            && self
                                .check_managed(&source.path, &record.variant, record.shape)
                                .is_ok()
                    })
                })
            {
                return Err(external_notice(source).message.into());
            }
        }
        journal::change(
            &mut self.db,
            &change.path,
            next.is_some(),
            change.stamp.clone(),
            |staged, _| {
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
        .map(|_| ())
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
        if !enable {
            return self.plan_disabling(
                group,
                Some(variant_id),
                targets.iter().map(String::as_str),
            );
        }
        let mut changes = BTreeMap::new();
        let add_change = |mut change: LinkChange,
                          root: &Root,
                          plan: &mut LinkPlan,
                          changes: &mut BTreeMap<PathBuf, LinkChange>| {
            change.readers = change.readers_in(root);
            let conflicts: Vec<_> = same_name_sources(
                name,
                &change.readers,
                group
                    .entries
                    .iter()
                    .filter(|entry| entry.owned_by.is_none())
                    .map(|entry| &entry.source),
            )
            .map(external_notice)
            .collect();
            if conflicts.is_empty() {
                changes.insert(change.path.clone(), change);
            } else {
                plan.notes.extend(conflicts);
            }
        };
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
                        let root = self
                            .scan
                            .roots
                            .iter()
                            .find(|root| root.path == entry.source.root)
                            .expect("source has a scanned skills directory");
                        add_change(
                            change_for_entry(entry, Some(variant_id.to_owned())),
                            root,
                            &mut plan,
                            &mut changes,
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
            if root.reserves(&path) {
                plan.notes.push(Diagnostic {
                    path,
                    message: Text::new(
                        "Claude Code reserves this destination",
                        "Claude Code 保留了此目标位置",
                    ),
                });
                continue;
            }
            match identity(&path) {
                Ok(None) => {
                    add_change(
                        LinkChange {
                            path,
                            readers: Vec::new(),
                            root: root.path.clone(),
                            previous: None,
                            next: Some(variant_id.to_owned()),
                            shape: Shape::Directory,
                            stamp: None,
                        },
                        root,
                        &mut plan,
                        &mut changes,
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
        plan.with_changes(changes.into_values(), &self.scan)
    }

    /// Plans to remove all managed links for a skill that are read by this tool.
    pub fn plan_tool_disable(&self, name: &str, target: &str) -> LinkPlan {
        self.groups
            .iter()
            .find(|group| group.name == name)
            .map_or_else(LinkPlan::default, |group| {
                self.plan_disabling(group, None, std::iter::once(target))
            })
    }

    fn plan_disabling<'a>(
        &self,
        group: &SkillGroup,
        variant_id: Option<&str>,
        targets: impl IntoIterator<Item = &'a str>,
    ) -> LinkPlan {
        let mut plan = LinkPlan::default();
        let mut changes = BTreeMap::new();
        for target in targets {
            let mut external = false;
            for entry in &group.entries {
                if let Some(owner) = &entry.owned_by {
                    if variant_id.is_none_or(|id| id == owner) {
                        let root = self
                            .scan
                            .roots
                            .iter()
                            .find(|root| root.path == entry.source.root)
                            .expect("source has a scanned skills directory");
                        let mut change = change_for_entry(entry, None);
                        // Broken links can be scanned using a fallback shape.
                        change.readers = change.readers_in(root);
                        if change.readers.iter().any(|reader| reader == target) {
                            changes.insert(entry.source.path.clone(), change);
                        }
                    }
                } else if entry.source.target.is_some()
                    && entry.source.readers.iter().any(|reader| reader == target)
                {
                    external = true;
                }
            }
            if external {
                plan.notes.push(Diagnostic {
                    path: self
                        .preferred_root(target)
                        .map_or_else(PathBuf::new, |root| root.path.clone()),
                    message: Text::new(
                        format!(
                            "{target} still has an external copy. Migrate it before disabling it."
                        ),
                        format!("{target} 还有外部副本，需先接管才能停用"),
                    ),
                });
            }
        }
        plan.with_changes(changes.into_values(), &self.scan)
    }

    fn preferred_root(&self, harness: &str) -> Option<&Root> {
        self.scan
            .roots
            .iter()
            .filter(|root| !root.blocked && root.preferred.iter().any(|name| name == harness))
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

// A symlink in another tool's root can depend on the destination, even if it is currently broken.
fn link_alias_readers(scan: &Scan, changes: &[LinkChange]) -> BTreeMap<PathBuf, BTreeSet<String>> {
    let mut readers: BTreeMap<_, BTreeSet<_>> = changes
        .iter()
        .map(|change| (change.path.clone(), BTreeSet::new()))
        .collect();
    if readers.is_empty() {
        return readers;
    }
    for source in &scan.installations {
        if let (Some(link), Some(parent)) = (&source.link, source.path.parent()) {
            let _ = package::resolve_link(parent, link, |path| {
                if let Some(affected) = readers.get_mut(path) {
                    affected.extend(source.readers.iter().cloned());
                }
                true
            });
        }
    }
    readers
}

fn include_alias_readers(readers: &mut Vec<String>, aliases: Option<&BTreeSet<String>>) {
    if let Some(aliases) = aliases {
        readers.extend(aliases.iter().cloned());
        readers.sort();
        readers.dedup();
    }
}

fn same_name_sources<'a>(
    name: &'a str,
    readers: &'a [String],
    sources: impl Iterator<Item = &'a Installation> + 'a,
) -> impl Iterator<Item = &'a Installation> {
    sources.filter(move |source| {
        source.name == name
            && source.target.is_some()
            && source.readers.iter().any(|reader| readers.contains(reader))
    })
}

fn external_notice(source: &Installation) -> Diagnostic {
    Diagnostic {
        path: source.path.clone(),
        message: Text::new(
            format!(
                "An external skill with this name is installed at {}. Resolve its source first.",
                source.path.display()
            ),
            format!("{} 已有外部同名技能，请先解决来源。", source.path.display()),
        ),
    }
}

fn change_for_entry(entry: &Entry, next: Option<String>) -> LinkChange {
    LinkChange {
        path: entry.source.path.clone(),
        readers: entry.source.readers.clone(),
        root: entry.source.root.clone(),
        previous: entry.owned_by.clone(),
        next,
        shape: entry.deployed_shape.unwrap_or(entry.source.shape),
        stamp: entry.stamp.clone(),
    }
}
