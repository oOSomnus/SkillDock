//! Integration tests for discovery, migration, linking, deletion, and restore.

use std::{
    fs,
    io::Read,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
};

use anyhow::Result;
use skilldock::{
    discovery::Environment,
    i18n::Language,
    library::{
        Appearance, Choice, DeleteTarget, FontSize, Library, MigrationProgress, PackageContents,
        PackageItemKind, PackageSource, SkillGroup, Snapshot,
    },
};

/// A temporary home directory with a library rooted inside it.
struct Fixture {
    /// Owns the temporary directory for the duration of a test.
    _directory: tempfile::TempDir,
    /// Fake user home used by [`Environment::under`].
    home: PathBuf,
}

impl Fixture {
    /// Creates an empty fake home.
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let home = directory.path().canonicalize()?.join("home");
        fs::create_dir(&home)?;
        Ok(Self {
            _directory: directory,
            home,
        })
    }

    /// Opens a library under the fake home.
    fn open(&self) -> Result<Library> {
        Library::open(Environment::under(self.home.clone(), None))
    }

    /// Creates a skill package with a generated front matter document.
    fn pack(&self, root: &str, name: &str, content: &str) -> Result<PathBuf> {
        let pack = self.home.join(root).join(name);
        fs::create_dir_all(&pack)?;
        fs::write(pack.join("SKILL.md"), description(name, content))?;
        Ok(pack)
    }
}

/// Builds a minimal valid `SKILL.md` with `name` and `body`.
fn description(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: Example skill\n---\n\n# {body}\n")
}

#[test]
fn browses_nested_packages_and_saves_scripts_in_place() -> Result<()> {
    let fixture = Fixture::new()?;
    let pack = fixture.pack(".agents/skills", "review", "Review")?;
    let script = Path::new("scripts/check.sh");
    fs::create_dir_all(pack.join("scripts/nested"))?;
    fs::write(pack.join(script), "#!/bin/sh\necho before\n")?;
    fs::set_permissions(pack.join(script), fs::Permissions::from_mode(0o751))?;
    fs::write(pack.join("scripts/nested/notes.md"), "# Notes")?;
    fs::write(pack.join(".config"), "enabled=true")?;
    fs::write(pack.join("manual.pdf"), b"%PDF-1.7\n")?;
    symlink("scripts", pack.join("alias-dir"))?;
    symlink(script, pack.join("alias-script"))?;

    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let entries = &group(&snapshot, "review").entries;
    let source = PackageSource::Entry(&entries[0]);
    let tree = library.package_files(source)?;
    assert_eq!(tree[0].path, Path::new("SKILL.md"));
    assert!(tree.iter().any(|item| item.path == Path::new(".config")));
    assert!(
        tree.iter()
            .any(|item| item.path == Path::new("scripts/nested/notes.md"))
    );
    assert!(
        tree.iter()
            .any(|item| item.path == Path::new("alias-dir") && item.kind == PackageItemKind::Link)
    );
    assert!(
        !tree
            .iter()
            .any(|item| item.path.starts_with("alias-dir/check.sh"))
    );
    assert!(!library.read_package_file(source, script)?.editable);
    assert!(matches!(
        library
            .read_package_file(source, Path::new("manual.pdf"))?
            .contents,
        PackageContents::Bytes(_)
    ));

    assert_eq!(
        library
            .migrate(entries, Choice::KeepVersions, false)?
            .changed,
        1
    );
    let snapshot = library.snapshot()?;
    let variant = &group(&snapshot, "review").variants[0];
    let source = PackageSource::Variant(&variant.id);
    let file = library.read_package_file(source, script)?;
    assert!(file.editable);
    let PackageContents::Text(original) = file.contents else {
        panic!("expected script text")
    };
    let alias = library.read_package_file(source, Path::new("alias-script"))?;
    assert!(matches!(alias.contents, PackageContents::Text(_)));
    assert!(!alias.editable);

    let updated = "#!/bin/sh\necho after\n";
    library.save_package_file(&variant.id, script, original.revision, updated)?;
    assert_eq!(fs::read_to_string(pack.join(script))?, updated);
    assert_eq!(
        fs::metadata(pack.join(script))?.permissions().mode() & 0o777,
        0o751
    );
    assert_ne!(
        group(&library.snapshot()?, "review").variants[0].digest,
        variant.digest
    );
    assert_eq!(
        library.read_variant(&variant.id)?.text,
        description("review", "Review")
    );
    assert!(
        library
            .save_package_file(&variant.id, script, original.revision, "stale edit")
            .is_err()
    );
    assert_eq!(fs::read_to_string(pack.join(script))?, updated);
    Ok(())
}

#[test]
fn package_file_access_stays_inside_the_package_and_protects_primary_metadata() -> Result<()> {
    let fixture = Fixture::new()?;
    let pack = fixture.pack(".agents/skills", "review", "Review")?;
    let backing = Path::new("entry.md");
    fs::rename(pack.join("SKILL.md"), pack.join(backing))?;
    symlink(backing, pack.join("SKILL.md"))?;
    let mut library = fixture.open()?;
    let variant = library.install_from_directory(&pack)?;
    let source = PackageSource::Variant(&variant.id);
    let root = variant.document.parent().unwrap();
    let text = description("review", "Review");
    let revision = blake3::hash(text.as_bytes());
    assert!(
        library
            .save_package_file(
                &variant.id,
                backing,
                revision,
                &description("renamed", "Bad name")
            )
            .is_err()
    );
    library.save(&variant.id, revision, &description("review", "Updated"))?;
    assert!(variant.document.is_symlink());

    let outside = fixture.home.join("private.txt");
    fs::write(&outside, &text)?;
    symlink(&outside, root.join("outside"))?;
    symlink("missing", root.join("dangling"))?;
    fs::File::create(root.join("large.bin"))?.set_len(8 * 1024 * 1024 + 1)?;
    let tree = library.package_files(source)?;
    assert!(tree.iter().any(|item| item.path == Path::new("dangling")));
    assert!(matches!(
        library
            .read_package_file(source, Path::new("large.bin"))?
            .contents,
        PackageContents::TooLarge
    ));
    for bad in [
        Path::new("outside"),
        Path::new("dangling"),
        Path::new("../private.txt"),
        outside.as_path(),
    ] {
        assert!(library.read_package_file(source, bad).is_err(), "{bad:?}");
        assert!(library.open_package_file(source, bad).is_err(), "{bad:?}");
        assert!(
            library
                .save_package_file(&variant.id, bad, revision, "bad edit")
                .is_err(),
            "{bad:?}"
        );
    }
    assert_eq!(fs::read_to_string(outside)?, text);
    Ok(())
}

#[test]
fn single_file_installations_list_only_their_own_document() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.home.join(".pi/agent/skills");
    fs::create_dir_all(&root)?;
    let filename = Path::new("loose.md");
    fs::write(root.join(filename), description("loose", "Single file"))?;
    fs::write(root.join("other.md"), description("other", "Other file"))?;
    let library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let source = PackageSource::Entry(&group(&snapshot, "loose").entries[0]);
    let tree = library.package_files(source)?;
    assert_eq!(tree.len(), 1);
    assert_eq!(tree[0].path, filename);
    let file = library.read_package_file(source, filename)?;
    assert!(file.primary && !file.editable);
    assert!(matches!(file.contents, PackageContents::Text(_)));
    assert!(
        library
            .read_package_file(source, Path::new("other.md"))
            .is_err()
    );
    Ok(())
}

