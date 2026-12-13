//! Linking library variants into tool skill directories.
//!
//! A plan is pure data. It records the expected path identity and reader set,
//! so applying can reject a filesystem or configuration change that happened
//! between preview and confirmation.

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

use super::{
    Entry, Library, Report, SkillGroup, SkillSet, Snapshot, Variant, guard_root, record_deployment,
};

/// One planned link update.
#[derive(Clone, Debug)]
pub struct LinkChange {
    /// Skill name, shown in the confirmation view.
    pub skill_name: String,
    /// Link path in the tool directory.
    pub path: PathBuf,
    /// Tools that read this path, including aliases that depend on it.
    pub readers: Vec<String>,
    /// Root the path belongs to.
    root: PathBuf,
    /// Variant currently linked here, if any.
    previous: Option<String>,
    /// Variant that should be linked after applying; `None` disables.
    next: Option<String>,
    /// Digest this plan confirmed for `next`; apply rejects an external edit.
    expected_digest: Option<blake3::Hash>,
    /// Shape of the existing or new link target.
    shape: Shape,
    /// Filesystem identity expected at apply time.
    stamp: Option<String>,
}

impl LinkChange {
    /// Whether applying this change creates or replaces a link.
    pub fn enabling(&self) -> bool {
        self.next.is_some()
    }
    /// Whether an existing managed link is retargeted.
    pub fn replacing(&self) -> bool {
        self.next.is_some() && self.previous.is_some()
    }

