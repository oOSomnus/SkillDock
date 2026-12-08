use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use anyhow::Result;
use skilldock::{discovery::Environment, library::Library};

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