#[test]
fn reads_source_primary_through_a_sibling_alias_only_when_its_target_is_inside() -> Result<()> {
    let fixture = Fixture::new()?;
    let pack = fixture.pack(".agents/skills", "review", "Review")?;
    let document = pack.join("SKILL.md");
    fs::rename(&document, pack.join("entry.md"))?;
    symlink(&pack, pack.with_file_name("sibling"))?;
    symlink("../sibling/entry.md", &document)?;
    symlink("../sibling/entry.md", pack.join("other.md"))?;

    let library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let entry = group(&snapshot, "review")
        .entries
        .iter()
        .find(|entry| entry.source.path == pack)
        .unwrap();
    let source = PackageSource::Entry(entry);
    assert_eq!(
        library.read_entry(entry)?.text,
        description("review", "Review")
    );
    assert!(matches!(
        library
            .read_package_file(source, Path::new("SKILL.md"))?
            .contents,
        PackageContents::Text(_)
    ));
    assert!(
        library
            .read_package_file(source, Path::new("other.md"))
            .is_err()
    );

    let outside = pack.with_file_name("external.md");
    fs::write(&outside, description("review", "Outside"))?;
    fs::remove_file(&document)?;
    symlink(outside, &document)?;
    assert!(library.read_entry(entry).is_err());
    Ok(())
}

#[test]
fn opened_attachment_keeps_the_validated_file_when_its_path_is_replaced() -> Result<()> {
    let fixture = Fixture::new()?;
    let pack = fixture.pack(".agents/skills", "review", "Review")?;
    let attachment = Path::new("manual.pdf");
    fs::write(pack.join(attachment), b"%PDF-1.7\n")?;
    let library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let source = PackageSource::Entry(&group(&snapshot, "review").entries[0]);
    let mut opened = library.open_package_file(source, attachment)?;

    let outside = fixture.home.join("other.pdf");
    fs::write(&outside, b"Other contents")?;
    fs::remove_file(pack.join(attachment))?;
    symlink(outside, pack.join(attachment))?;
    let mut contents = Vec::new();
    opened.read_to_end(&mut contents)?;
    assert_eq!(contents, b"%PDF-1.7\n");
    assert!(library.open_package_file(source, attachment).is_err());
    Ok(())
}

/// Returns the named group, panicking when a test expectation is missing.
fn group<'a>(snapshot: &'a Snapshot, name: &str) -> &'a SkillGroup {
    snapshot
        .groups
        .iter()
        .find(|group| group.name == name)
        .unwrap()
}

/// First run migrates only initial skills; later scans offer new ones.
#[test]
fn later_scans_find_and_migrate_new_skills_after_first_run() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut library = fixture.open()?;
    let shared = fixture.pack(".agents/skills", "initial", "Initial")?;
    let initial = library.snapshot()?;
    assert_eq!(initial.pending_migration_count(), 1);
    assert_eq!(
        library
            .migrate(&initial.suggested_migrations(), Choice::KeepVersions, true)?
            .changed,
        1
    );
    assert!(shared.is_symlink());

    let custom_root = fixture.home.join("custom");
    fs::create_dir(&custom_root)?;
    library.add_root("My Agent", &custom_root)?;
    assert_eq!(library.snapshot()?.pending_migration_count(), 0);
    let new = [
        fixture.pack(".codex/skills", "from-codex", "New tool directory")?,
        fixture.pack(".agents/skills", "from-shared", "New shared skill")?,
        fixture.pack("custom", "from-custom", "New custom skill")?,
    ];
    let conflict = fixture.pack(".claude/skills", "initial", "Another version")?;
    let snapshot = library.snapshot()?;
    assert!(!snapshot.first_run);
    assert_eq!(snapshot.pending_migration_count(), 4);
    assert!(group(&snapshot, "initial").conflict());
    let entries = snapshot.suggested_migrations();
    assert_eq!(entries.len(), new.len());
    assert_eq!(
        library
            .migrate(&entries, Choice::KeepVersions, false)?
            .changed,
        new.len()
    );
    assert!(new.iter().all(|path| path.is_symlink()));
    assert!(!conflict.is_symlink());
    assert_eq!(library.snapshot()?.pending_migration_count(), 1);
    Ok(())
}

/// Progress reports failed preparation in both phases and never reports a
/// link that was not created.
#[test]
fn migration_progress_counts_failed_preparation_and_successful_links() -> Result<()> {
    use MigrationProgress::{Applying, Preparing};

    let fixture = Fixture::new()?;
    let missing = fixture.pack(".codex/skills", "missing", "Removed before migration")?;
    let ready = fixture.pack(".codex/skills", "ready", "Ready to migrate")?;
    let mut library = fixture.open()?;
    let selections = library.snapshot()?.suggested_migrations();
    fs::remove_dir_all(&missing)?;

    let mut events = Vec::new();
    let report =
        library.migrate_with_progress(&selections, Choice::KeepVersions, true, |event| {
            events.push((event, ready.is_symlink()));
        })?;
    assert_eq!(report.changed, 1);
    assert_eq!(report.notes[0].path, missing);
    assert_eq!(
        events,
        [
            (
                Preparing {
                    processed: 0,
                    total: 2
                },
                false
            ),
            (
                Preparing {
                    processed: 1,
                    total: 2
                },
                false
            ),
            (
                Preparing {
                    processed: 2,
                    total: 2
                },
                false
            ),
            (
                Applying {
                    processed: 1,
                    total: 2
                },
                false
            ),
            (
                Applying {
                    processed: 2,
                    total: 2
                },
                true
            ),
        ]
    );

    let mut events = Vec::new();
    let error = library.migrate_with_progress(
        &selections,
        Choice::UseVariant("unknown".into()),
        false,
        |event| {
            events.push(event);
        },
    );
    assert!(error.is_err());
    assert_eq!(
        events,
        [Preparing {
            processed: 0,
            total: 2
        }]
    );
    assert!(ready.is_symlink());
    Ok(())
}

/// Skipping first run does not hide skills found before or after it.
#[test]
fn skipping_first_run_leaves_existing_and_later_skills_eligible() -> Result<()> {
    let fixture = Fixture::new()?;
    let earlier = fixture.pack(".agents/skills", "earlier", "Found during setup")?;
    let library = fixture.open()?;
    assert!(library.snapshot()?.first_run);
    library.finish_first_run()?;
    drop(library);

    let later = fixture.pack(".claude/skills", "later", "Found after setup")?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    assert!(!snapshot.first_run);
    assert_eq!(snapshot.pending_migration_count(), 2);
    let report = library.migrate(
        &snapshot.suggested_migrations(),
        Choice::KeepVersions,
        false,
    )?;
    assert!(report.notes.is_empty(), "{:?}", report.notes);
    assert!(earlier.is_symlink() && later.is_symlink());
    Ok(())
}