    /// Recomputes the readers visible from `root` for this path.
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

/// A set of link changes plus problems that prevented some of them.
#[derive(Clone, Debug, Default)]
pub struct LinkPlan {
    /// Changes to apply.
    pub changes: Vec<LinkChange>,
    /// Problems the user must resolve or acknowledge.
    pub notes: Vec<Diagnostic>,
}

impl LinkPlan {
    /// Adds readers of aliases that resolve through a changed path, then
    /// normalizes notes so an unchanged plan compares equal across previews.
    fn with_affected_readers(mut self, scan: &Scan) -> Self {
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
    /// Applies each planned link independently, collecting failures.
    ///
    /// Alias readers are recomputed from a fresh scan, and every change
    /// rechecks its own identity and reader set inside `apply_link`.
    pub fn apply_links(&mut self, plan: LinkPlan) -> Result<Report> {
        let scan = self.scan()?;
        let aliases = link_alias_readers(&scan, &plan.changes);
        let mut report = Report {
            notes: plan.notes,
            ..Report::default()
        };
        for change in plan.changes {
            let result = self.apply_link(&change, &scan, aliases.get(&change.path));
            report.record_journal_change(
                &change.path,
                result,
                Text::new(
                    "Deployment is awaiting staging cleanup",
                    "部署变更仍在等待清理暂存文件",
                ),
            );
        }
        Ok(report)
    }

    /// Applies one change after revalidating everything the preview observed.
    ///
    /// Hidden invariants:
    /// - the root must still be present and unblocked;
    /// - the path identity and complete reader set must be unchanged;
    /// - an existing managed link must still point at `previous`;
    /// - replacing a link with an external same-name source is refused, since
    ///   another tool might already resolve that source;
    /// - the link is created through the journal and the deployment row is
    ///   written in the same transaction.
    fn apply_link(
        &mut self,
        change: &LinkChange,
        scan: &Scan,
        alias_readers: Option<&BTreeSet<String>>,
    ) -> Result<journal::ChangeOutcome> {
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
            if let Some(expected) = change.expected_digest {
                ensure!(
                    next.digest == Some(expected),
                    Text::new(
                        "The library skill changed after the preview. Rescan and try again.",
                        "资料库技能在预览之后发生变化，请刷新"
                    )
                );
            }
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
    }

    /// Verifies that `path` is still the managed link recorded for `variant`
    /// and `shape`.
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
    /// Plans one requested state for a single skill and library version.
    ///
    /// Returns an empty plan when the skill or version disappeared between
    /// the snapshot and the click.
    pub fn plan_links(
        &self,
        name: &str,
        variant_id: &str,
        targets: &[String],
        enable: bool,
    ) -> LinkPlan {
        let Some(group) = self.groups.iter().find(|group| group.name == name) else {
            return LinkPlan::default();
        };
        let Some(variant) = group
            .variants
            .iter()
            .find(|variant| variant.id == variant_id)
        else {
            return LinkPlan::default();
        };
        let plan = if enable {
            self.plan_enabling(group, variant, targets)
        } else {
            self.plan_disabling(
                group,
                Some(variant_id),
                targets.iter().map(String::as_str),
                true,
            )
        };
        plan.with_affected_readers(&self.scan)
    }

    /// Plans one requested state (enable or disable) for every selected skill
    /// in the given tools.
    ///
    /// Notes are prefixed with the skill name so the bulk preview stays
    /// attributable when several skills share a problem.
    pub fn plan_bulk_links(
        &self,
        names: &BTreeSet<String>,
        targets: &[String],
        enable: bool,
    ) -> LinkPlan {
        let mut plan = LinkPlan::default();
        for group in self
            .groups
            .iter()
            .filter(|group| names.contains(&group.name))
        {
            let group_plan = if enable {
                self.plan_bulk_enabling(group, targets)
            } else {
                self.plan_disabling(group, None, targets.iter().map(String::as_str), true)
            };
            plan.changes.extend(group_plan.changes);
            plan.notes
                .extend(group_plan.notes.into_iter().map(|mut note| {
                    note.message = note.message.prefixed(Text::plain(group.name.clone()));
                    note
                }));
        }
        plan.with_affected_readers(&self.scan)
    }

    /// Plans one requested state for exactly the versions a set chose.
    ///
    /// Unlike name-based bulk deployment, a set never substitutes another
    /// version for a member the library no longer exposes.
    pub fn plan_skill_set_links(
        &self,
        set: &SkillSet,
        targets: &[String],
        enable: bool,
    ) -> Result<LinkPlan> {
        ensure!(
            !set.members.is_empty(),
            Text::new(
                format!("Skill set {} has no members.", set.name),
                format!("技能集 {} 没有成员。", set.name),
            )
        );
        let mut plan = LinkPlan::default();
        for member in &set.members {
            let group = self
                .groups
                .iter()
                .find(|group| group.name == member.skill_name)
                .localized(Text::new(
                    format!(
                        "Skill set {} contains {}, but that skill is not visible. Rescan and try again.",
                        set.name, member.skill_name
                    ),
                    format!(
                        "技能集 {} 包含 {}，但该技能当前不可见。请刷新后重试。",
                        set.name, member.skill_name
                    ),
                ))?;
            let variant = group
                .variants
                .iter()
                .find(|variant| variant.id == member.variant_id)
                .localized(Text::new(
                    format!(
                        "Skill set {} contains {} with version {}, but that version is not visible. Rescan and try again.",
                        set.name, member.skill_name, member.variant_id
                    ),
                    format!(
                        "技能集 {} 包含 {} 的版本 {}，但该版本当前不可见。请刷新后重试。",
                        set.name, member.skill_name, member.variant_id
                    ),
                ))?;
            let member_plan = if enable {
                if variant.digest.is_none() {
                    plan.notes.push(Diagnostic {
                        path: PathBuf::new(),
                        message: Text::new(
                            "This library version is unreadable and cannot be enabled.",
                            "此资料库版本无法读取，不能启用。",
                        )
                        .prefixed(Text::plain(member.skill_name.clone())),
                    });
                    continue;
                }
                self.plan_enabling(group, variant, targets)
            } else {
                self.plan_disabling(
                    group,
                    Some(member.variant_id.as_str()),
                    targets.iter().map(String::as_str),
                    false,
                )
            };
            plan.changes.extend(member_plan.changes);
            plan.notes
                .extend(member_plan.notes.into_iter().map(|mut note| {
                    note.message = note
                        .message
                        .prefixed(Text::plain(member.skill_name.clone()));
                    note
                }));
        }
        Ok(plan.with_affected_readers(&self.scan))
    }

    /// Resolves enabled/disabled state for a bulk enable request.
    ///
    /// Each target may already read an external copy, an unreadable
    /// deployment, or a different version; only targets with a single
    /// readable library version are planned automatically. Otherwise a note
    /// asks the user to resolve the skill manually.
    fn plan_bulk_enabling(&self, group: &SkillGroup, targets: &[String]) -> LinkPlan {
        let mut plan = LinkPlan::default();
        let mut missing = Vec::new();
        for target in targets {
            let visible: Vec<_> = group
                .entries
                .iter()
                .filter(|entry| entry.source.readers.contains(target))
                .collect();
            if visible.is_empty() {
                missing.push(target.clone());
            } else if let Some(entry) = visible
                .iter()
                .find(|entry| entry.owned_by.is_none() && entry.source.target.is_some())
            {
                plan.notes.push(external_notice(&entry.source));
            } else if !visible
                .iter()
                .any(|entry| entry.source.target.is_some() && entry.source.warning.is_none())
            {
                plan.notes.push(Diagnostic {
                    path: visible[0].source.path.clone(),
                    message: Text::new(
                        format!("{target} has an unreadable deployment. Check Sources & versions."),
                        format!("{target} 的部署无法读取，请检查「来源与版本」。"),
                    ),
                });
            }
        }
        if missing.is_empty() {
            return plan;
        }

        let mut versions = group
            .variants
            .iter()
            .filter(|variant| variant.digest.is_some());
        let message = match (versions.next(), versions.next()) {
            (Some(variant), None) => {
                let planned = self.plan_enabling(group, variant, &missing);
                plan.changes = planned.changes;
                plan.notes.extend(planned.notes);
                return plan;
            }
            (Some(_), Some(_)) => Text::new(
                "Multiple library versions are available. Choose one in Sources & versions.",
                "有多个可用的资料库版本，请在「来源与版本」中选择。",
            ),
            _ if group.variants.is_empty() => Text::new(
                "Migrate this skill to the library before enabling it.",
                "请先将此技能迁入资料库。",
            ),
            _ => Text::new(
                "No library version is readable. Check Sources & versions.",
                "资料库版本均无法读取，请检查「来源与版本」。",
            ),
        };
        plan.notes.push(Diagnostic {
            path: PathBuf::new(),
            message,
        });
        plan
    }

    /// Plans enabling `variant` for the given tools.
    ///
    /// A tool already reading a different version of the same skill has its
    /// managed link retargeted. A tool with an external same-name copy is
    /// reported instead: enabling would shadow or conflict with that copy.
    /// Shared roots are processed first so later targets reuse them.
    fn plan_enabling(&self, group: &SkillGroup, variant: &Variant, targets: &[String]) -> LinkPlan {
        let name = group.name.as_str();
        let variant_id = variant.id.as_str();
        let mut plan = LinkPlan::default();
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
                        let mut change =
                            change_for_entry(group, entry, Some(variant_id.to_owned()));
                        change.expected_digest = variant.digest;
                        add_change(change, root, &mut plan, &mut changes);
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
                            skill_name: group.name.clone(),
                            path,
                            readers: Vec::new(),
                            root: root.path.clone(),
                            previous: None,
                            next: Some(variant_id.to_owned()),
                            expected_digest: variant.digest,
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
        plan.changes = changes.into_values().collect();
        plan
    }

    /// Plans to remove all managed links for a skill that are read by this
    /// tool, leaving links for other tools in shared directories intact.
    pub fn plan_tool_disable(&self, name: &str, target: &str) -> LinkPlan {
        self.groups
            .iter()
            .find(|group| group.name == name)
            .map_or_else(LinkPlan::default, |group| {
                self.plan_disabling(group, None, std::iter::once(target), true)
                    .with_affected_readers(&self.scan)
            })
    }

    /// Plans disabling links for a skill, optionally restricted to one variant.
    ///
    /// A tool that still reads an unmanaged external copy produces a note
    /// when `warn_external` is set: disabling the managed link would not
    /// remove what the tool sees. A set request passes `false` because that
    /// copy is outside the saved versions it asked to remove.
    fn plan_disabling<'a>(
        &self,
        group: &SkillGroup,
        variant_id: Option<&str>,
        targets: impl IntoIterator<Item = &'a str>,
        warn_external: bool,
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
                        let mut change = change_for_entry(group, entry, None);
                        // Broken links can be scanned using a fallback shape.
                        change.readers = change.readers_in(root);
                        if change.readers.iter().any(|reader| reader == target) {
                            changes.insert(entry.source.path.clone(), change);
                        }
                    }
                } else if warn_external
                    && entry.source.target.is_some()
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
        plan.changes = changes.into_values().collect();
        plan
    }

    /// Picks the root to write when a tool has several candidates.
    ///
    /// Prefers an available root with exactly one reader, then the smallest
    /// reader set, then path order, so a shared directory is only used when
    /// the tool has no private directory.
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

