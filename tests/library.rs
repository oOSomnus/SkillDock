use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
};

use anyhow::Result;
use skilldock::{
    discovery::Environment,
    i18n::Language,
    library::{Appearance, Choice, Library, SkillGroup, Snapshot},
};

struct Fixture {
    _directory: tempfile::TempDir,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let home = directory.path().canonicalize()?.join("home");
        fs::create_dir(&home)?;
        Ok(Self {
            _directory: directory,
            home,
        })
    }

    fn open(&self) -> Result<Library> {
        Library::open(Environment::under(self.home.clone(), None))
    }

    fn pack(&self, root: &str, name: &str, content: &str) -> Result<PathBuf> {
        let pack = self.home.join(root).join(name);
        fs::create_dir_all(&pack)?;
        fs::write(pack.join("SKILL.md"), description(name, content))?;
        Ok(pack)
    }
}

fn description(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: Example skill\n---\n\n# {body}\n")
}

fn group<'a>(snapshot: &'a Snapshot, name: &str) -> &'a SkillGroup {
    snapshot
        .groups
        .iter()
        .find(|group| group.name == name)
        .unwrap()
}

#[test]
fn appearance_defaults_to_system_and_persists_changes() -> Result<()> {
    let fixture = Fixture::new()?;
    let library = fixture.open()?;
    assert_eq!(library.appearance()?, Appearance::System);
    library.set_appearance(Appearance::Dark)?;
    drop(library);

    let library = fixture.open()?;
    assert_eq!(library.appearance()?, Appearance::Dark);
    library.set_appearance(Appearance::Light)?;
    assert_eq!(library.appearance()?, Appearance::Light);
    library.set_appearance(Appearance::System)?;
    drop(library);

    assert_eq!(fixture.open()?.appearance()?, Appearance::System);
    Ok(())
}

#[test]
fn language_defaults_to_system_and_persists_changes() -> Result<()> {
    let fixture = Fixture::new()?;
    let library = fixture.open()?;
    assert_eq!(library.language()?, None);
    library.set_language(Language::Chinese)?;
    drop(library);

    let library = fixture.open()?;
    assert_eq!(library.language()?, Some(Language::Chinese));
    library.set_language(Language::English)?;
    drop(library);

    assert_eq!(fixture.open()?.language()?, Some(Language::English));
    Ok(())
}

#[test]
fn shared_source_and_pi_alias_migrate_edit_toggle_and_restore() -> Result<()> {
    let fixture = Fixture::new()?;
    let original = fixture.pack(".agents/skills", "release-notes", "Before editing")?;
    let scripts = original.join("scripts");
    fs::create_dir(&scripts)?;
    fs::write(scripts.join("check.sh"), "test resource\n")?;
    fs::set_permissions(scripts.join("check.sh"), fs::Permissions::from_mode(0o751))?;
    symlink("scripts/check.sh", original.join("local-script"))?;
    let pi = fixture.home.join(".pi/agent/skills");
    fs::create_dir_all(&pi)?;
    let alias = pi.join("release-notes");
    let relative_target = "../../../.agents/skills/release-notes";
    symlink(relative_target, &alias)?;

    let mut library = fixture.open()?;
    let first = library.snapshot()?;
    assert!(first.first_run);
    let suggestions = first.suggested_migrations();
    assert_eq!(suggestions.len(), 2);
    assert!(!original.is_symlink());
    assert_eq!(fs::read_link(&alias)?, Path::new(relative_target));
    let report = library.migrate(&suggestions, Choice::KeepVersions, true)?;
    assert_eq!(report.changed, 2, "{:?}", report.notes);
    assert!(original.is_symlink());
    assert_eq!(fs::read_link(&original)?, fs::read_link(&alias)?);

    let snapshot = library.snapshot()?;
    assert!(!snapshot.first_run);
    assert!(snapshot.suggested_migrations().is_empty());
    let skill = group(&snapshot, "release-notes");
    assert_eq!(skill.variants.len(), 1);
    assert!(!skill.conflict());
    assert_eq!(
        skill
            .entries
            .iter()
            .filter(|entry| entry.owned_by.is_some())
            .count(),
        2
    );
    assert_eq!(
        fs::metadata(original.join("local-script"))?
            .permissions()
            .mode()
            & 0o777,
        0o751
    );

    let id = &skill.variants[0].id;
    let revision = library.read_variant(id)?.revision;
    library.save(id, revision, &description("release-notes", "After editing"))?;
    assert!(fs::read_to_string(alias.join("SKILL.md"))?.contains("After editing"));
    let snapshot = library.snapshot()?;
    let plan = snapshot.plan_links("release-notes", id, &["Codex".into(), "Pi".into()], false);
    assert_eq!(plan.changes.len(), 2);
    assert!(
        plan.changes
            .iter()
            .any(|change| change.readers.contains(&"Zed".into()))
    );
    assert_eq!(library.apply_links(plan)?.changed, 2);
    assert!(!original.exists() && !alias.exists());
    assert!(library.read_variant(id)?.text.contains("After editing"));

    let snapshot = library.snapshot()?;
    let enable = snapshot.plan_links("release-notes", id, &["Pi".into(), "Codex".into()], true);
    assert_eq!(enable.changes.len(), 1, "{enable:?}");
    assert_eq!(library.apply_links(enable)?.changed, 1);
    assert!(original.is_symlink());

    drop(library);
    let mut library = fixture.open()?;
    let history = library.snapshot()?.history;
    let original_record = history
        .iter()
        .find(|record| record.path == original)
        .unwrap();
    let alias_record = history.iter().find(|record| record.path == alias).unwrap();
    library.restore(&original_record.id)?;
    library.restore(&alias_record.id)?;
    assert!(!original.is_symlink());
    assert!(fs::read_to_string(original.join("SKILL.md"))?.contains("Before editing"));
    assert_eq!(fs::read_link(alias)?, Path::new(relative_target));
    assert!(library.read_variant(id)?.text.contains("After editing"));
    Ok(())
}