/// Deleting one version removes only its managed links and keeps history.
#[test]
fn deletes_one_version_and_its_links_without_losing_migration_history() -> Result<()> {
    let fixture = Fixture::new()?;
    let original = fixture.pack(".agents/skills", "review", "Original")?;
    let second = fixture.pack(".cursor/skills", "review", "Original")?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    assert_eq!(
        library
            .migrate(&snapshot.suggested_migrations(), Choice::KeepVersions, true)?
            .changed,
        2
    );
    let snapshot = library.snapshot()?;
    let deleted = group(&snapshot, "review").variants[0].clone();
    let external = fixture.pack(".claude/skills", "review", "External")?;
    let snapshot = library.snapshot()?;
    let retained = library.import(
        group(&snapshot, "review")
            .entries
            .iter()
            .find(|entry| entry.source.path == external)
            .unwrap(),
    )?;
    let plan = library.plan_delete(DeleteTarget::Variant(deleted.id.clone()))?;
    assert_eq!(plan.links.len(), 2);
    let report = library.apply_delete(plan)?;
    assert!(report.notes.is_empty(), "{:?}", report.notes);
    assert_eq!(report.changed, 3);
    assert!(fs::symlink_metadata(&original).is_err());
    assert!(fs::symlink_metadata(&second).is_err());
    assert!(!deleted.document.exists());
    assert!(retained.document.is_file());
    assert!(external.join("SKILL.md").is_file());
    assert!(library.read_variant(&deleted.id).is_err());

    drop(library);
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    assert_eq!(group(&snapshot, "review").variants.len(), 1);
    assert_eq!(snapshot.history.len(), 2);
    let record = snapshot
        .history
        .iter()
        .find(|record| record.path == original)
        .unwrap();
    library.restore(&record.id)?;
    assert!(!original.is_symlink());
    assert_eq!(
        fs::read_to_string(original.join("SKILL.md"))?,
        description("review", "Original")
    );
    Ok(())
}

/// A selected link is deleted without touching its target or sibling files.
#[test]
fn deletes_only_the_selected_external_entry() -> Result<()> {
    let fixture = Fixture::new()?;
    let pack = fixture.pack(".agents/skills", "review", "Review")?;
    let pi = fixture.home.join(".pi/agent/skills");
    fs::create_dir_all(&pi)?;
    let file = pi.join("loose.md");
    fs::write(&file, description("loose", "Loose"))?;
    let link = pi.join("review");
    symlink(&pack, &link)?;
    symlink(&file, pack.join("external-support.md"))?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let entry = group(&snapshot, "review")
        .entries
        .iter()
        .find(|entry| entry.source.path == pack)
        .unwrap();
    assert!(!entry.adoptable() && entry.deletable());
    assert!(
        library
            .plan_delete(DeleteTarget::Source(pack.clone()))
            .is_err()
    );

    let plan = library.plan_delete(DeleteTarget::Source(link.clone()))?;
    assert!(plan.is_link());
    assert!(library.apply_delete(plan)?.notes.is_empty());
    assert!(fs::symlink_metadata(&link).is_err());
    assert!(pack.join("SKILL.md").is_file());
    assert!(file.is_file());

    for path in [&pack, &file] {
        let plan = library.plan_delete(DeleteTarget::Source(path.to_owned()))?;
        assert!(!plan.is_link());
        let report = library.apply_delete(plan)?;
        assert!(!report.has_notices(), "{report:?}");
        assert_eq!(report.changed, 1);
        assert!(!path.exists());
    }
    assert!(pi.is_dir());
    Ok(())
}

/// A path visible through overlapping roots reports every reader.
#[test]
fn source_delete_preview_includes_all_readers_of_an_overlapping_path() -> Result<()> {
    let fixture = Fixture::new()?;
    let path = fixture.pack(".agents/skills/team/skills", "review", "Review")?;
    let mut environment = Environment::under(fixture.home.clone(), None);
    environment.claude = fixture.home.join(".agents/skills/team");
    let library = Library::open(environment)?;
    let snapshot = library.snapshot()?;
    let entries = &group(&snapshot, "review").entries;
    assert_eq!(entries.len(), 2);
    let mut expected: Vec<_> = entries
        .iter()
        .flat_map(|entry| entry.source.readers.iter().cloned())
        .collect();
    expected.sort();
    expected.dedup();
    assert!(expected.iter().any(|reader| reader == "Claude Code"));
    assert!(expected.iter().any(|reader| reader == "Codex"));
    let mut readers = library
        .plan_delete(DeleteTarget::Source(path))?
        .location
        .readers;
    readers.sort();
    assert_eq!(readers, expected);
    Ok(())
}

/// A FIFO blocks deletion but not reading or editing the document.
#[test]
fn fifo_blocks_source_deletion_without_hiding_its_document_revision() -> Result<()> {
    use rustix::fs::{CWD, Mode, mkfifoat};

    let fixture = Fixture::new()?;
    let path = fixture.pack(".agents/skills", "review", "Original")?;
    mkfifoat(CWD, path.join("pipe"), Mode::RUSR | Mode::WUSR)?;
    let library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let entry = &group(&snapshot, "review").entries[0];
    assert!(!entry.deletable());
    let message = entry
        .deletion_issue
        .as_ref()
        .unwrap()
        .get(Language::English);
    assert!(message.contains("Unsupported file type") && message.contains("pipe"));
    assert!(
        library
            .plan_delete(DeleteTarget::Source(path.clone()))
            .is_err()
    );
    let original = library.read_entry(entry)?.revision;
    assert_eq!(entry.source.document_revision, Some(original));

    fs::write(path.join("SKILL.md"), description("review", "Edited"))?;
    let snapshot = library.snapshot()?;
    let entry = &group(&snapshot, "review").entries[0];
    assert_eq!(entry.digest, None);
    let edited = library.read_entry(entry)?.revision;
    assert_ne!(edited, original);
    assert_eq!(entry.source.document_revision, Some(edited));
    Ok(())
}

/// A committed deletion with failed cleanup reports the staging path and is
/// completed by the next snapshot.
#[test]
fn committed_deletion_reports_pending_staging_until_recovery() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.pack(".agents/skills", "review", "Review")?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let variant = library.import(&group(&snapshot, "review").entries[0])?;
    let plan = library.plan_delete(DeleteTarget::Variant(variant.id.clone()))?;
    let db = rusqlite::Connection::open(library.data_dir().join("library.sqlite3"))?;
    db.execute_batch(
        "CREATE TRIGGER interrupt_cleanup BEFORE INSERT ON staging_cleanup
         BEGIN SELECT RAISE(ABORT, 'test cleanup interruption'); END;",
    )?;

    let report = library.apply_delete(plan)?;
    assert_eq!(report.changed, 1);
    assert!(report.notes.is_empty());
    assert_eq!(report.pending_cleanup.len(), 1);
    let staging = &report.pending_cleanup[0].path;
    assert!(staging.join("review/SKILL.md").is_file());
    assert!(!variant.document.exists());
    assert!(library.read_variant(&variant.id).is_err());
    assert!(!library.snapshot()?.scan.diagnostics.is_empty());

    db.execute_batch("DROP TRIGGER interrupt_cleanup")?;
    let snapshot = library.snapshot()?;
    assert!(snapshot.scan.diagnostics.is_empty());
    assert!(group(&snapshot, "review").variants.is_empty());
    assert!(!staging.exists());
    Ok(())
}

