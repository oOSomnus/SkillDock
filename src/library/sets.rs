//! Named skill sets: saved groups of chosen library versions.
//!
//! A set stores member version IDs only. Skill files and tool links stay
//! independent: changing a set never copies, edits, or unlinks a skill.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail, ensure};
use rusqlite::params;

use crate::{
    i18n::{LocalizedContext, LocalizedText as Text},
    package,
};

use super::Library;

/// A named group of library versions, at most one per skill name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkillSet {
    /// Set name; follows the same rules as a portable skill name.
    pub name: String,
    /// Chosen versions, sorted by skill name.
    pub members: Vec<SkillSetMember>,
}

/// One chosen version inside a skill set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkillSetMember {
    /// Skill name read from the version row.
    pub skill_name: String,
    /// Chosen library version ID.
    pub variant_id: String,
}

/// Rejects names that cannot be stored and shown consistently.
pub(super) fn validate_set_name(name: &str) -> Result<()> {
    ensure!(
        package::valid_name(name),
        Text::new(
            "Invalid skill set name. Use lowercase letters, digits and single interior hyphens (1–64 bytes).",
            "技能集名称无效。请使用小写字母、数字和单个内部连字符（1–64 字节）。",
        )
    );
    Ok(())
}

fn conflict(name: &str, skill_name: &str) -> Text {
    Text::new(
        format!(
            "Skill set {name} already has a different version of {skill_name}. Remove that member first."
        ),
        format!("技能集 {name} 已有 {skill_name} 的另一个版本。请先移除该成员。"),
    )
}

/// Merges additions into the existing members, keeping the result sorted.
fn merged(
    name: &str,
    current: &[SkillSetMember],
    additions: &BTreeMap<String, String>,
) -> SkillSet {
    let mut members: BTreeMap<String, String> = current
        .iter()
        .map(|member| (member.skill_name.clone(), member.variant_id.clone()))
        .collect();
    members.extend(
        additions
            .iter()
            .map(|(skill_name, variant_id)| (skill_name.clone(), variant_id.clone())),
    );
    SkillSet {
        name: name.to_owned(),
        members: members
            .into_iter()
            .map(|(skill_name, variant_id)| SkillSetMember {
                skill_name,
                variant_id,
            })
            .collect(),
    }
}