#[test]
fn conflicts_are_detected_using_the_entire_package_and_can_be_resolved() -> Result<()> {
    let fixture = Fixture::new()?;
    let one = fixture.pack(".claude/skills", "lint-project", "Instructions")?;
    let two = fixture.pack(".cursor/skills", "lint-project", "Instructions")?;
    fs::write(one.join("rules.txt"), "A")?;
    fs::write(two.join("rules.txt"), "B")?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let skill = group(&snapshot, "lint-project");
    assert!(skill.conflict());
    assert!(snapshot.suggested_migrations().is_empty());
    let selected = skill
        .entries
        .iter()
        .find(|entry| entry.source.path == one)
        .unwrap();
    let report = library.migrate(
        &skill.entries,
        Choice::UseEntry(Box::new(selected.clone())),
        true,
    )?;
    assert_eq!(report.changed, 2, "{:?}", report.notes);
    assert_eq!(fs::read_link(&one)?, fs::read_link(&two)?);
    assert_eq!(fs::read_to_string(two.join("rules.txt"))?, "A");

    let snapshot = library.snapshot()?;
    let skill = group(&snapshot, "lint-project");
    assert_eq!(skill.variants.len(), 2);
    assert!(!skill.conflict());
    let archive_record = snapshot
        .history
        .iter()
        .find(|entry| entry.path == two)
        .unwrap();
    library.restore(&archive_record.id)?;
    assert_eq!(fs::read_to_string(two.join("rules.txt"))?, "B");
    assert!(one.is_symlink());

    let snapshot = library.snapshot()?;
    let current = group(&snapshot, "lint-project");
    let variant = current
        .entries
        .iter()
        .find(|entry| entry.source.path == one)
        .unwrap()
        .owned_by
        .clone()
        .unwrap();
    let plan = snapshot.plan_links("lint-project", &variant, &["Cursor".into()], true);
    assert!(plan.changes.is_empty());
    assert_eq!(plan.notes.len(), 1);
    Ok(())
}