/// A deletion plan is rejected after content, link, or identity changes.
#[test]
fn deletion_rechecks_contents_links_and_path_identity() -> Result<()> {
    let fixture = Fixture::new()?;
    let path = fixture.pack(".agents/skills", "review", "Initial")?;
    let mut library = fixture.open()?;
    let target = DeleteTarget::Source(path.clone());
    let plan = library.plan_delete(target.clone())?;
    fs::write(path.join("SKILL.md"), description("review", "Edited"))?;
    assert!(library.apply_delete(plan).is_err());
    let plan = library.plan_delete(target.clone())?;
    let moved = path.with_file_name(".moved");
    fs::rename(&path, &moved)?;
    fixture.pack(".agents/skills", "review", "Edited")?;
    assert!(library.apply_delete(plan).is_err());
    assert!(moved.join("SKILL.md").is_file());

    let entries = library.snapshot()?.suggested_migrations();
    assert_eq!(
        library
            .migrate(&entries, Choice::KeepVersions, true)?
            .changed,
        1
    );
    let snapshot = library.snapshot()?;
    let variant = &group(&snapshot, "review").variants[0];
    let target = DeleteTarget::Variant(variant.id.clone());
    let plan = library.plan_delete(target.clone())?;
    let alias = fixture.home.join(".cursor/skills/review");
    fs::create_dir_all(alias.parent().unwrap())?;
    let intermediate = fixture.home.join("intermediate");
    symlink(&path, &intermediate)?;
    symlink(&intermediate, &alias)?;
    assert!(library.apply_delete(plan).is_err());
    assert!(path.is_symlink());
    assert!(variant.document.is_file());

    fs::remove_file(&alias)?;
    let plan = library.plan_delete(target.clone())?;
    fs::remove_file(&path)?;
    fixture.pack(".agents/skills", "review", "Replacement")?;
    assert!(library.apply_delete(plan).is_err());
    let fresh = library.plan_delete(target)?;
    assert!(fresh.links.is_empty());
    assert!(library.apply_delete(fresh)?.notes.is_empty());
    assert_eq!(
        fs::read_to_string(path.join("SKILL.md"))?,
        description("review", "Replacement")
    );
    Ok(())
}

/// A failed link cleanup leaves the version readable and retries safely.
#[test]
fn interrupted_link_cleanup_preserves_the_version_and_can_be_retried() -> Result<()> {
    let fixture = Fixture::new()?;
    let first = fixture.pack(".agents/skills", "review", "Review")?;
    let second = fixture.pack(".cursor/skills", "review", "Review")?;
    let mut library = fixture.open()?;
    let entries = library.snapshot()?.suggested_migrations();
    assert_eq!(
        library
            .migrate(&entries, Choice::KeepVersions, true)?
            .changed,
        2
    );
    let snapshot = library.snapshot()?;
    let variant = &group(&snapshot, "review").variants[0];
    let target = DeleteTarget::Variant(variant.id.clone());
    let db = rusqlite::Connection::open(library.data_dir().join("library.sqlite3"))?;
    db.execute_batch(
        "CREATE TRIGGER reject_cursor_delete BEFORE DELETE ON deployments
        WHEN CAST(OLD.path AS TEXT) LIKE '%/.cursor/skills/review'
        BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
    )?;

    let plan = library.plan_delete(target.clone())?;
    let report = library.apply_delete(plan)?;
    assert_eq!(report.changed, 1);
    assert!(report.notes.iter().any(|note| note.path == second));
    assert!(!first.is_symlink());
    assert!(second.is_symlink());
    assert!(variant.document.is_file());
    assert!(library.read_variant(&variant.id).is_ok());

    db.execute_batch("DROP TRIGGER reject_cursor_delete;")?;
    let plan = library.plan_delete(target)?;
    assert_eq!(plan.links.len(), 1);
    let report = library.apply_delete(plan)?;
    assert!(report.notes.is_empty(), "{:?}", report.notes);
    assert!(!second.is_symlink());
    assert!(!variant.document.exists());
    Ok(())
}

/// Aliases migrate before the entries they resolve through, so their visible
/// content does not change mid-batch.
#[test]
fn migrates_aliases_before_redirecting_their_referents() -> Result<()> {
    let fixture = Fixture::new()?;
    let original = fixture.pack(".agents/skills", "review", "Original")?;
    let alternate = fixture.pack(".claude/skills", "review", "Alternate")?;
    let middle_dir = fixture.home.join(".pi/agent/skills");
    let tip_dir = fixture.home.join("custom");
    fs::create_dir_all(&middle_dir)?;
    fs::create_dir(&tip_dir)?;
    let middle = middle_dir.join("review");
    let tip = tip_dir.join("review");
    symlink(&original, &middle)?;
    symlink("../.pi/agent/skills/review", &tip)?;
    let mut library = fixture.open()?;
    library.add_root("Custom", &tip_dir)?;
    let snapshot = library.snapshot()?;
    let source = |path: &Path| {
        group(&snapshot, "review")
            .entries
            .iter()
            .find(|entry| entry.source.path == path)
            .unwrap()
            .clone()
    };
    let variant = library.import(&source(&alternate))?;
    let report = library.migrate(
        &[source(&middle), source(&tip), source(&original)],
        Choice::UseVariant(variant.id),
        false,
    )?;
    assert_eq!(report.changed, 3, "{:?}", report.notes);
    assert!(fs::read_to_string(tip.join("SKILL.md"))?.contains("Alternate"));

    let tip_migration = library
        .snapshot()?
        .history
        .into_iter()
        .find(|record| record.path == tip)
        .unwrap();
    fs::remove_file(&middle)?;
    symlink(&tip, &middle)?;
    assert!(library.restore(&tip_migration.id).is_err());
    assert!(fs::read_to_string(tip.join("SKILL.md"))?.contains("Alternate"));
    Ok(())
}

/// A failed alias keeps its referent untouched while unrelated entries still
/// migrate.
#[test]
fn failed_alias_preserves_its_referent_and_independent_entries_migrate() -> Result<()> {
    let fixture = Fixture::new()?;
    let original = fixture.pack(".agents/skills", "review", "Original")?;
    let alternate = fixture.pack(".claude/skills", "review", "Alternate")?;
    let independent = fixture.pack(".cursor/skills", "review", "Independent")?;
    let alias_dir = fixture.home.join(".pi/agent/skills");
    fs::create_dir_all(&alias_dir)?;
    let alias = alias_dir.join("review");
    symlink(&original, &alias)?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let entries = &group(&snapshot, "review").entries;
    let variant = library.import(entries.iter().find(|e| e.source.path == alternate).unwrap())?;
    let db = rusqlite::Connection::open(library.data_dir().join("library.sqlite3"))?;
    db.execute_batch(
        "CREATE TRIGGER reject_alias BEFORE INSERT ON migrations
         WHEN CAST(NEW.path AS TEXT) LIKE '%/.pi/agent/skills/review'
         BEGIN SELECT RAISE(ABORT, 'test alias failure'); END;",
    )?;
    let selected: Vec<_> = entries
        .iter()
        .filter(|e| e.source.path != alternate)
        .cloned()
        .collect();
    let report = library.migrate(&selected, Choice::UseVariant(variant.id), false)?;
    assert_eq!(report.changed, 1, "{:?}", report.notes);
    assert!(!original.is_symlink());
    assert!(fs::read_to_string(alias.join("SKILL.md"))?.contains("Original"));
    assert!(fs::read_to_string(independent.join("SKILL.md"))?.contains("Alternate"));
    assert!(report.notes.iter().any(|note| note.path == original));
    Ok(())
}

/// An unselected alias blocks a referent migration that would change it.
#[test]
fn unchecked_alias_keeps_its_version_when_a_referent_is_selected() -> Result<()> {
    let fixture = Fixture::new()?;
    let original = fixture.pack(".agents/skills", "review", "Original")?;
    let alternate = fixture.pack(".claude/skills", "review", "Alternate")?;
    let alias_dir = fixture.home.join(".pi/agent/skills");
    fs::create_dir_all(&alias_dir)?;
    let alias = alias_dir.join("review");
    symlink(&original, &alias)?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let entries = &group(&snapshot, "review").entries;
    let variant = library.import(entries.iter().find(|e| e.source.path == alternate).unwrap())?;
    let original_entry = entries.iter().find(|e| e.source.path == original).unwrap();
    let report = library.migrate(
        std::slice::from_ref(original_entry),
        Choice::UseVariant(variant.id),
        false,
    )?;
    assert_eq!(report.changed, 0);
    assert!(!original.is_symlink());
    assert!(
        report.notes[0]
            .message
            .get(Language::English)
            .contains(alias.to_str().unwrap())
    );
    assert!(fs::read_to_string(alias.join("SKILL.md"))?.contains("Original"));
    Ok(())
}

