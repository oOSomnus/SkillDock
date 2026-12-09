use std::{
    fs,
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Command, Output},
    time::Instant,
};

use anyhow::Result;
use skilldock::{
    discovery::Environment,
    library::{Library, SnapshotCache},
};

fn cli(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_skilldock"));
    command
        .env("SKILLDOCK_HOME", home)
        .env("LC_ALL", "C")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY");
    command
}

fn skill(dir: &Path, name: &str, body: &str) -> Result<()> {
    fs::create_dir_all(dir.join("references"))?;
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: A local skill\n---\n{body}\n"),
    )?;
    fs::write(dir.join("references/note.md"), "Keep package files.\n")?;
    Ok(())
}

fn installed(output: Output) -> Result<String> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    let (name, id) = stdout
        .trim_end()
        .split_once('\t')
        .expect("name and version");
    assert_eq!(name, "local-skill");
    uuid::Uuid::parse_str(id)?;
    Ok(id.to_owned())
}

#[test]
fn install_prompt_is_headless_and_does_not_open_a_library() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("unused home");
    let output = cli(&home).arg("install-prompt").output()?;
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let prompt = String::from_utf8(output.stdout)?;
    assert!(prompt.contains("skilldock install --"));
    assert!(prompt.contains("without migration"));
    assert!(!home.exists());

    let output = cli(&home).args(["install", "first", "second"]).output()?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!home.exists());
    Ok(())
}

#[test]
fn installs_the_complete_package_and_reuses_concurrent_installs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("downloaded package");
    let home = dir.path().join("home");
    skill(&source, "local-skill", "First version")?;

    let install = || {
        let mut command = cli(&home);
        command.arg("install").arg("--").arg(&source);
        command
    };
    let environment = Environment::under(home.clone(), None);
    let lock = Library::open(environment.clone())?;
    assert!(Library::try_open(environment.clone())?.is_none());

    let start_install = || {
        install()
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
    };
    let first = start_install()?;
    let second = start_install()?;
    drop(lock);

    let id = installed(first.wait_with_output()?)?;
    assert_eq!(id, installed(second.wait_with_output()?)?);

    skill(&source, "local-skill", "Second version")?;
    let next_id = installed(install().output()?)?;
    assert_ne!(id, next_id);

    let library = Library::open(environment)?;
    let snapshot = library.snapshot()?;
    assert!(snapshot.history.is_empty());
    assert_eq!(snapshot.pending_migration_count(), 0);
    assert_eq!(snapshot.groups.len(), 1);
    assert!(snapshot.groups[0].entries.is_empty());
    assert_eq!(snapshot.groups[0].variants.len(), 2);
    assert!(!home.join(".agents/skills").exists());
    let stored = library
        .data_dir()
        .join("skills")
        .join(id)
        .join("local-skill");
    assert_eq!(
        fs::read(stored.join("references/note.md"))?,
        fs::read(source.join("references/note.md"))?
    );
    assert!(fs::read_to_string(stored.join("SKILL.md"))?.contains("First version"));
    assert!(fs::read_to_string(source.join("SKILL.md"))?.contains("Second version"));
    Ok(())
}

#[test]
fn rejects_invalid_packages_and_rolls_back_failed_registration() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("package");
    let home = dir.path().join("home");
    let install = || cli(&home).arg("install").arg(&source).output();

    fs::create_dir(&source)?;
    assert!(!install()?.status.success());
    skill(&source, "INVALID", "Invalid name")?;
    assert!(!install()?.status.success());
    skill(&source, "local-skill", "Valid name")?;
    let outside = dir.path().join("outside");
    fs::write(&outside, "outside")?;
    let outward_link = source.join("references/outside");
    std::os::unix::fs::symlink(&outside, &outward_link)?;
    assert!(!install()?.status.success());
    fs::remove_file(outward_link)?;

    let environment = Environment::under(home.clone(), None);
    let database = rusqlite::Connection::open(environment.data.join("library.sqlite3"))?;
    database.execute_batch(
        "CREATE TRIGGER reject_import BEFORE INSERT ON variants
         BEGIN SELECT RAISE(ABORT, 'simulated registration failure'); END;",
    )?;
    assert!(!install()?.status.success());
    assert_eq!(fs::read_dir(environment.data.join("skills"))?.count(), 0);
    assert!(source.join("references/note.md").is_file());
    database.execute_batch("DROP TRIGGER reject_import;")?;
    installed(install()?)?;
    Ok(())
}