#[test]
fn custom_targets_are_persisted_and_foreign_paths_win_races() -> Result<()> {
    let fixture = Fixture::new()?;
    let source = fixture.pack(".agents/skills", "draft", "Draft")?;
    let custom_root = fixture.home.join("我的技能");
    fs::create_dir(&custom_root)?;
    let mut library = fixture.open()?;
    library.add_root("My Agent", &custom_root)?;
    let snapshot = library.snapshot()?;
    let discovered = &group(&snapshot, "draft").entries[0];
    let variant = library.import(discovered)?;
    assert!(!source.is_symlink());

    let snapshot = library.snapshot()?;
    let plan = snapshot.plan_links("draft", &variant.id, &["My Agent".into()], true);
    let destination = custom_root.join("draft");
    assert_eq!(plan.changes[0].path, destination);
    fs::write(&destination, "occupied")?;
    let report = library.apply_links(plan)?;
    assert_eq!(report.changed, 0);
    assert_eq!(report.notes.len(), 1);
    assert_eq!(fs::read_to_string(&destination)?, "occupied");
    fs::remove_file(&destination)?;

    let snapshot = library.snapshot()?;
    let plan = snapshot.plan_links("draft", &variant.id, &["My Agent".into()], true);
    assert_eq!(library.apply_links(plan)?.changed, 1);
    let snapshot = library.snapshot()?;
    let plan = snapshot.plan_links("draft", &variant.id, &["My Agent".into()], false);
    fs::remove_file(&destination)?;
    symlink(&source, &destination)?;
    assert_eq!(library.apply_links(plan)?.changed, 0);
    assert_eq!(fs::read_link(&destination)?, source);

    let old = library.read_variant(&variant.id)?;
    fs::write(&variant.document, description("draft", "Outside editor"))?;
    assert!(
        library
            .save(
                &variant.id,
                old.revision,
                &description("draft", "Inside editor")
            )
            .is_err()
    );
    assert!(
        library
            .read_variant(&variant.id)?
            .text
            .contains("Outside editor")
    );
    drop(library);
    assert!(
        fixture
            .open()?
            .snapshot()?
            .present_targets()
            .contains(&"My Agent".into())
    );
    Ok(())
}

#[test]
fn invalid_links_and_unavailable_roots_are_reported_without_changing_sources() -> Result<()> {
    let fixture = Fixture::new()?;
    let original = fixture.pack(".claude/skills", "clip", "Original")?;
    symlink("/missing", original.join("external"))?;
    let pi_root = fixture.home.join(".pi/agent/skills");
    fs::create_dir_all(&pi_root)?;
    symlink("../../../.agents/skills/broken", pi_root.join("broken"))?;
    fs::write(pi_root.join("loose.md"), description("loose", "Standalone"))?;
    let gemini = fixture.home.join(".gemini");
    fs::create_dir(&gemini)?;
    fs::write(gemini.join("skills"), "occupied")?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    assert!(!group(&snapshot, "clip").entries[0].adoptable());
    assert!(!group(&snapshot, "broken").entries[0].adoptable());
    let issue = snapshot
        .scan
        .diagnostics
        .iter()
        .find(|issue| issue.path == pi_root.join("broken"))
        .unwrap();
    assert_eq!(
        issue.message.get(Language::English),
        "The skill link's target is missing"
    );
    assert_eq!(issue.message.get(Language::Chinese), "技能链接的目标不存在");
    assert!(
        snapshot
            .scan
            .diagnostics
            .iter()
            .any(|issue| issue.path == gemini.join("skills"))
    );
    let suggestions = snapshot.suggested_migrations();
    assert_eq!(suggestions.len(), 1);
    let report = library.migrate(&suggestions, Choice::KeepVersions, true)?;
    assert_eq!(report.changed, 1, "{:?}", report.notes);
    assert!(pi_root.join("loose.md").is_symlink());
    assert!(fs::read_to_string(pi_root.join("loose.md"))?.contains("Standalone"));
    assert_eq!(
        fs::read_link(pi_root.join("broken"))?,
        Path::new("../../../.agents/skills/broken")
    );
    assert!(!original.is_symlink());
    Ok(())
}

#[test]
fn migration_in_a_read_only_root_preserves_the_original() -> Result<()> {
    let fixture = Fixture::new()?;
    let original = fixture.pack(".agents/skills", "read-only", "Original content")?;
    let root = original.parent().unwrap();
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    fs::set_permissions(root, fs::Permissions::from_mode(0o555))?;

    let can_write = fs::write(root.join(".permission-probe"), "").is_ok();
    if can_write {
        fs::remove_file(root.join(".permission-probe"))?;
        fs::set_permissions(root, fs::Permissions::from_mode(0o755))?;
        return Ok(()); // A privileged test runner can bypass the permission bits.
    }
    let attempt = library.migrate(&snapshot.suggested_migrations(), Choice::KeepVersions, true);
    fs::set_permissions(root, fs::Permissions::from_mode(0o755))?;
    let report = attempt?;
    assert_eq!(report.changed, 0);
    assert_eq!(report.notes.len(), 1);
    assert!(!original.is_symlink());
    assert_eq!(
        fs::read_to_string(original.join("SKILL.md"))?,
        description("read-only", "Original content")
    );
    Ok(())
}