/// Alias resolution is checked even when the package digest did not change.
#[test]
fn failed_alias_checks_resolution_even_with_unchanged_package_content() -> Result<()> {
    let fixture = Fixture::new()?;
    let bridge = fixture.pack(".agents/skills", "bridge", "Bridge")?;
    let original = fixture.pack(".agents/skills", "review", "Original")?;
    let alias_dir = fixture.home.join(".pi/agent/skills");
    fs::create_dir_all(&alias_dir)?;
    let alias = alias_dir.join("review");
    symlink(bridge.join("../review"), &alias)?;
    let direct_dir = fixture.home.join("custom");
    fs::create_dir(&direct_dir)?;
    let direct = direct_dir.join("review");
    symlink(&original, &direct)?;
    let mut library = fixture.open()?;
    library.add_root("Custom", &direct_dir)?;
    let db = rusqlite::Connection::open(library.data_dir().join("library.sqlite3"))?;
    db.execute_batch(
        "CREATE TRIGGER reject_alias BEFORE INSERT ON migrations
         WHEN CAST(NEW.path AS TEXT) LIKE '%/.pi/agent/skills/review'
         BEGIN SELECT RAISE(ABORT, 'test alias failure'); END;",
    )?;
    let snapshot = library.snapshot()?;
    let selections: Vec<_> = snapshot
        .suggested_migrations()
        .into_iter()
        .filter(|entry| entry.source.path != direct)
        .collect();
    assert_eq!(selections.len(), 3);
    let report = library.migrate(&selections, Choice::KeepVersions, false)?;
    assert_eq!(report.changed, 1, "{:?}", report.notes);
    assert!(!bridge.is_symlink());
    assert!(original.is_symlink());
    for path in [alias, direct] {
        assert!(fs::read_to_string(path.join("SKILL.md"))?.contains("Original"));
    }
    assert!(report.notes.iter().any(|note| note.path == bridge));
    Ok(())
}

/// A committed migration is recoverable even after its skills root was
/// removed.
#[test]
fn restores_backup_after_an_interrupted_commit_and_removed_skills_root() -> Result<()> {
    let fixture = Fixture::new()?;
    let original = fixture.pack(".claude/skills", "review", "Original")?;
    let mut library = fixture.open()?;
    let db = rusqlite::Connection::open(library.data_dir().join("library.sqlite3"))?;
    db.execute_batch(
        "CREATE TRIGGER interrupt_cleanup BEFORE DELETE ON journal
         BEGIN SELECT RAISE(ABORT, 'test cleanup interruption'); END;",
    )?;
    let entries = library.snapshot()?.suggested_migrations();
    assert_eq!(
        library
            .migrate(&entries, Choice::KeepVersions, false)?
            .changed,
        1
    );
    let record = library.snapshot()?.history.pop().unwrap();
    let skills = original.parent().unwrap();
    fs::remove_dir_all(skills)?;
    db.execute_batch("DROP TRIGGER interrupt_cleanup")?;
    drop(library);

    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    assert!(
        snapshot.scan.diagnostics.is_empty(),
        "{:?}",
        snapshot.scan.diagnostics
    );
    library.restore(&record.id)?;
    assert_eq!(
        fs::read_to_string(original.join("SKILL.md"))?,
        description("review", "Original")
    );
    Ok(())
}

/// Package-local symlinks survive migration and restore, and restore recreates
/// a removed root directory.
#[test]
fn migration_and_restore_preserve_local_links_and_recreate_the_root() -> Result<()> {
    let fixture = Fixture::new()?;
    let original = fixture.pack(".claude/skills", "review", "Original")?;
    fs::write(original.join("asset"), "asset contents")?;
    symlink("asset", original.join("helper"))?;
    symlink("../review/asset", original.join("helper-relative"))?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let report = library.migrate(
        &group(&snapshot, "review").entries,
        Choice::KeepVersions,
        false,
    )?;
    assert_eq!(report.changed, 1, "{:?}", report.notes);
    let migration = library.snapshot()?.history.pop().unwrap();
    assert_eq!(
        fs::read_to_string(original.join("helper-relative"))?,
        "asset contents"
    );
    fs::remove_file(&original)?;
    fs::remove_dir(original.parent().unwrap())?;
    library.restore(&migration.id)?;
    assert!(!original.is_symlink());
    assert_eq!(fs::read_link(original.join("helper"))?, Path::new("asset"));
    assert_eq!(
        fs::read_link(original.join("helper-relative"))?,
        Path::new("../review/asset")
    );
    assert_eq!(
        fs::read_to_string(original.join("helper-relative"))?,
        "asset contents"
    );
    Ok(())
}

/// A link that leaves the package and re-enters it is still rejected.
#[test]
fn rejects_a_package_link_that_passes_through_another_directory() -> Result<()> {
    let fixture = Fixture::new()?;
    let original = fixture.pack(".agents/skills", "review", "Original")?;
    fs::write(original.join("asset"), "asset contents")?;
    let outside = original.with_file_name("outside");
    fs::create_dir(&outside)?;
    symlink(&original, outside.join("return"))?;
    let link = original.join("helper");
    symlink("../outside/return/asset", &link)?;
    assert_eq!(link.canonicalize()?, original.join("asset"));
    let snapshot = fixture.open()?.snapshot()?;
    assert!(!group(&snapshot, "review").entries[0].adoptable());
    Ok(())
}

/// An external copy appearing after preview fails the apply and does not
/// create a missing tool root.
#[test]
fn apply_rechecks_for_an_external_copy_without_creating_the_missing_root() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.pack(".claude/skills", "review", "Original")?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let variant = library.import(&group(&snapshot, "review").entries[0])?;
    let plan = library
        .snapshot()?
        .plan_links("review", &variant.id, &["Pi".into()], true);
    assert_eq!(plan.changes.len(), 1);
    let external = fixture.pack(".agents/skills", "review", "External")?;
    let report = library.apply_links(plan)?;
    assert_eq!(report.changed, 0);
    assert_eq!(report.notes.len(), 1);
    assert!(
        report.notes[0]
            .message
            .get(Language::English)
            .contains("external skill")
    );
    assert!(!fixture.home.join(".pi").exists());
    assert!(external.is_dir());
    Ok(())
}

/// A reader added after preview invalidates the planned reader set.
#[test]
fn apply_rejects_readers_added_after_preview() -> Result<()> {
    let fixture = Fixture::new()?;
    let source = fixture.pack("imports", "review", "Library version")?;
    let shared = fixture.home.join(".agents/skills");
    fs::create_dir_all(&shared)?;
    let mut library = fixture.open()?;
    library.add_root("Import", source.parent().unwrap())?;
    let snapshot = library.snapshot()?;
    let variant = library.import(&group(&snapshot, "review").entries[0])?;
    let plan = library
        .snapshot()?
        .plan_links("review", &variant.id, &["Codex".into()], true);
    let destination = shared.join("review");
    assert_eq!(plan.changes[0].path, destination);
    library.add_root("New reader", &shared)?;

    let report = library.apply_links(plan)?;
    assert_eq!(report.changed, 0);
    assert!(
        report.notes[0]
            .message
            .get(Language::English)
            .contains("changed after the preview")
    );
    assert!(fs::symlink_metadata(&destination).is_err());
    let fresh = library
        .snapshot()?
        .plan_links("review", &variant.id, &["Codex".into()], true);
    assert!(
        fresh.changes[0]
            .readers
            .iter()
            .any(|reader| reader == "New reader")
    );
    assert_eq!(library.apply_links(fresh)?.changed, 1);
    assert!(destination.is_symlink());
    assert!(source.is_dir());
    Ok(())
}