/// Finds readers of symlinks that resolve through one of the changed paths.
///
/// Hidden invariant: an alias can depend on a destination even when it is
/// currently broken, so resolution is lexical and does not require the path to
/// exist. Changing the destination would change or break what that tool reads.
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

/// Merges alias readers into a change's reader list, keeping it sorted.
fn include_alias_readers(readers: &mut Vec<String>, aliases: Option<&BTreeSet<String>>) {
    if let Some(aliases) = aliases {
        readers.extend(aliases.iter().cloned());
        readers.sort();
        readers.dedup();
    }
}

/// Iterates installations that expose `name` to at least one of `readers`.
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

/// Builds the note shown when an external copy blocks a deployment.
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

/// Builds a link change from a scanned entry, using the recorded deployment
/// shape when the link is broken.
fn change_for_entry(group: &SkillGroup, entry: &Entry, next: Option<String>) -> LinkChange {
    LinkChange {
        skill_name: group.name.clone(),
        path: entry.source.path.clone(),
        readers: entry.source.readers.clone(),
        root: entry.source.root.clone(),
        previous: entry.owned_by.clone(),
        next,
        expected_digest: None,
        shape: entry.deployed_shape.unwrap_or(entry.source.shape),
        stamp: entry.stamp.clone(),
    }
}
