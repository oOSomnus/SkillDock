use std::{
    fs::{FileTimes, OpenOptions},
    io::{Seek, SeekFrom, Write},
    os::unix::fs::{PermissionsExt, symlink},
};

use super::*;

#[test]
fn background_scan_matches_fresh_scan_after_files_change() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let environment = Environment::under(directory.path().to_owned(), None);
    let package = environment.home.join(".agents/skills/review");
    fs::create_dir_all(&package)?;
    let document = package.join(SKILL_FILE);
    let script = package.join("script");
    let alias = package.join("alias");
    fs::write(&document, "---\nname: review\ndescription: Before\n---\n")?;
    fs::write(&script, "old")?;
    symlink("script", &alias)?;
    let mut library = Library::open(environment)?;
    let mut cache = SnapshotCache::default();
    let mut compare = |library: &Library| -> Result<Snapshot> {
        let cached = library.background_snapshot(&mut cache)?;
        let fresh = library.snapshot()?;
        assert_eq!(format!("{cached:?}"), format!("{fresh:?}"));
        Ok(cached)
    };
    let initial = compare(&library)?;
    let first_digest = initial.groups[0].entries[0].digest.unwrap();
    assert_eq!(
        compare(&library)?.groups[0].entries[0].digest,
        Some(first_digest)
    );

    let previous = fs::metadata(&document)?.modified()?;
    fs::write(&document, "---\nname: review\ndescription: Edited\n---\n")?;
    OpenOptions::new()
        .write(true)
        .open(&document)?
        .set_times(FileTimes::new().set_modified(previous))?;
    let edited = compare(&library)?;
    assert_ne!(edited.groups[0].entries[0].digest, Some(first_digest));
    assert_eq!(edited.groups[0].description(), "Edited");

    let other = package.join("other");
    fs::write(&other, "new")?;
    fs::rename(&other, &script)?;
    compare(&library)?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    compare(&library)?;

    fs::write(&other, "another file")?;
    fs::remove_file(&alias)?;
    symlink("other", &alias)?;
    compare(&library)?;
    fs::remove_file(&other)?;
    assert!(compare(&library)?.groups[0].entries[0].digest.is_none());

    fs::remove_file(&alias)?;
    let snapshot = compare(&library)?;
    assert_eq!(
        library
            .migrate(&snapshot.suggested_migrations(), Choice::KeepVersions, true)?
            .changed,
        1
    );
    let managed = compare(&library)?;
    let group = &managed.groups[0];
    assert_eq!(group.entries[0].digest, group.variants[0].digest);
    assert!(group.entries[0].owned_by.is_some());
    fs::write(group.variants[0].document.with_file_name("script"), "edit")?;
    assert_ne!(
        compare(&library)?.groups[0].variants[0].digest,
        group.variants[0].digest
    );
    Ok(())
}

// Run with cargo test --release --locked --no-default-features --lib
// benchmark_background_snapshots -- --ignored --nocapture
#[test]
#[ignore = "release benchmark creates 1 GiB of temporary fixture data"]
fn benchmark_background_snapshots() -> Result<()> {
    let directory = tempfile::tempdir()?;
    for (label, count, attachments, bytes) in [
        ("small skills", 1000, 3, 1024),
        ("attachment-heavy skills", 64, 2, 8 * 1024 * 1024),
    ] {
        let environment = Environment::under(directory.path().join(label), None);
        let root = environment.home.join(".agents/skills");
        let asset = vec![0x8d; bytes];
        for index in 0..count {
            let path = root.join(format!("skill-{index:04}"));
            fs::create_dir_all(&path)?;
            fs::write(
                path.join(SKILL_FILE),
                format!(
                    "---\nname: skill-{index:04}\ndescription: Test skill\n---\nSample content\n"
                ),
            )?;
            for index in 0..attachments {
                fs::write(path.join(format!("asset-{index}")), &asset)?;
            }
        }
        let mut cache = SnapshotCache::default();
        let mut now = Instant::now();
        let library = Library::open(environment.clone())?;
        library.finish_first_run()?;
        library.background_snapshot_at(&mut cache, now)?;
        drop(library);
        for operation in [
            "unchanged",
            "one attachment edit",
            "first scan",
            "expiry",
            "full reference",
        ] {
            let mut times = Vec::new();
            for iteration in 0..15 {
                match operation {
                    "one attachment edit" => {
                        let mut asset = OpenOptions::new()
                            .write(true)
                            .open(root.join("skill-0000/asset-0"))?;
                        asset.seek(SeekFrom::End(-2))?;
                        asset.write_all(&[iteration])?;
                    }
                    "first scan" => cache = SnapshotCache::default(),
                    "expiry" => now += Duration::from_secs(5 * 60),
                    _ => {}
                }
                let start = Instant::now();
                let library = Library::open(environment.clone())?;
                let snapshot = if operation == "full reference" {
                    library.snapshot()?
                } else {
                    library.background_snapshot_at(&mut cache, now)?
                };
                times.push(start.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(snapshot.groups.len(), count);
            }
            times.sort_by(f64::total_cmp);
            println!(
                "{label}, {operation}: p50={:.3} ms p95={:.3} ms",
                times[7], times[14]
            );
        }
    }
    Ok(())
}