/// A library version edited after preview is not linked under the old digest.
#[test]
fn apply_rejects_a_variant_edited_after_preview() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.pack(".claude/skills", "review", "Original")?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let variant = library.import(&group(&snapshot, "review").entries[0])?;
    let plan = library
        .snapshot()?
        .plan_links("review", &variant.id, &["Pi".into()], true);
    assert_eq!(plan.changes.len(), 1);
    fs::write(
        &variant.document,
        "---\nname: review\ndescription: Edited\n---\nEdited\n",
    )?;
    let report = library.apply_links(plan)?;
    assert_eq!(report.changed, 0);
    assert!(
        report.notes[0]
            .message
            .get(Language::English)
            .contains("changed after the preview")
    );
    assert!(!fixture.home.join(".pi/agent/skills/review").exists());
    Ok(())
}

/// A chosen migration replacement edited after preview is rejected before the
/// selected source is changed.
#[test]
fn migration_rejects_a_chosen_variant_edited_after_preview() -> Result<()> {
    let fixture = Fixture::new()?;
    let source = fixture.pack(".claude/skills", "review", "Source")?;
    let target = fixture.pack(".codex/skills", "review", "Target")?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let chosen = library.import(
        &group(&snapshot, "review")
            .entries
            .iter()
            .find(|entry| entry.source.path == source)
            .expect("source entry"),
    )?;
    let expected = chosen.digest.expect("readable chosen package");
    fs::write(
        &chosen.document,
        "---\nname: review\ndescription: Edited\n---\nEdited\n",
    )?;
    let snapshot = library.snapshot()?;
    let target_entry = group(&snapshot, "review")
        .entries
        .iter()
        .find(|entry| entry.source.path == target)
        .expect("target entry")
        .clone();
    assert!(
        library
            .migrate_checked(
                std::slice::from_ref(&target_entry),
                Choice::UseVariant(chosen.id),
                false,
                Some(expected),
            )
            .is_err()
    );
    assert!(!target.is_symlink());
    assert!(target.join("SKILL.md").is_file());
    Ok(())
}

/// Tool-specific link changes cover every version and recheck readers that
/// depend on the changed path.
#[test]
fn tool_link_changes_cover_versions_and_recheck_affected_tools() -> Result<()> {
    let fixture = Fixture::new()?;
    let first = fixture.pack(".cursor/skills", "review", "First version")?;
    let second = fixture.pack("cursor-extra", "review", "Second version")?;
    let other = fixture.pack(".pi/agent/skills", "review", "Other tool")?;
    let mut library = fixture.open()?;
    library.add_root("Cursor", second.parent().unwrap())?;
    let snapshot = library.snapshot()?;
    let entries = &group(&snapshot, "review").entries;
    assert_eq!(
        library
            .migrate(entries, Choice::KeepVersions, false)?
            .changed,
        3
    );

    let plan = library.snapshot()?.plan_tool_disable("review", "Cursor");
    assert_eq!(plan.changes.len(), 2);
    assert!(
        plan.changes
            .iter()
            .all(|change| change.readers == ["Cursor"])
    );
    let alias_dir = fixture.home.join(".claude/skills");
    fs::create_dir_all(&alias_dir)?;
    let alias = alias_dir.join("review");
    symlink(&first, &alias)?;

    let report = library.apply_links(plan)?;
    assert_eq!(report.changed, 1);
    assert_eq!(report.notes[0].path, first);
    assert!(alias.exists());
    assert!(first.is_symlink());
    assert!(fs::symlink_metadata(second).is_err());
    assert!(other.is_symlink());

    let snapshot = library.snapshot()?;
    let plan = snapshot.plan_tool_disable("review", "Cursor");
    assert_eq!(plan.changes.len(), 1);
    assert!(
        plan.changes[0]
            .readers
            .iter()
            .any(|reader| reader == "Claude Code")
    );
    assert_eq!(library.apply_links(plan)?.changed, 1);
    assert!(alias.is_symlink());
    assert!(!alias.exists());
    assert!(other.is_symlink());
    let snapshot = library.snapshot()?;
    let versions = &group(&snapshot, "review").variants;
    assert_eq!(versions.len(), 3);
    let original = versions
        .iter()
        .find(|version| version.origin == first)
        .unwrap();
    let plan = snapshot.plan_links("review", &original.id, &["Cursor".into()], true);
    assert_eq!(plan.changes.len(), 1);
    assert!(
        plan.changes[0]
            .readers
            .iter()
            .any(|reader| reader == "Claude Code")
    );
    assert_eq!(library.apply_links(plan)?.changed, 1);
    assert!(alias.exists());
    Ok(())
}

/// Bulk enable and disable plan all selected skills across detected tools,
/// leaving unrelated skills untouched.
#[test]
fn bulk_links_apply_to_selected_skills_across_detected_tools() -> Result<()> {
    let fixture = Fixture::new()?;
    let existing = fixture.pack(".cursor/skills", "alpha", "Already enabled in Cursor")?;
    let disabled = fixture.pack(".cursor/skills", "beta", "Enable in every tool")?;
    let cursor_review = fixture.pack(".cursor/skills", "review", "Cursor version")?;
    let pi_review = fixture.pack(".pi/agent/skills", "review", "Pi version")?;
    let unrelated = fixture.pack(".pi/agent/skills", "unrelated", "Leave enabled")?;
    let external = fixture.pack(".claude/skills", "external", "External copy")?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let entries: Vec<_> = ["alpha", "beta", "review", "unrelated"]
        .into_iter()
        .flat_map(|name| &group(&snapshot, name).entries)
        .cloned()
        .collect();
    assert_eq!(
        library
            .migrate(&entries, Choice::KeepVersions, false)?
            .changed,
        5
    );
    let snapshot = library.snapshot()?;
    assert_eq!(
        library
            .apply_links(snapshot.plan_tool_disable("beta", "Cursor"))?
            .changed,
        1
    );
    let existing_target = fs::read_link(&existing)?;

    let selected = ["alpha", "beta", "review", "external"]
        .map(str::to_owned)
        .into();
    let snapshot = library.snapshot()?;
    let targets = snapshot.present_targets();
    assert_eq!(targets, ["Claude Code", "Cursor", "Pi"]);
    let enable = snapshot.plan_bulk_links(&selected, &targets, true);
    assert_eq!(enable.changes.len(), 5, "{enable:?}");
    assert!(
        enable
            .changes
            .iter()
            .all(|change| change.enabling() && !change.replacing())
    );
    assert!(enable.changes.iter().all(|change| change.path != existing));
    assert!(enable.notes.iter().any(|note| {
        let message = note.message.get(Language::English);
        message.contains("review") && message.contains("Multiple library versions")
    }));
    assert!(enable.notes.iter().any(|note| note.path == external));
    assert_eq!(library.apply_links(enable)?.changed, 5);
    assert_eq!(fs::read_link(&existing)?, existing_target);
    assert!(disabled.is_symlink());
    assert!(!fixture.home.join(".claude/skills/review").exists());

    let snapshot = library.snapshot()?;
    let disable = snapshot.plan_bulk_links(&selected, &targets, false);
    assert_eq!(disable.changes.len(), 8, "{disable:?}");
    assert!(
        disable
            .changes
            .iter()
            .any(|change| change.path == cursor_review)
    );
    assert!(
        disable
            .changes
            .iter()
            .any(|change| change.path == pi_review)
    );
    assert!(
        disable
            .notes
            .iter()
            .any(|note| note.message.get(Language::English).contains("external"))
    );
    assert_eq!(library.apply_links(disable)?.changed, 8);
    assert!(
        !existing.exists() && !disabled.exists() && !cursor_review.exists() && !pi_review.exists()
    );
    assert!(unrelated.is_symlink());
    assert!(external.is_dir() && !external.is_symlink());
    let snapshot = library.snapshot()?;
    assert_eq!(group(&snapshot, "review").variants.len(), 2);
    assert_eq!(group(&snapshot, "alpha").variants.len(), 1);
    Ok(())
}