impl Library {
    /// Lists set names and their visible member counts, sorted by name.
    pub fn skill_sets(&self) -> Result<Vec<(String, usize)>> {
        let mut query = self.db.prepare(
            "SELECT s.name, COUNT(m.variant_id) FROM skill_sets s
             LEFT JOIN skill_set_members m ON m.set_name = s.name
                 AND m.variant_id NOT IN (SELECT id FROM deleted_variants)
             GROUP BY s.name ORDER BY s.name",
        )?;
        Ok(query
            .query_map([], |row| Ok((row.get(0)?, row.get::<_, i64>(1)? as usize)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Returns one set, or a user-facing error when it does not exist.
    pub fn skill_set(&self, name: &str) -> Result<SkillSet> {
        self.lookup_skill_set(name)?.localized(Text::new(
            format!("No skill set named {name}."),
            format!("技能集 {name} 不存在。"),
        ))
    }

    /// Returns one set when it exists, without inventing an error for reads
    /// that create it on demand.
    pub(super) fn lookup_skill_set(&self, name: &str) -> Result<Option<SkillSet>> {
        let exists: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM skill_sets WHERE name = ?)",
            [name],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(None);
        }
        let mut query = self.db.prepare(
            "SELECT v.name, m.variant_id FROM skill_set_members m
             JOIN variants v ON v.id = m.variant_id
             WHERE m.set_name = ? AND m.variant_id NOT IN (SELECT id FROM deleted_variants)
             ORDER BY v.name, m.variant_id",
        )?;
        let members = query
            .query_map([name], |row| {
                Ok(SkillSetMember {
                    skill_name: row.get(0)?,
                    variant_id: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Some(SkillSet {
            name: name.to_owned(),
            members,
        }))
    }

    /// Creates an empty set.
    pub fn create_skill_set(&mut self, name: &str) -> Result<SkillSet> {
        validate_set_name(name)?;
        if self.lookup_skill_set(name)?.is_some() {
            bail!(Text::new(
                format!("Skill set {name} already exists."),
                format!("技能集 {name} 已存在。"),
            ));
        }
        self.db
            .execute("INSERT INTO skill_sets (name) VALUES (?)", [name])?;
        Ok(SkillSet {
            name: name.to_owned(),
            members: Vec::new(),
        })
    }

    /// Adds chosen versions. The whole batch is rejected before any write when
    /// an ID is missing or conflicts with an existing member.
    pub fn add_skill_set_members(
        &mut self,
        name: &str,
        variant_ids: &[String],
    ) -> Result<SkillSet> {
        let current = self.skill_set(name)?;
        ensure!(
            !variant_ids.is_empty(),
            Text::new("Expected at least one version ID.", "至少需要一个版本 ID。",)
        );
        let requested: BTreeSet<String> = variant_ids.iter().cloned().collect();
        let mut resolved = Vec::with_capacity(requested.len());
        for variant_id in requested {
            let (skill_name, _) = self.variant_record(&variant_id).with_localized(|| {
                Text::new(
                    format!("No usable library version has ID {variant_id}."),
                    format!("资料库中没有可用的版本 {variant_id}。"),
                )
            })?;
            resolved.push((skill_name, variant_id));
        }

        let mut selected: BTreeMap<&str, &str> = BTreeMap::new();
        let mut additions = BTreeMap::new();
        for (skill_name, variant_id) in &resolved {
            if let Some(member) = current
                .members
                .iter()
                .find(|member| member.skill_name == *skill_name)
            {
                ensure!(member.variant_id == *variant_id, conflict(name, skill_name));
                continue;
            }
            if let Some(previous) = selected.insert(skill_name, variant_id) {
                ensure!(
                    previous == variant_id,
                    Text::new(
                        format!("Multiple versions of {skill_name} were supplied. Choose one."),
                        format!("同一批次提供了 {skill_name} 的多个版本，请选择一个。"),
                    )
                );
                continue;
            }
            additions.insert(skill_name.clone(), variant_id.clone());
        }

        if additions.is_empty() {
            return Ok(current);
        }
        self.write_skill_set_additions(name, &additions, false)?;
        Ok(merged(name, &current.members, &additions))
    }

    /// Removes members by skill name. Every requested name must be present, so
    /// a typo cannot leave a half-applied batch.
    pub fn remove_skill_set_members(
        &mut self,
        name: &str,
        skill_names: &[String],
    ) -> Result<SkillSet> {
        let current = self.skill_set(name)?;
        ensure!(
            !skill_names.is_empty(),
            Text::new(
                "Expected at least one skill name.",
                "至少需要一个技能名称。",
            )
        );
        let requested: BTreeSet<&str> = skill_names.iter().map(String::as_str).collect();
        let mut removed = Vec::with_capacity(requested.len());
        for skill_name in &requested {
            let member = current
                .members
                .iter()
                .find(|member| member.skill_name == *skill_name)
                .localized(Text::new(
                    format!("Skill set {name} has no member named {skill_name}."),
                    format!("技能集 {name} 没有名为 {skill_name} 的成员。"),
                ))?;
            removed.push(member.variant_id.clone());
        }

        let tx = self.db.transaction()?;
        for variant_id in &removed {
            tx.execute(
                "DELETE FROM skill_set_members WHERE set_name = ? AND variant_id = ?",
                params![name, variant_id],
            )?;
        }
        tx.commit()?;
        Ok(SkillSet {
            name: name.to_owned(),
            members: current
                .members
                .into_iter()
                .filter(|member| !requested.contains(member.skill_name.as_str()))
                .collect(),
        })
    }

    /// Deletes the set and its member rows. Skills and links are untouched.
    pub fn delete_skill_set(&mut self, name: &str) -> Result<()> {
        self.skill_set(name)?;
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM skill_set_members WHERE set_name = ?", [name])?;
        tx.execute("DELETE FROM skill_sets WHERE name = ?", [name])?;
        tx.commit()?;
        Ok(())
    }

    /// Writes checked additions and optionally creates the set in one
    /// transaction.
    pub(super) fn write_skill_set_additions(
        &mut self,
        name: &str,
        additions: &BTreeMap<String, String>,
        create: bool,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        if create {
            tx.execute("INSERT INTO skill_sets (name) VALUES (?)", [name])?;
        }
        for (skill_name, variant_id) in additions {
            tx.execute(
                "INSERT INTO skill_set_members (set_name, variant_id) VALUES (?, ?)",
                params![name, variant_id],
            )
            .with_localized(|| conflict(name, skill_name))?;
        }
        tx.commit()?;
        Ok(())
    }
}