#[test]
fn reinstall_reuses_only_a_matching_visible_version() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    let home = dir.path().join("home");
    let environment = Environment::under(home.clone(), None);
    let install = || cli(&home).arg("install").arg(&source).output();

    skill(&source, "local-skill", "Damaged version")?;
    let damaged = installed(install()?)?;
    let stored = environment.data.join("skills");
    fs::remove_file(stored.join(&damaged).join("local-skill/SKILL.md"))?;
    skill(&source, "local-skill", "Matching version")?;
    let hidden = installed(install()?)?;

    // A tombstone may outlive the cleanup of the payload it hides.
    let database = rusqlite::Connection::open(environment.data.join("library.sqlite3"))?;
    database.execute("INSERT INTO deleted_variants (id) VALUES (?)", [&hidden])?;
    drop(database);
    let unrelated = dir.path().join("unrelated");
    skill(&unrelated, "unrelated", "Unrelated version")?;
    assert!(
        cli(&home)
            .arg("install")
            .arg(&unrelated)
            .output()?
            .status
            .success()
    );

    let mut cache = SnapshotCache::default();
    let library = Library::open(environment.clone())?;
    let before = library.background_snapshot(&mut cache)?;
    drop(library);
    assert_eq!(before.groups[0].variants.len(), 1);
    assert_eq!(before.groups[0].variants[0].id, damaged);

    let visible = installed(install()?)?;
    assert_ne!(visible, hidden);
    assert_eq!(visible, installed(install()?)?);
    let library = Library::open(environment)?;
    let after = library.background_snapshot(&mut cache)?;
    assert_eq!(after.groups[0].variants.len(), 2);
    assert_eq!(after.groups[0].variants[1].id, visible);
    assert_eq!(format!("{after:?}"), format!("{:?}", library.snapshot()?));
    Ok(())
}

// Run with cargo test --release --locked --no-default-features --test cli
// benchmark_large_library_reinstall -- --ignored --nocapture
#[test]
#[ignore = "release benchmark creates 1 GiB of temporary fixture data"]
fn benchmark_large_library_reinstall() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let home = directory.path().join("home");
    let source = directory.path().join("source");
    let environment = Environment::under(home.clone(), None);
    skill(&source, "local-skill", "Benchmark")?;
    let expected = installed(cli(&home).arg("install").arg("--").arg(&source).output()?)?;

    let mut database = rusqlite::Connection::open(environment.data.join("library.sqlite3"))?;
    let transaction = database.transaction()?;
    let asset = vec![0x8d; 8 * 1024 * 1024];
    for index in 0..64 {
        let name = format!("skill-{index:04}");
        let id = uuid::Uuid::from_u128(index).to_string();
        let package = environment.data.join("skills").join(&id).join(&name);
        skill(&package, &name, "Unrelated version")?;
        fs::write(package.join("asset-0"), &asset)?;
        fs::write(package.join("asset-1"), &asset)?;
        transaction.execute(
            "INSERT INTO variants (id, name, origin) VALUES (?, ?, ?)",
            rusqlite::params![id, name, source.as_os_str().as_bytes()],
        )?;
    }
    transaction.commit()?;
    drop(database);

    let baseline = std::env::var_os("SKILLDOCK_PERF_BASELINE_BIN");
    let current = std::ffi::OsString::from(env!("CARGO_BIN_EXE_skilldock"));
    for (label, binary) in baseline
        .map(|path| ("baseline", path))
        .into_iter()
        .chain([("current", current)])
    {
        let run = || {
            Command::new(&binary)
                .env("SKILLDOCK_HOME", &home)
                .args(["install", "--"])
                .arg(&source)
                .output()
        };
        assert_eq!(installed(run()?)?, expected);
        let mut times = Vec::new();
        for _ in 0..15 {
            let start = Instant::now();
            let output = run()?;
            times.push(start.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(installed(output)?, expected);
        }
        times.sort_by(f64::total_cmp);
        println!(
            "{label} CLI reinstall: p50={:.3} ms p95={:.3} ms",
            times[7], times[14]
        );
    }
    Ok(())
}