/// Bulk disable previews shared-folder readers and rejects a destination that
/// changed after preview.
#[test]
fn bulk_tool_disable_previews_shared_readers_and_keeps_stale_positions_safe() -> Result<()> {
    let fixture = Fixture::new()?;
    let shared = fixture.pack(".agents/skills", "shared", "Shared skill")?;
    let cursor = fixture.pack(".cursor/skills", "local", "Cursor copy")?;
    let pi = fixture.pack(".pi/agent/skills", "local", "Pi copy")?;
    let mut library = fixture.open()?;
    let entries = library
        .snapshot()?
        .groups
        .into_iter()
        .flat_map(|group| group.entries)
        .collect::<Vec<_>>();
    assert_eq!(
        library
            .migrate(&entries, Choice::KeepVersions, false)?
            .changed,
        3
    );
    let alias = fixture.home.join(".claude/skills/shared");
    fs::create_dir_all(alias.parent().unwrap())?;
    symlink(&shared, &alias)?;

    let selected = ["shared".to_owned(), "local".to_owned()].into();
    let snapshot = library.snapshot()?;
    let plan = snapshot.plan_bulk_links(&selected, &["Cursor".into()], false);
    assert_eq!(plan.changes.len(), 2, "{plan:?}");
    let shared_change = plan
        .changes
        .iter()
        .find(|change| change.path == shared)
        .unwrap();
    assert_eq!(shared_change.skill_name, "shared");
    assert!(shared_change.readers.contains(&"Cursor".into()));
    assert!(shared_change.readers.contains(&"Claude Code".into()));
    assert!(!plan.changes.iter().any(|change| change.path == pi));

    fs::remove_file(&cursor)?;
    fixture.pack(".cursor/skills", "local", "Changed after preview")?;
    let report = library.apply_links(plan)?;
    assert_eq!(report.changed, 1, "{report:?}");
    assert_eq!(report.notes[0].path, cursor);
    assert!(cursor.is_dir() && !cursor.is_symlink());
    assert!(pi.is_symlink());
    assert!(!shared.exists());
    assert!(alias.is_symlink());
    Ok(())
}

/// A managed single-file deployment keeps the preview reader set when applied.
#[test]
fn apply_keeps_the_preview_readers_for_a_managed_file() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.pack(".claude/skills", "review", "Alternate")?;
    let pi = fixture.home.join(".pi/agent/skills");
    fs::create_dir_all(&pi)?;
    let file = pi.join("review.md");
    fs::write(&file, description("review", "Original"))?;
    let mut library = fixture.open()?;
    library.add_root("Directory reader", &pi)?;
    let snapshot = library.snapshot()?;
    let entries = &group(&snapshot, "review").entries;
    let source = entries
        .iter()
        .find(|entry| entry.source.path == file)
        .unwrap();
    let alternate = library.import(
        entries
            .iter()
            .find(|entry| entry.source.path != file)
            .unwrap(),
    )?;
    assert_eq!(
        library
            .migrate(std::slice::from_ref(source), Choice::KeepVersions, false)?
            .changed,
        1
    );
    let plan = library
        .snapshot()?
        .plan_links("review", &alternate.id, &["Pi".into()], true);
    assert_eq!(plan.changes[0].readers, ["Pi"]);
    assert_eq!(library.apply_links(plan)?.changed, 1);
    assert!(fs::read_to_string(file)?.contains("Alternate"));
    Ok(())
}

/// A blocked tool root is skipped and an external same-name copy in any
/// reader blocks the plan.
#[test]
fn preview_skips_a_blocked_pi_root_and_checks_all_shared_readers() -> Result<()> {
    let fixture = Fixture::new()?;
    let source = fixture.pack(".zed-test", "review", "Library version")?;
    let pi = fixture.home.join(".pi/agent");
    fs::create_dir_all(&pi)?;
    fs::write(pi.join("skills"), "blocked")?;
    let mut library = fixture.open()?;
    library.add_root("Import", source.parent().unwrap())?;
    let snapshot = library.snapshot()?;
    let variant = library.import(&group(&snapshot, "review").entries[0])?;
    let snapshot = library.snapshot()?;
    assert!(
        snapshot
            .scan
            .roots
            .iter()
            .any(|root| root.path == pi.join("skills") && root.blocked)
    );
    let plan = snapshot.plan_links("review", &variant.id, &["Pi".into()], true);
    assert_eq!(
        plan.changes[0].path,
        fixture.home.join(".agents/skills/review")
    );

    let external = fixture.pack(".codex/skills", "review", "External Codex copy")?;
    let snapshot = library.snapshot()?;
    let plan = snapshot.plan_links("review", &variant.id, &["Pi".into()], true);
    assert!(plan.changes.is_empty());
    assert_eq!(plan.notes[0].path, external);
    Ok(())
}

/// A broken directory link whose name ends in `.md` can still be disabled.
#[test]
fn disables_a_broken_directory_link_with_a_file_like_name() -> Result<()> {
    let fixture = Fixture::new()?;
    let source = fixture.pack(".pi/agent/skills", "review", "Original")?;
    let renamed = source.with_file_name("review.md");
    fs::rename(&source, &renamed)?;
    let mut library = fixture.open()?;
    let snapshot = library.snapshot()?;
    let report = library.migrate(
        &group(&snapshot, "review").entries,
        Choice::KeepVersions,
        false,
    )?;
    assert_eq!(report.changed, 1, "{:?}", report.notes);
    let snapshot = library.snapshot()?;
    let variant = &group(&snapshot, "review").variants[0];
    fs::remove_dir_all(variant.document.parent().unwrap())?;
    let plan = library
        .snapshot()?
        .plan_links("review", &variant.id, &["Pi".into()], false);
    let report = library.apply_links(plan)?;
    assert_eq!(report.changed, 1, "{:?}", report.notes);
    assert!(fs::symlink_metadata(&renamed).is_err());
    Ok(())
}

/// `synced` is reserved only inside Claude Code's built-in skills root, not in
/// a custom root registered for the same tool.
#[test]
fn claude_reserves_synced_only_in_its_builtin_root() -> Result<()> {
    let fixture = Fixture::new()?;
    let reserved = fixture.pack(".claude/skills", "synced", "Reserved")?;
    let custom = fixture.pack("custom", "synced", "Custom")?;
    let mut library = fixture.open()?;
    library.add_root("Claude Code", custom.parent().unwrap())?;
    let snapshot = library.snapshot()?;
    let entries = &group(&snapshot, "synced").entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].source.path, custom);
    fs::remove_dir_all(&reserved)?;
    let variant = library.import(&entries[0])?;
    let db = rusqlite::Connection::open(library.data_dir().join("library.sqlite3"))?;
    db.execute("DELETE FROM roots WHERE harness = 'Claude Code'", [])?;
    let plan = library
        .snapshot()?
        .plan_links("synced", &variant.id, &["Claude Code".into()], true);
    assert!(plan.changes.is_empty());
    assert_eq!(plan.notes[0].path, reserved);
    Ok(())
}

/// Pi is present with an executable on `PATH` or a config directory.
#[test]
fn pi_is_detected_from_an_executable_or_a_config_directory() -> Result<()> {
    let fixture = Fixture::new()?;
    let bin = fixture.home.join("bin");
    fs::create_dir(&bin)?;
    let pi = bin.join("pi");
    fs::write(&pi, "pi")?;
    fs::set_permissions(&pi, fs::Permissions::from_mode(0o644))?;
    let mut environment = Environment::under(fixture.home.clone(), None);
    environment.path.push(bin);
    let library = Library::open(environment.clone())?;
    let present = || -> Result<bool> {
        Ok(library
            .snapshot()?
            .present_targets()
            .iter()
            .any(|name| name == "Pi"))
    };
    assert!(!present()?);
    fs::set_permissions(&pi, fs::Permissions::from_mode(0o755))?;
    assert!(present()?);
    fs::set_permissions(&pi, fs::Permissions::from_mode(0o644))?;
    fs::create_dir_all(&environment.pi)?;
    assert!(present()?);
    Ok(())
}

/// Import and migration remove their private copies when registration fails.
#[test]
fn unsuccessful_import_and_migration_clean_up_their_private_copies() -> Result<()> {
    let fixture = Fixture::new()?;
    let original = fixture.pack(".agents/skills", "review", "Original")?;
    let mut library = fixture.open()?;
    let db = rusqlite::Connection::open(library.data_dir().join("library.sqlite3"))?;
    db.execute_batch("CREATE TRIGGER reject_import BEFORE INSERT ON variants BEGIN SELECT RAISE(ABORT, 'test failure'); END;")?;
    let snapshot = library.snapshot()?;
    let entries = &group(&snapshot, "review").entries;
    assert!(library.import(&entries[0]).is_err());
    assert!(
        fs::read_dir(library.data_dir().join("skills"))?
            .next()
            .is_none()
    );
    db.execute_batch("DROP TRIGGER reject_import;
        CREATE TRIGGER reject_migration BEFORE INSERT ON migrations BEGIN SELECT RAISE(ABORT, 'test failure'); END;")?;
    let report = library.migrate(entries, Choice::KeepVersions, false)?;
    assert_eq!(report.changed, 0);
    assert!(!original.is_symlink());
    assert!(
        fs::read_dir(library.data_dir().join("backups"))?
            .next()
            .is_none()
    );
    Ok(())
}

/// When rollback cannot remove a backup, the error names the preserved path.
#[test]
fn reports_the_backup_path_if_cleanup_after_rollback_fails() -> Result<()> {
    let fixture = Fixture::new()?;
    let original = fixture.pack(".agents/skills", "review", "Original")?;
    let asset_dir = original.join("assets");
    fs::create_dir(&asset_dir)?;
    fs::write(asset_dir.join("rules"), "original rules")?;
    let mut library = fixture.open()?;
    let db = rusqlite::Connection::open(library.data_dir().join("library.sqlite3"))?;
    db.execute_batch(
        "CREATE TRIGGER reject_migration BEFORE INSERT ON migrations
         BEGIN SELECT RAISE(ABORT, 'test migration failure'); END;",
    )?;
    fs::set_permissions(&asset_dir, fs::Permissions::from_mode(0o555))?;
    let probe = asset_dir.join(".permission-probe");
    if fs::write(&probe, "").is_ok() {
        fs::remove_file(probe)?;
        fs::set_permissions(&asset_dir, fs::Permissions::from_mode(0o755))?;
        return Ok(()); // The runner can bypass directory permissions.
    }
    let attempt = (|| {
        let entries = library.snapshot()?.suggested_migrations();
        library.migrate(&entries, Choice::KeepVersions, false)
    })();
    fs::set_permissions(&asset_dir, fs::Permissions::from_mode(0o755))?;
    let report = attempt?;
    let backup = fs::read_dir(library.data_dir().join("backups"))?
        .next()
        .expect("failed cleanup retained the backup")?
        .path();
    let saved_assets = backup.join("review/assets");
    fs::set_permissions(&saved_assets, fs::Permissions::from_mode(0o755))?;
    assert_eq!(report.changed, 0);
    assert_eq!(report.notes.len(), 1);
    let message = report.notes[0].message.get(Language::English);
    assert!(message.contains("test migration failure"));
    assert!(message.contains(backup.to_str().unwrap()));
    assert!(!original.is_symlink());
    assert_eq!(
        fs::read_to_string(asset_dir.join("rules"))?,
        "original rules"
    );
    Ok(())
}

/// Appearance defaults to System and persists across library openings.
#[test]
fn appearance_defaults_to_system_and_persists_changes() -> Result<()> {
    let fixture = Fixture::new()?;
    assert_eq!(fixture.open()?.appearance()?, Appearance::System);
    for mode in [
        Appearance::Bright,
        Appearance::Light,
        Appearance::Dark,
        Appearance::Night,
        Appearance::System,
    ] {
        fixture.open()?.set_appearance(mode)?;
        assert_eq!(fixture.open()?.appearance()?, mode);
    }
    Ok(())
}

/// Language starts unset (follow system) and persists after being chosen.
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

/// Font size defaults to 16 px, persists changes, and ignores unknown values.
#[test]
fn font_size_defaults_and_persists_changes() -> Result<()> {
    let fixture = Fixture::new()?;
    let database = {
        let library = fixture.open()?;
        assert_eq!(library.font_size()?, FontSize::Default);
        library.data_dir().join("library.sqlite3")
    };
    for size in [FontSize::Small, FontSize::Large, FontSize::Default] {
        fixture.open()?.set_font_size(size)?;
        assert_eq!(fixture.open()?.font_size()?, size);
    }
    rusqlite::Connection::open(&database)?.execute(
        "UPDATE settings SET value = 'unknown' WHERE name = 'font_size'",
        [],
    )?;
    assert_eq!(fixture.open()?.font_size()?, FontSize::Default);
    Ok(())
}

/// Full lifecycle: shared source and Pi alias migrate, edits propagate through
/// links, disabling removes the display, and restore recovers both entries.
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
    fs::remove_dir(&pi)?;
    // The old relative link has no target yet. A rejected restore must leave the root missing.
    fs::remove_file(&original)?;
    assert!(library.restore(&alias_record.id).is_err());
    assert!(!pi.exists());
    library.restore(&original_record.id)?;
    library.restore(&alias_record.id)?;
    assert!(!original.is_symlink());
    assert!(fs::read_to_string(original.join("SKILL.md"))?.contains("Before editing"));
    assert_eq!(fs::read_link(alias)?, Path::new(relative_target));
    assert!(library.read_variant(id)?.text.contains("After editing"));
    Ok(())
}

/// Conflicts compare entire packages and are resolved by choosing one version.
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

/// Custom roots persist, a foreign file winning the race is preserved, and a
/// save based on an old revision is rejected.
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

/// Outward links, broken links, and blocked roots are reported together,
/// while readable entries still migrate.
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
    assert!(
        snapshot
            .scan
            .roots
            .iter()
            .any(|root| root.path == gemini.join("skills") && root.blocked && !root.available)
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

/// A read-only skills root fails migration without changing the original.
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
