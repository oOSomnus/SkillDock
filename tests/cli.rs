use std::{
    ffi::{OsStr, OsString},
    fs,
    io::Write,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
    process::{Command, Output, Stdio},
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
        .env("PATH", "/nonexistent")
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
    let (name, id) = identity(&output)?;
    assert_eq!(name, "local-skill");
    uuid::Uuid::parse_str(&id)?;
    Ok(id)
}

fn run<I, S>(home: &Path, args: I) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    cli(home).args(args).output().expect("run skilldock")
}

fn run_stdin<I, S>(home: &Path, args: I, input: &[u8]) -> Result<Output>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut child = cli(home)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().expect("child stdin").write_all(input)?;
    Ok(child.wait_with_output()?)
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn confirm(output: &Output) -> String {
    stdout(output)
        .lines()
        .find_map(|line| line.strip_prefix("confirm\t").map(str::to_owned))
        .expect("confirm token")
}

fn identity(output: &Output) -> Result<(String, String)> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout.clone())?;
    let (name, id) = text.trim_end().split_once('\t').expect("name and version");
    Ok((name.to_owned(), id.to_owned()))
}

fn document(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: Example skill\n---\n\n# {body}\n")
}

/// Reads the leading `set` row from a successful set command.
fn set_summary(output: &Output) -> (String, usize) {
    let line = stdout(output).lines().next().expect("set row").to_owned();
    let mut parts = line.split('\t');
    assert_eq!(parts.next(), Some("set"));
    let name = parts.next().expect("set name").to_owned();
    let count = parts.next().expect("member count").parse().expect("count");
    assert_eq!(parts.next(), None);
    (name, count)
}

/// Reads `member` rows from a successful set command.
fn set_members(output: &Output) -> Vec<(String, String)> {
    stdout(output)
        .lines()
        .skip(1)
        .map(|line| {
            let mut parts = line.split('\t');
            assert_eq!(parts.next(), Some("member"));
            let name = parts.next().expect("member name").to_owned();
            let id = parts.next().expect("member id").to_owned();
            assert_eq!(parts.next(), None);
            (name, id)
        })
        .collect()
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
}

#[test]
fn progressive_help_is_scoped_and_headless() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");

    let root = run(&home, ["-h"]);
    assert!(root.status.success());
    let root = stdout(&root);
    assert!(root.contains("deploy"));
    assert!(root.contains("\n  set "));
    assert!(!root.contains("enable"));
    assert!(!root.contains("<version-id>"));

    let group = run(&home, ["deploy", "-h"]);
    assert!(group.status.success());
    let group_text = stdout(&group);
    assert!(group_text.contains("enable"));
    assert!(group_text.contains("disable"));
    assert!(!group_text.contains("<version-id>"));

    let leaf = run(&home, ["deploy", "enable", "-h"]);
    assert!(leaf.status.success());
    let leaf_text = stdout(&leaf);
    assert!(leaf_text.contains("--apply <token>"));
    assert!(leaf_text.contains("variant <version-id>"));
    assert!(leaf_text.contains("set <name> <target>"));
    assert!(leaf_text.contains("skills <target>"));
    assert!(!leaf_text.contains("skilldock deploy disable"));

    assert_eq!(stdout(&run(&home, ["help", "deploy", "enable"])), leaf_text);
    assert_eq!(
        stdout(&run(&home, ["deploy", "enable", "--help"])),
        leaf_text
    );
    assert_eq!(stdout(&run(&home, ["help", "deploy"])), group_text);

    let set_group = run(&home, ["set", "-h"]);
    assert!(set_group.status.success());
    let set_group_text = stdout(&set_group);
    for command in [
        "list", "show", "create", "install", "add", "remove", "delete",
    ] {
        assert!(
            set_group_text.contains(&format!("\n  {command} ")),
            "{command} missing from set help"
        );
    }
    assert!(!set_group_text.contains("<version-id>"));

    let set_leaf = run(&home, ["set", "install", "-h"]);
    assert!(set_leaf.status.success());
    let set_leaf_text = stdout(&set_leaf);
    assert!(set_leaf_text.contains("set install [--] <name> <directory>..."));
    assert_eq!(
        stdout(&run(&home, ["help", "set", "install"])),
        set_leaf_text
    );
    assert_eq!(
        stdout(&run(&home, ["set", "install", "--help"])),
        set_leaf_text
    );

    let paths: &[&[&str]] = &[
        &["status"],
        &["list"],
        &["show"],
        &["install"],
        &["import"],
        &["files"],
        &["tools"],
        &["deploy"],
        &["set"],
        &["migrate"],
        &["delete"],
        &["files", "list"],
        &["files", "info"],
        &["files", "read"],
        &["files", "write"],
        &["tools", "list"],
        &["tools", "add"],
        &["deploy", "enable"],
        &["deploy", "disable"],
        &["set", "list"],
        &["set", "show"],
        &["set", "create"],
        &["set", "install"],
        &["set", "add"],
        &["set", "remove"],
        &["set", "delete"],
        &["migrate", "suggested"],
        &["migrate", "sources"],
        &["migrate", "history"],
        &["migrate", "restore"],
        &["migrate", "skip"],
    ];
    for path in paths {
        let mut args = path.to_vec();
        args.push("-h");
        let output = run(&home, args);
        assert!(
            output.status.success(),
            "{} -h failed: {}",
            path.join(" "),
            stderr(&output)
        );
        assert!(stdout(&output).starts_with("Usage:"));
    }

    let install_help = run(&home, ["install", "-h"]);
    assert!(install_help.status.success());
    let install_help = stdout(&install_help);
    assert!(install_help.contains("SKILL.md"));
    assert!(!install_help.contains("install-prompt"));
    assert!(!install_help.contains("skilldock migrate"));
    assert!(!home.exists());

    for args in [
        vec!["install-prompt"],
        vec!["deploy", "nope"],
        vec!["deploy", "enable"],
        vec!["migrate", "sources", "--bogus", "/tmp/source"],
        vec![
            "migrate",
            "sources",
            "--use-variant",
            "id",
            "--use-source",
            "/tmp/source",
            "/tmp/source",
        ],
        vec!["deploy", "enable", "--apply", "zz", "variant", "id", "all"],
        vec!["files", "write", "id", "SKILL.md", "zz"],
        vec!["install", "first", "second"],
    ] {
        let output = run(&home, args);
        assert!(!output.status.success(), "{:?} should fail", output);
        assert!(output.stdout.is_empty());
        assert!(!home.exists());
    }

    let dashed = tempfile::tempdir()?;
    let package = dashed.path().join("-h");
    skill(&package, "local-skill", "Dash directory")?;
    let dash_home = dashed.path().join("home");
    let output = cli(&dash_home)
        .current_dir(dashed.path())
        .args(["install", "--", "-h"])
        .output()?;
    installed(output)?;
    assert!(package.is_dir());
    Ok(())
}

#[test]
fn inspects_imports_and_edits_packages() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    fs::create_dir_all(&home)?;

    let custom = home.join("custom");
    let nested = custom.join("nested-skill");
    skill(&nested, "nested-skill", "Custom body")?;
    let add = run(
        &home,
        vec![
            OsString::from("tools"),
            OsString::from("add"),
            OsString::from("My Agent"),
            custom.as_os_str().to_owned(),
        ],
    );
    assert!(add.status.success(), "{}", stderr(&add));
    let tools = stdout(&run(&home, ["tools", "list"]));
    assert!(tools.contains("tool\tMy Agent\ttrue\ttrue"));
    assert!(tools.contains("root\t"));
    assert!(tools.contains("[\"My Agent\"]"));
    let listing = stdout(&run(&home, ["list", "LOCAL"]));
    assert!(listing.contains("skill\tnested-skill\t"));

    let show = stdout(&run(&home, ["show", "nested-skill"]));
    assert!(show.contains("nested-skill"));
    let (name, id) = identity(&run(
        &home,
        vec![OsString::from("import"), nested.as_os_str().to_owned()],
    ))?;
    assert_eq!(name, "nested-skill");
    uuid::Uuid::parse_str(&id)?;
    assert!(nested.join("SKILL.md").is_file());
    assert!(!is_symlink(&nested));
    let listing = stdout(&run(&home, ["list", "nested"]));
    assert!(listing.contains("skill\tnested-skill\tfalse\t1\t1\t"));

    let pi = home.join(".pi/agent/skills");
    fs::create_dir_all(&pi)?;
    let loose = pi.join("loose.md");
    fs::write(&loose, document("loose", "Single file"))?;
    let list = run(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("list"),
            OsString::from("source"),
            loose.as_os_str().to_owned(),
        ],
    );
    assert!(list.status.success(), "{}", stderr(&list));
    assert!(stdout(&list).contains("file\tfile\t$'loose.md'"));
    let read = run(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("read"),
            OsString::from("source"),
            loose.as_os_str().to_owned(),
            OsString::from("loose.md"),
        ],
    );
    assert!(read.status.success(), "{}", stderr(&read));
    assert_eq!(read.stdout, document("loose", "Single file").into_bytes());

    let source = dir.path().join("downloaded package");
    skill(&source, "local-skill", "First version")?;
    let version = installed(run(
        &home,
        vec![
            OsString::from("install"),
            OsString::from("--"),
            source.as_os_str().to_owned(),
        ],
    ))?;
    let list = stdout(&run(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("list"),
            OsString::from("variant"),
            OsString::from(&version),
        ],
    ));
    assert!(list.contains("file\tfile\t$'references/note.md'"));
    let info = run(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("info"),
            OsString::from("variant"),
            OsString::from(&version),
            OsString::from("references/note.md"),
        ],
    );
    assert!(info.status.success(), "{}", stderr(&info));
    let info = stdout(&info);
    let fields: Vec<_> = info.trim_end().split('\t').collect();
    assert_eq!(fields.len(), 6);
    assert_eq!(fields[3], "text");
    assert_eq!(fields[4], "true");
    let revision = fields[5].to_owned();
    let read = run(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("read"),
            OsString::from("variant"),
            OsString::from(&version),
            OsString::from("references/note.md"),
        ],
    );
    assert_eq!(read.stdout, b"Keep package files.\n");

    let write = run_stdin(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("write"),
            OsString::from(&version),
            OsString::from("references/note.md"),
            OsString::from(&revision),
        ],
        b"Changed text.\n",
    )?;
    assert!(write.status.success(), "{}", stderr(&write));
    assert!(stdout(&write).starts_with("revision\t"));
    let read = || {
        run(
            &home,
            vec![
                OsString::from("files"),
                OsString::from("read"),
                OsString::from("variant"),
                OsString::from(&version),
                OsString::from("references/note.md"),
            ],
        )
    };
    assert_eq!(read().stdout, b"Changed text.\n");
    let stale = run_stdin(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("write"),
            OsString::from(&version),
            OsString::from("references/note.md"),
            OsString::from(&revision),
        ],
        b"Should not apply\n",
    )?;
    assert!(!stale.status.success());
    assert_eq!(read().stdout, b"Changed text.\n");
    fs::create_dir_all(home.join(".local/share/skilldock/skills").join(&version))?;
    fs::write(
        home.join(".local/share/skilldock/skills")
            .join(&version)
            .join("outside"),
        b"outside",
    )?;
    let traversal = run(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("info"),
            OsString::from("variant"),
            OsString::from(&version),
            OsString::from("../outside"),
        ],
    );
    assert!(!traversal.status.success());
    assert!(stderr(&traversal).contains("Invalid path inside this skill"));

    let fallback = home.join(".claude/skills").join("draft\tskill");
    fs::create_dir_all(&fallback)?;
    fs::write(fallback.join("SKILL.md"), "not front matter")?;
    let listing = run(&home, ["list"]);
    assert!(listing.status.success(), "{}", stderr(&listing));
    let fallback_row = stdout(&listing)
        .lines()
        .find(|line| line.starts_with("skill\tdraft\\tskill\t"))
        .expect("escaped fallback skill name")
        .to_owned();
    assert_eq!(fallback_row.split('\t').count(), 6);

    let special = dir.path().join("special package");
    skill(&special, "local-skill", "Special files")?;
    fs::write(special.join(OsStr::from_bytes(b"tab\tname.txt")), b"tab")?;
    fs::write(special.join(OsStr::from_bytes(b"bad\xffname.txt")), b"bad")?;
    fs::write(special.join("raw.bin"), [0, 1, 2, 3])?;
    let large = vec![b'Z'; 8 * 1024 * 1024 + 1];
    fs::write(special.join("big.bin"), &large)?;
    let special_version = installed(run(
        &home,
        vec![
            OsString::from("install"),
            OsString::from("--"),
            special.as_os_str().to_owned(),
        ],
    ))?;
    let listing = run(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("list"),
            OsString::from("variant"),
            OsString::from(&special_version),
        ],
    );
    assert!(listing.status.success(), "{}", stderr(&listing));
    let listing = stdout(&listing);
    for line in listing.lines() {
        assert_eq!(line.split('\t').count(), 3, "unescaped field: {line}");
    }
    assert!(listing.contains("tab\\tname.txt"));
    assert!(listing.contains("bad\\xffname.txt"));
    let bad = run(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("read"),
            OsString::from("variant"),
            OsString::from(&special_version),
            OsStr::from_bytes(b"bad\xffname.txt").to_owned(),
        ],
    );
    assert!(bad.status.success(), "{}", stderr(&bad));
    assert_eq!(bad.stdout, b"bad");
    let raw = run(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("read"),
            OsString::from("variant"),
            OsString::from(&special_version),
            OsString::from("raw.bin"),
        ],
    );
    assert_eq!(raw.stdout, [0, 1, 2, 3]);
    let info = run(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("info"),
            OsString::from("variant"),
            OsString::from(&special_version),
            OsString::from("big.bin"),
        ],
    );
    assert!(info.status.success(), "{}", stderr(&info));
    assert!(stdout(&info).contains("\ttoo-large\tfalse\t"));
    let big = run(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("read"),
            OsString::from("variant"),
            OsString::from(&special_version),
            OsString::from("big.bin"),
        ],
    );
    assert_eq!(big.stdout.len(), large.len());

    let oversized = run_stdin(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("write"),
            OsString::from(&special_version),
            OsString::from("SKILL.md"),
            OsString::from("0".repeat(64)),
        ],
        &vec![b'a'; 8 * 1024 * 1024 + 1],
    )?;
    assert!(!oversized.status.success());
    assert!(stderr(&oversized).contains("8 MiB"));
    let invalid = run_stdin(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("write"),
            OsString::from(&special_version),
            OsString::from("SKILL.md"),
            OsString::from("0".repeat(64)),
        ],
        b"\xff",
    )?;
    assert!(!invalid.status.success());
    assert!(stderr(&invalid).contains("UTF-8"));
    Ok(())
}

#[test]
fn previews_and_applies_deployment_and_deletion() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    fs::create_dir_all(home.join(".codex"))?;
    fs::create_dir_all(home.join(".agents/skills"))?;
    let source = dir.path().join("downloaded package");
    skill(&source, "local-skill", "First version")?;
    let id = installed(run(
        &home,
        vec![
            OsString::from("install"),
            OsString::from("--"),
            source.as_os_str().to_owned(),
        ],
    ))?;
    let link = home.join(".agents/skills/local-skill");

    let preview = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("variant"),
            OsString::from(&id),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(preview.status.success(), "{}", stderr(&preview));
    let preview_text = stdout(&preview);
    assert!(preview_text.contains("link\tenable\tlocal-skill\t"));
    assert!(preview_text.contains(".agents/skills/local-skill"));
    assert!(preview_text.contains("[\"Amp\", \"Codex\""));
    assert!(!is_symlink(&link));
    let token = confirm(&preview);

    let shared = home.join(".agents/skills");
    let add = run(
        &home,
        vec![
            OsString::from("tools"),
            OsString::from("add"),
            OsString::from("My Agent"),
            shared.as_os_str().to_owned(),
        ],
    );
    assert!(add.status.success(), "{}", stderr(&add));
    let stale = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("--apply"),
            OsString::from(&token),
            OsString::from("variant"),
            OsString::from(&id),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(!stale.status.success());
    assert!(stderr(&stale).contains("Preview changed"));
    assert!(!is_symlink(&link));

    let fresh = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("variant"),
            OsString::from(&id),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(fresh.status.success(), "{}", stderr(&fresh));
    let fresh_token = confirm(&fresh);
    let applied = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("--apply"),
            OsString::from(&fresh_token),
            OsString::from("--"),
            OsString::from("variant"),
            OsString::from(&id),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(applied.status.success(), "{}", stderr(&applied));
    assert!(stdout(&applied).contains("changed\t1"));
    assert!(is_symlink(&link));

    let repeat = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("variant"),
            OsString::from(&id),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(repeat.status.success());
    assert!(stdout(&repeat).contains("changed\t0"));
    assert!(!stdout(&repeat).contains("confirm\t"));

    let disable = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("disable"),
            OsString::from("skills"),
            OsString::from("tool"),
            OsString::from("Codex"),
            OsString::from("local-skill"),
        ],
    );
    assert!(disable.status.success(), "{}", stderr(&disable));
    assert!(stdout(&disable).contains("link\tdisable\tlocal-skill\t"));
    let disable_token = confirm(&disable);
    let disabled = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("disable"),
            OsString::from("--apply"),
            OsString::from(&disable_token),
            OsString::from("--"),
            OsString::from("skills"),
            OsString::from("tool"),
            OsString::from("Codex"),
            OsString::from("local-skill"),
        ],
    );
    assert!(disabled.status.success(), "{}", stderr(&disabled));
    assert!(stdout(&disabled).contains("changed\t1"));
    assert!(!is_symlink(&link));
    let kept = run(
        &home,
        vec![
            OsString::from("files"),
            OsString::from("read"),
            OsString::from("variant"),
            OsString::from(&id),
            OsString::from("SKILL.md"),
        ],
    );
    assert!(kept.status.success());
    assert!(String::from_utf8(kept.stdout)?.contains("First version"));

    skill(&source, "local-skill", "Second version")?;
    let second = installed(run(
        &home,
        vec![
            OsString::from("install"),
            OsString::from("--"),
            source.as_os_str().to_owned(),
        ],
    ))?;
    assert_ne!(id, second);
    let blocked = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("skills"),
            OsString::from("tool"),
            OsString::from("Codex"),
            OsString::from("local-skill"),
        ],
    );
    assert!(!blocked.status.success());
    assert!(stderr(&blocked).contains("Multiple library versions"));
    assert!(!stdout(&blocked).contains("confirm\t"));
    assert!(!is_symlink(&link));

    let beta_source = dir.path().join("beta package");
    skill(&beta_source, "beta", "Beta version")?;
    let (beta_name, _) = identity(&run(
        &home,
        vec![
            OsString::from("install"),
            OsString::from("--"),
            beta_source.as_os_str().to_owned(),
        ],
    ))?;
    assert_eq!(beta_name, "beta");
    let beta_link = home.join(".agents/skills/beta");
    let partial = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("skills"),
            OsString::from("tool"),
            OsString::from("Codex"),
            OsString::from("local-skill"),
            OsString::from("beta"),
        ],
    );
    assert!(partial.status.success(), "{}", stderr(&partial));
    let partial_text = stdout(&partial);
    assert!(partial_text.contains("link\tenable\tbeta\t"));
    assert!(!partial_text.contains("link\tenable\tlocal-skill\t"));
    assert!(stderr(&partial).contains("Multiple library versions"));
    let partial_token = confirm(&partial);
    let partial_apply = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("--apply"),
            OsString::from(&partial_token),
            OsString::from("--"),
            OsString::from("skills"),
            OsString::from("tool"),
            OsString::from("Codex"),
            OsString::from("local-skill"),
            OsString::from("beta"),
        ],
    );
    assert!(!partial_apply.status.success());
    assert!(stdout(&partial_apply).contains("changed\t1"));
    assert!(stderr(&partial_apply).contains("Some changes failed"));
    assert!(is_symlink(&beta_link));
    assert!(!is_symlink(&link));

    let enable = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("variant"),
            OsString::from(&id),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    let enable_token = confirm(&enable);
    let enabled = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("--apply"),
            OsString::from(&enable_token),
            OsString::from("--"),
            OsString::from("variant"),
            OsString::from(&id),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(enabled.status.success(), "{}", stderr(&enabled));
    assert!(is_symlink(&link));
    let library_path = home
        .join(".local/share/skilldock/skills")
        .join(&id)
        .join("local-skill");
    let delete_preview = run(
        &home,
        vec![
            OsString::from("delete"),
            OsString::from("variant"),
            OsString::from(&id),
        ],
    );
    assert!(
        delete_preview.status.success(),
        "{}",
        stderr(&delete_preview)
    );
    let delete_text = stdout(&delete_preview);
    assert!(delete_text.contains("delete\tmanaged-link\t"));
    assert!(delete_text.contains(".agents/skills/local-skill"));
    assert!(delete_text.contains("delete\tvariant\t"));
    assert!(delete_text.contains(&format!("/skills/{id}/local-skill")));
    assert!(is_symlink(&link));
    assert!(library_path.is_dir());
    let delete_token = confirm(&delete_preview);
    let deleted = run(
        &home,
        vec![
            OsString::from("delete"),
            OsString::from("variant"),
            OsString::from("--apply"),
            OsString::from(&delete_token),
            OsString::from("--"),
            OsString::from(&id),
        ],
    );
    assert!(deleted.status.success(), "{}", stderr(&deleted));
    assert!(stdout(&deleted).contains("changed\t2"));
    assert!(!is_symlink(&link));
    assert!(!library_path.exists());
    assert!(
        home.join(".local/share/skilldock/skills")
            .join(&second)
            .join("local-skill")
            .is_dir()
    );

    let refused = run(
        &home,
        vec![
            OsString::from("delete"),
            OsString::from("source"),
            beta_link.as_os_str().to_owned(),
        ],
    );
    assert!(!refused.status.success());
    assert!(is_symlink(&beta_link));

    let other = home.join(".claude/skills/other");
    let keeper = home.join(".claude/skills/keeper");
    skill(&other, "other", "Other source")?;
    skill(&keeper, "keeper", "Keeper")?;
    let source_preview = run(
        &home,
        vec![
            OsString::from("delete"),
            OsString::from("source"),
            other.as_os_str().to_owned(),
        ],
    );
    assert!(
        source_preview.status.success(),
        "{}",
        stderr(&source_preview)
    );
    assert!(stdout(&source_preview).contains("delete\tsource\t"));
    assert!(stdout(&source_preview).contains(".claude/skills/other"));
    let source_token = confirm(&source_preview);
    let source_deleted = run(
        &home,
        vec![
            OsString::from("delete"),
            OsString::from("source"),
            OsString::from("--apply"),
            OsString::from(&source_token),
            OsString::from("--"),
            other.as_os_str().to_owned(),
        ],
    );
    assert!(
        source_deleted.status.success(),
        "{}",
        stderr(&source_deleted)
    );
    assert!(stdout(&source_deleted).contains("changed\t1"));
    assert!(!other.exists());
    assert!(keeper.join("SKILL.md").is_file());
    Ok(())
}

#[test]
fn migrates_reviews_history_and_restores() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    let codex_review = home.join(".codex/skills/review");
    let claude_review = home.join(".claude/skills/review");
    let safe = home.join(".pi/agent/skills/safe");
    skill(&codex_review, "review", "Codex body")?;
    skill(&claude_review, "review", "Claude body")?;
    skill(&safe, "safe", "Safe body")?;

    let status = stdout(&run(&home, ["status"]));
    assert!(status.contains("first-run\ttrue"));
    assert!(status.contains("pending-migrations\t3"));

    let suggested = run(&home, ["migrate", "suggested"]);
    assert!(suggested.status.success(), "{}", stderr(&suggested));
    let suggested_text = stdout(&suggested);
    assert!(suggested_text.contains("migration\tsafe\t"));
    assert!(!suggested_text.contains("migration\treview\t"));
    assert!(suggested_text.contains("use\tkeep-versions"));
    assert!(suggested_text.contains("finish-first-run\ttrue"));
    let suggested_token = confirm(&suggested);
    let migrated = run(
        &home,
        vec![
            OsString::from("migrate"),
            OsString::from("suggested"),
            OsString::from("--apply"),
            OsString::from(&suggested_token),
        ],
    );
    assert!(migrated.status.success(), "{}", stderr(&migrated));
    assert!(stdout(&migrated).contains("changed\t1"));
    assert!(stdout(&migrated).contains("first-run\tfalse"));
    let status = stdout(&run(&home, ["status"]));
    assert!(status.contains("first-run\tfalse"));
    assert!(status.contains("pending-migrations\t2"));
    assert!(!is_symlink(&codex_review));
    assert!(!is_symlink(&claude_review));
    assert!(fs::read_to_string(codex_review.join("SKILL.md"))?.contains("Codex body"));
    assert!(fs::read_to_string(claude_review.join("SKILL.md"))?.contains("Claude body"));

    let history = stdout(&run(&home, ["migrate", "history"]));
    let safe_backup = history
        .lines()
        .find(|line| line.contains("safe"))
        .and_then(|line| line.split('\t').nth(1))
        .expect("safe backup")
        .to_owned();
    assert!(is_symlink(&safe));

    let choose = vec![
        OsString::from("migrate"),
        OsString::from("sources"),
        OsString::from("--use-source"),
        codex_review.as_os_str().to_owned(),
        OsString::from("--"),
        codex_review.as_os_str().to_owned(),
        claude_review.as_os_str().to_owned(),
        codex_review.as_os_str().to_owned(),
    ];
    let chosen = run(&home, choose.clone());
    assert!(chosen.status.success(), "{}", stderr(&chosen));
    let chosen_text = stdout(&chosen);
    assert_eq!(
        chosen_text
            .lines()
            .filter(|line| line.starts_with("migration\t"))
            .count(),
        2
    );
    assert!(chosen_text.contains("use\tsource\t"));
    assert!(chosen_text.contains(".codex/skills/review"));
    let chosen_token = confirm(&chosen);
    let mut apply = choose;
    apply.insert(2, OsString::from("--apply"));
    apply.insert(3, OsString::from(&chosen_token));
    let applied = run(&home, apply);
    assert!(applied.status.success(), "{}", stderr(&applied));
    assert!(stdout(&applied).contains("changed\t2"));
    assert!(is_symlink(&codex_review));
    assert!(is_symlink(&claude_review));
    assert!(fs::read_to_string(claude_review.join("SKILL.md"))?.contains("Codex body"));

    let cursor_review = home.join(".cursor/skills/review");
    skill(&cursor_review, "review", "Cursor body")?;
    let show = stdout(&run(&home, ["show", "review"]));
    let variant = show
        .lines()
        .find(|line| line.starts_with("variant\t"))
        .and_then(|line| line.split('\t').nth(1))
        .expect("review variant")
        .to_owned();
    let use_variant = vec![
        OsString::from("migrate"),
        OsString::from("sources"),
        OsString::from("--use-variant"),
        OsString::from(&variant),
        OsString::from("--"),
        cursor_review.as_os_str().to_owned(),
    ];
    let preview = run(&home, use_variant.clone());
    assert!(preview.status.success(), "{}", stderr(&preview));
    assert!(stdout(&preview).contains("use\tvariant\t"));
    let cursor_token = confirm(&preview);
    let mut apply = use_variant;
    apply.insert(2, OsString::from("--apply"));
    apply.insert(3, OsString::from(&cursor_token));
    let applied = run(&home, apply);
    assert!(applied.status.success(), "{}", stderr(&applied));
    assert!(is_symlink(&cursor_review));
    assert!(fs::read_to_string(cursor_review.join("SKILL.md"))?.contains("Codex body"));

    let history = stdout(&run(&home, ["migrate", "history"]));
    let record_count = history.lines().count();
    let restore = run(
        &home,
        vec![
            OsString::from("migrate"),
            OsString::from("restore"),
            OsString::from(&safe_backup),
        ],
    );
    assert!(restore.status.success(), "{}", stderr(&restore));
    assert!(stdout(&restore).contains("restore\t"));
    let restore_token = confirm(&restore);
    let restored = run(
        &home,
        vec![
            OsString::from("migrate"),
            OsString::from("restore"),
            OsString::from("--apply"),
            OsString::from(&restore_token),
            OsString::from("--"),
            OsString::from(&safe_backup),
        ],
    );
    assert!(restored.status.success(), "{}", stderr(&restored));
    assert!(stdout(&restored).contains("changed\t1"));
    assert!(!is_symlink(&safe));
    assert!(fs::read_to_string(safe.join("SKILL.md"))?.contains("Safe body"));
    let history_after = stdout(&run(&home, ["migrate", "history"]));
    assert_eq!(history_after.lines().count(), record_count - 1);
    assert!(!history_after.contains(&safe_backup));

    let cross_name = run(
        &home,
        vec![
            OsString::from("migrate"),
            OsString::from("sources"),
            OsString::from("--use-variant"),
            OsString::from(&variant),
            OsString::from("--"),
            safe.as_os_str().to_owned(),
        ],
    );
    assert!(!cross_name.status.success());
    assert!(!is_symlink(&safe));
    assert!(fs::read_to_string(safe.join("SKILL.md"))?.contains("Safe body"));

    let occupant_backup = history_after
        .lines()
        .find(|line| line.contains(".claude/skills/review"))
        .and_then(|line| line.split('\t').nth(1))
        .expect("review backup")
        .to_owned();
    fs::remove_file(&claude_review)?;
    fs::create_dir_all(&claude_review)?;
    fs::write(claude_review.join("occupant"), b"occupant")?;
    let preview = run(
        &home,
        vec![
            OsString::from("migrate"),
            OsString::from("restore"),
            OsString::from(&occupant_backup),
        ],
    );
    assert!(preview.status.success(), "{}", stderr(&preview));
    let occupant_token = confirm(&preview);
    let apply = run(
        &home,
        vec![
            OsString::from("migrate"),
            OsString::from("restore"),
            OsString::from("--apply"),
            OsString::from(&occupant_token),
            OsString::from("--"),
            OsString::from(&occupant_backup),
        ],
    );
    assert!(!apply.status.success());
    assert!(claude_review.join("occupant").is_file());
    assert_eq!(
        fs::read(claude_review.join("occupant"))?,
        b"occupant".to_vec()
    );
    let history = stdout(&run(&home, ["migrate", "history"]));
    assert!(history.contains(&occupant_backup));

    let skip_home = dir.path().join("skip home");
    let pending = skip_home.join(".claude/skills/pending");
    skill(&pending, "pending", "Pending body")?;
    let status = stdout(&run(&skip_home, ["status"]));
    assert!(status.contains("first-run\ttrue"));
    assert!(status.contains("pending-migrations\t1"));
    let skip = run(&skip_home, ["migrate", "skip"]);
    assert!(skip.status.success(), "{}", stderr(&skip));
    assert!(skip.stdout.is_empty());
    let status = stdout(&run(&skip_home, ["status"]));
    assert!(status.contains("first-run\tfalse"));
    assert!(status.contains("pending-migrations\t1"));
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

#[test]
fn skill_set_install_preflights_and_reuses_local_packages() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    let first = dir.path().join("first pack");
    let second = dir.path().join(OsString::from_vec(b"second-\xff".to_vec()));
    let missing = dir.path().join("missing package");
    skill(&first, "alpha", "Alpha package")?;
    skill(&second, "beta", "Beta package")?;
    fs::create_dir_all(&missing)?;

    let (name, alpha) = identity(&run(
        &home,
        vec![
            OsString::from("install"),
            OsString::from("--"),
            first.as_os_str().to_owned(),
        ],
    ))?;
    assert_eq!(name, "alpha");

    // Simulate an index created before skill sets existed.
    let environment = Environment::under(home.clone(), None);
    let database = rusqlite::Connection::open(environment.data.join("library.sqlite3"))?;
    database.execute_batch("DROP TABLE skill_set_members; DROP TABLE skill_sets;")?;
    drop(database);

    let failed = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("install"),
            OsString::from("gstack"),
            second.as_os_str().to_owned(),
            missing.as_os_str().to_owned(),
        ],
    );
    assert!(!failed.status.success());
    assert!(stdout(&failed).is_empty());
    let list = run(&home, ["set", "list"]);
    assert!(list.status.success(), "{}", stderr(&list));
    assert!(stdout(&list).is_empty());
    let absent = run(&home, ["show", "beta"]);
    assert!(!absent.status.success());
    assert!(stderr(&absent).contains("No skill named beta"));

    let gamma_one = dir.path().join("gamma one");
    let gamma_two = dir.path().join("gamma two");
    skill(&gamma_one, "gamma", "One")?;
    skill(&gamma_two, "gamma", "Two")?;
    let conflict = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("install"),
            OsString::from("gstack"),
            gamma_one.as_os_str().to_owned(),
            gamma_two.as_os_str().to_owned(),
        ],
    );
    assert!(!conflict.status.success());
    assert!(stdout(&conflict).is_empty());
    assert!(stderr(&conflict).contains("Multiple versions of gamma"));
    assert!(!run(&home, ["show", "gamma"]).status.success());

    let install = || {
        run(
            &home,
            vec![
                OsString::from("set"),
                OsString::from("install"),
                OsString::from("gstack"),
                second.as_os_str().to_owned(),
                first.as_os_str().to_owned(),
                first.as_os_str().to_owned(),
            ],
        )
    };
    let created = install();
    assert!(created.status.success(), "{}", stderr(&created));
    assert_eq!(set_summary(&created), ("gstack".to_owned(), 2));
    let members = set_members(&created);
    assert_eq!(members.len(), 2);
    assert_eq!(members[0], ("alpha".to_owned(), alpha.clone()));
    assert_eq!(members[1].0, "beta");
    let beta = members[1].1.clone();
    uuid::Uuid::parse_str(&beta)?;

    for (skill_name, id) in [("alpha", alpha.as_str()), ("beta", beta.as_str())] {
        assert!(
            environment
                .data
                .join("skills")
                .join(id)
                .join(skill_name)
                .join("references/note.md")
                .is_file()
        );
    }
    assert!(first.join("references/note.md").is_file());
    assert!(second.join("references/note.md").is_file());
    assert!(!is_symlink(&home.join(".agents/skills/alpha")));
    assert!(!home.join(".codex").exists());

    let repeated = install();
    assert!(repeated.status.success(), "{}", stderr(&repeated));
    assert_eq!(stdout(&repeated), stdout(&created));

    let alpha_other = dir.path().join("alpha other");
    skill(&alpha_other, "alpha", "Different alpha")?;
    let expand = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("install"),
            OsString::from("gstack"),
            alpha_other.as_os_str().to_owned(),
        ],
    );
    assert!(!expand.status.success());
    assert!(stdout(&expand).is_empty());
    assert!(stderr(&expand).contains("different version of alpha"));
    let unchanged = run(&home, ["set", "show", "gstack"]);
    assert!(unchanged.status.success(), "{}", stderr(&unchanged));
    assert_eq!(stdout(&unchanged), stdout(&created));
    let alpha_show = run(&home, ["show", "alpha"]);
    assert!(alpha_show.status.success(), "{}", stderr(&alpha_show));
    assert_eq!(
        stdout(&alpha_show)
            .lines()
            .filter(|line| line.starts_with("variant\t"))
            .count(),
        1
    );
    Ok(())
}

#[test]
fn skill_set_install_validates_stored_link_layout_before_registration() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    let alpha_source = dir.path().join("alpha");
    let downloaded = dir.path().join("downloaded");
    skill(&alpha_source, "alpha", "Alpha")?;
    std::os::unix::fs::symlink("references/note.md", alpha_source.join("note-link"))?;
    skill(&downloaded, "beta", "Beta")?;
    std::os::unix::fs::symlink(
        "../downloaded/references/note.md",
        downloaded.join("note-link"),
    )?;
    assert_eq!(
        fs::read_to_string(alpha_source.join("note-link"))?,
        "Keep package files.\n"
    );
    assert_eq!(
        fs::read_to_string(downloaded.join("note-link"))?,
        "Keep package files.\n"
    );

    let environment = Environment::under(home.clone(), None);
    let install = |sources: &[&Path]| {
        let mut args = vec![
            OsString::from("set"),
            OsString::from("install"),
            OsString::from("gstack"),
        ];
        args.extend(sources.iter().map(|source| source.as_os_str().to_owned()));
        run(&home, args)
    };

    let refused = install(&[&alpha_source, &downloaded]);
    assert!(!refused.status.success());
    assert!(stdout(&refused).is_empty());
    let error = stderr(&refused);
    assert!(
        error.contains("Could not prepare beta for storage"),
        "{error}"
    );
    assert!(error.contains("note-link"), "{error}");
    let list = run(&home, ["set", "list"]);
    assert!(list.status.success(), "{}", stderr(&list));
    assert!(stdout(&list).is_empty());
    let database = rusqlite::Connection::open(environment.data.join("library.sqlite3"))?;
    let registered: i64 = database.query_row(
        "SELECT COUNT(*) FROM variants WHERE name IN ('alpha', 'beta')",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(registered, 0);
    drop(database);
    assert_eq!(fs::read_dir(environment.data.join("skills"))?.count(), 0);

    let beta_source = dir.path().join("beta");
    fs::rename(&downloaded, &beta_source)?;
    fs::remove_file(beta_source.join("note-link"))?;
    std::os::unix::fs::symlink("../beta/references/note.md", beta_source.join("note-link"))?;
    let created = install(&[&alpha_source, &beta_source]);
    assert!(created.status.success(), "{}", stderr(&created));
    assert_eq!(set_summary(&created), ("gstack".to_owned(), 2));
    let members = set_members(&created);
    assert_eq!(members.len(), 2);
    let alpha = members
        .iter()
        .find(|(name, _)| name == "alpha")
        .expect("alpha member")
        .1
        .clone();
    let beta = members
        .iter()
        .find(|(name, _)| name == "beta")
        .expect("beta member")
        .1
        .clone();
    for (id, name, target) in [
        (&alpha, "alpha", "references/note.md"),
        (&beta, "beta", "../beta/references/note.md"),
    ] {
        let link = environment
            .data
            .join("skills")
            .join(id)
            .join(name)
            .join("note-link");
        assert_eq!(fs::read_link(&link)?, Path::new(target));
        assert_eq!(fs::read_to_string(&link)?, "Keep package files.\n");
    }
    assert_eq!(fs::read_dir(environment.data.join("skills"))?.count(), 2);
    Ok(())
}

#[test]
fn skill_set_membership_survives_reopen_and_tracks_deletion() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    fs::create_dir_all(home.join(".codex"))?;
    fs::create_dir_all(home.join(".agents/skills"))?;
    let alpha_source = dir.path().join("alpha");
    let beta_source = dir.path().join("beta");
    skill(&alpha_source, "alpha", "Alpha version")?;
    skill(&beta_source, "beta", "Beta version")?;
    let (_, alpha) = identity(&run(
        &home,
        vec![
            OsString::from("install"),
            OsString::from("--"),
            alpha_source.as_os_str().to_owned(),
        ],
    ))?;
    let (_, beta) = identity(&run(
        &home,
        vec![
            OsString::from("install"),
            OsString::from("--"),
            beta_source.as_os_str().to_owned(),
        ],
    ))?;
    let environment = Environment::under(home.clone(), None);

    for name in ["one", "two", "three", "four"] {
        let created = run(&home, ["set", "create", name]);
        assert!(created.status.success(), "{}", stderr(&created));
        assert_eq!(set_summary(&created), (name.to_owned(), 0));
    }
    let duplicate = run(&home, ["set", "create", "one"]);
    assert!(!duplicate.status.success());
    assert!(stdout(&duplicate).is_empty());
    assert!(stderr(&duplicate).contains("already exists"));
    let invalid = run(&home, ["set", "create", "Bad_Name"]);
    assert!(!invalid.status.success());
    assert!(stdout(&invalid).is_empty());
    assert!(stderr(&invalid).contains("Invalid skill set name"));

    let added = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("add"),
            OsString::from("one"),
            OsString::from(&alpha),
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    assert_eq!(set_summary(&added), ("one".to_owned(), 1));
    assert_eq!(
        set_members(&added),
        vec![("alpha".to_owned(), alpha.clone())]
    );
    let one_text = stdout(&added);
    let repeated = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("add"),
            OsString::from("one"),
            OsString::from(&alpha),
        ],
    );
    assert!(repeated.status.success(), "{}", stderr(&repeated));
    assert_eq!(stdout(&repeated), one_text);

    let two = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("add"),
            OsString::from("two"),
            OsString::from(&alpha),
            OsString::from(&beta),
        ],
    );
    assert!(two.status.success(), "{}", stderr(&two));
    assert_eq!(set_summary(&two), ("two".to_owned(), 2));
    assert_eq!(
        set_members(&two),
        vec![
            ("alpha".to_owned(), alpha.clone()),
            ("beta".to_owned(), beta.clone())
        ]
    );
    let three = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("add"),
            OsString::from("three"),
            OsString::from(&beta),
            OsString::from(&alpha),
        ],
    );
    assert!(three.status.success(), "{}", stderr(&three));
    assert_eq!(set_summary(&three), ("three".to_owned(), 2));
    assert_eq!(set_members(&three), set_members(&two));
    let four = run(&home, ["set", "show", "four"]);
    assert!(four.status.success(), "{}", stderr(&four));
    assert_eq!(set_summary(&four), ("four".to_owned(), 0));
    assert!(set_members(&four).is_empty());

    let alpha_two_source = dir.path().join("alpha two");
    skill(&alpha_two_source, "alpha", "Second alpha")?;
    let (_, alpha_two) = identity(&run(
        &home,
        vec![
            OsString::from("install"),
            OsString::from("--"),
            alpha_two_source.as_os_str().to_owned(),
        ],
    ))?;
    assert_ne!(alpha, alpha_two);
    let conflict = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("add"),
            OsString::from("one"),
            OsString::from(&alpha_two),
        ],
    );
    assert!(!conflict.status.success());
    assert!(stdout(&conflict).is_empty());
    assert!(stderr(&conflict).contains("different version of alpha"));
    assert_eq!(stdout(&run(&home, ["set", "show", "one"])), one_text);

    let unknown = "00000000-0000-0000-0000-000000000000";
    let failed = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("add"),
            OsString::from("four"),
            OsString::from(&beta),
            OsString::from(unknown),
        ],
    );
    assert!(!failed.status.success());
    assert!(stdout(&failed).is_empty());
    assert!(stderr(&failed).contains("No usable library version"));
    let four = run(&home, ["set", "show", "four"]);
    assert!(four.status.success(), "{}", stderr(&four));
    assert_eq!(set_summary(&four), ("four".to_owned(), 0));
    assert!(set_members(&four).is_empty());

    let seeded = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("add"),
            OsString::from("four"),
            OsString::from(&beta),
        ],
    );
    assert!(seeded.status.success(), "{}", stderr(&seeded));
    let failed = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("remove"),
            OsString::from("four"),
            OsString::from("beta"),
            OsString::from("nope"),
        ],
    );
    assert!(!failed.status.success());
    assert!(stdout(&failed).is_empty());
    assert!(
        stderr(&failed).contains("has no member named nope"),
        "{}",
        stderr(&failed)
    );
    let four = run(&home, ["set", "show", "four"]);
    assert!(four.status.success(), "{}", stderr(&four));
    assert_eq!(set_summary(&four), ("four".to_owned(), 1));
    assert_eq!(set_members(&four), vec![("beta".to_owned(), beta.clone())]);

    let preview = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("variant"),
            OsString::from(&alpha),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(preview.status.success(), "{}", stderr(&preview));
    let token = confirm(&preview);
    let applied = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("--apply"),
            OsString::from(&token),
            OsString::from("--"),
            OsString::from("variant"),
            OsString::from(&alpha),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(applied.status.success(), "{}", stderr(&applied));
    assert!(stdout(&applied).contains("changed\t1"));
    let link = home.join(".agents/skills/alpha");
    let stored = environment.data.join("skills").join(&alpha).join("alpha");
    assert!(is_symlink(&link));
    assert!(stored.join("SKILL.md").is_file());

    let removed = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("remove"),
            OsString::from("three"),
            OsString::from("alpha"),
        ],
    );
    assert!(removed.status.success(), "{}", stderr(&removed));
    assert_eq!(set_summary(&removed), ("three".to_owned(), 1));
    assert_eq!(
        set_members(&removed),
        vec![("beta".to_owned(), beta.clone())]
    );
    assert!(is_symlink(&link));
    assert!(stored.is_dir());

    let deleted = run(&home, ["set", "delete", "three"]);
    assert!(deleted.status.success(), "{}", stderr(&deleted));
    assert_eq!(stdout(&deleted), "deleted\tthree\n");
    assert!(is_symlink(&link));
    assert!(stored.is_dir());
    let gone = run(&home, ["set", "show", "three"]);
    assert!(!gone.status.success());
    assert!(stderr(&gone).contains("No skill set named three"));

    let preview = run(
        &home,
        vec![
            OsString::from("delete"),
            OsString::from("variant"),
            OsString::from(&alpha),
        ],
    );
    assert!(preview.status.success(), "{}", stderr(&preview));
    let token = confirm(&preview);
    let deleted = run(
        &home,
        vec![
            OsString::from("delete"),
            OsString::from("variant"),
            OsString::from("--apply"),
            OsString::from(&token),
            OsString::from("--"),
            OsString::from(&alpha),
        ],
    );
    assert!(deleted.status.success(), "{}", stderr(&deleted));
    assert!(stdout(&deleted).contains("changed\t2"));
    assert!(!is_symlink(&link));
    assert!(!stored.exists());

    let database = rusqlite::Connection::open(environment.data.join("library.sqlite3"))?;
    let remaining: i64 = database.query_row(
        "SELECT COUNT(*) FROM skill_set_members WHERE variant_id = ?",
        [alpha.as_str()],
        |row| row.get(0),
    )?;
    assert_eq!(remaining, 0);

    let one = run(&home, ["set", "show", "one"]);
    assert!(one.status.success(), "{}", stderr(&one));
    assert_eq!(set_summary(&one), ("one".to_owned(), 0));
    assert!(set_members(&one).is_empty());
    let two = run(&home, ["set", "show", "two"]);
    assert!(two.status.success(), "{}", stderr(&two));
    assert_eq!(set_summary(&two), ("two".to_owned(), 1));
    assert_eq!(set_members(&two), vec![("beta".to_owned(), beta.clone())]);
    let alpha_show = run(&home, ["show", "alpha"]);
    assert!(alpha_show.status.success(), "{}", stderr(&alpha_show));
    assert_eq!(
        stdout(&alpha_show)
            .lines()
            .filter(|line| line.starts_with("variant\t"))
            .count(),
        1
    );

    let refused = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("add"),
            OsString::from("one"),
            OsString::from(&alpha),
        ],
    );
    assert!(!refused.status.success());
    assert!(stdout(&refused).is_empty());
    assert!(stderr(&refused).contains("No usable library version"));
    let one = run(&home, ["set", "show", "one"]);
    assert!(one.status.success(), "{}", stderr(&one));
    assert_eq!(set_summary(&one), ("one".to_owned(), 0));
    Ok(())
}

#[test]
fn skill_set_deploy_pins_versions_and_rechecks_membership() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    fs::create_dir_all(home.join(".codex"))?;
    fs::create_dir_all(home.join(".agents/skills"))?;
    let alpha_one_source = dir.path().join("alpha one");
    let alpha_two_source = dir.path().join("alpha two");
    let beta_source = dir.path().join("beta");
    let gamma_source = dir.path().join("gamma");
    skill(&alpha_one_source, "alpha", "First alpha")?;
    skill(&alpha_two_source, "alpha", "Second alpha")?;
    skill(&beta_source, "beta", "Beta")?;
    skill(&gamma_source, "gamma", "Gamma")?;
    let install = |source: &Path| -> Result<String> {
        let (_, id) = identity(&run(
            &home,
            vec![
                OsString::from("install"),
                OsString::from("--"),
                source.as_os_str().to_owned(),
            ],
        ))?;
        Ok(id)
    };
    let alpha_one = install(&alpha_one_source)?;
    let alpha_two = install(&alpha_two_source)?;
    let beta = install(&beta_source)?;
    let gamma = install(&gamma_source)?;
    assert_ne!(alpha_one, alpha_two);
    let environment = Environment::under(home.clone(), None);
    let data = environment.data.canonicalize()?;
    let alpha_link = home.join(".agents/skills/alpha");
    let beta_link = home.join(".agents/skills/beta");
    let gamma_link = home.join(".agents/skills/gamma");

    let created = run(&home, ["set", "create", "gstack"]);
    assert!(created.status.success(), "{}", stderr(&created));
    let added = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("add"),
            OsString::from("gstack"),
            OsString::from(&alpha_one),
            OsString::from(&beta),
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));

    let gamma_preview = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("variant"),
            OsString::from(&gamma),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(gamma_preview.status.success(), "{}", stderr(&gamma_preview));
    let token = confirm(&gamma_preview);
    let gamma_applied = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("--apply"),
            OsString::from(&token),
            OsString::from("--"),
            OsString::from("variant"),
            OsString::from(&gamma),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(gamma_applied.status.success(), "{}", stderr(&gamma_applied));
    assert!(is_symlink(&gamma_link));

    let first = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("set"),
            OsString::from("gstack"),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(first.status.success(), "{}", stderr(&first));
    let first_links: Vec<String> = stdout(&first)
        .lines()
        .filter(|line| line.starts_with("link\t"))
        .map(str::to_owned)
        .collect();
    assert_eq!(first_links.len(), 2);
    let first_token = confirm(&first);
    assert!(!is_symlink(&alpha_link));
    assert!(!is_symlink(&beta_link));

    let added = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("add"),
            OsString::from("gstack"),
            OsString::from(&gamma),
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    assert_eq!(set_summary(&added), ("gstack".to_owned(), 3));
    let changed = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("set"),
            OsString::from("gstack"),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(changed.status.success(), "{}", stderr(&changed));
    let changed_links: Vec<String> = stdout(&changed)
        .lines()
        .filter(|line| line.starts_with("link\t"))
        .map(str::to_owned)
        .collect();
    assert_eq!(changed_links, first_links);
    let changed_token = confirm(&changed);
    assert_ne!(changed_token, first_token);

    let stale = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("--apply"),
            OsString::from(&first_token),
            OsString::from("--"),
            OsString::from("set"),
            OsString::from("gstack"),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(!stale.status.success());
    assert!(stderr(&stale).contains("Preview changed"));
    assert!(!is_symlink(&alpha_link));
    assert!(!is_symlink(&beta_link));

    let applied = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("--apply"),
            OsString::from(&changed_token),
            OsString::from("--"),
            OsString::from("set"),
            OsString::from("gstack"),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(applied.status.success(), "{}", stderr(&applied));
    assert!(stdout(&applied).contains("changed\t2"));
    assert_eq!(
        fs::read_link(&alpha_link)?,
        data.join("skills").join(&alpha_one).join("alpha")
    );
    assert!(is_symlink(&beta_link));

    let preview = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("variant"),
            OsString::from(&alpha_two),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(preview.status.success(), "{}", stderr(&preview));
    let token = confirm(&preview);
    let switched = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("--apply"),
            OsString::from(&token),
            OsString::from("--"),
            OsString::from("variant"),
            OsString::from(&alpha_two),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(switched.status.success(), "{}", stderr(&switched));
    assert_eq!(
        fs::read_link(&alpha_link)?,
        data.join("skills").join(&alpha_two).join("alpha")
    );

    let unmanaged = home.join(".codex/skills/beta");
    skill(&unmanaged, "beta", "Unmanaged beta")?;
    let unmanaged_document = fs::read(unmanaged.join("SKILL.md"))?;

    let disable = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("disable"),
            OsString::from("set"),
            OsString::from("gstack"),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(disable.status.success(), "{}", stderr(&disable));
    assert!(!stderr(&disable).contains("external copy"));
    let disable_text = stdout(&disable);
    let disable_links: Vec<&str> = disable_text
        .lines()
        .filter(|line| line.starts_with("link\t"))
        .collect();
    assert_eq!(disable_links.len(), 2);
    let disable_token = confirm(&disable);
    let disabled = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("disable"),
            OsString::from("--apply"),
            OsString::from(&disable_token),
            OsString::from("--"),
            OsString::from("set"),
            OsString::from("gstack"),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(disabled.status.success(), "{}", stderr(&disabled));
    assert!(stdout(&disabled).contains("changed\t2"));
    assert!(!is_symlink(&beta_link));
    assert!(!is_symlink(&gamma_link));
    assert_eq!(
        fs::read_link(&alpha_link)?,
        data.join("skills").join(&alpha_two).join("alpha")
    );
    assert_eq!(fs::read(unmanaged.join("SKILL.md"))?, unmanaged_document);
    let idle = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("disable"),
            OsString::from("set"),
            OsString::from("gstack"),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(idle.status.success(), "{}", stderr(&idle));
    assert!(stdout(&idle).contains("changed\t0"));
    assert!(!stdout(&idle).contains("confirm\t"));
    assert!(stderr(&idle).is_empty());

    let created = run(&home, ["set", "create", "empty"]);
    assert!(created.status.success(), "{}", stderr(&created));
    let empty = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("set"),
            OsString::from("empty"),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(!empty.status.success());
    assert!(stdout(&empty).is_empty());
    assert!(stderr(&empty).contains("has no members"));
    let unknown = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("set"),
            OsString::from("nope"),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(!unknown.status.success());
    assert!(stdout(&unknown).is_empty());
    assert!(stderr(&unknown).contains("No skill set named nope"));

    let blocked_source = dir.path().join("blocked source");
    let free_source = dir.path().join("free source");
    skill(&blocked_source, "blocked", "Library blocked")?;
    skill(&free_source, "free", "Free")?;
    let blocked = install(&blocked_source)?;
    let free = install(&free_source)?;
    let external = home.join(".agents/skills/blocked");
    skill(&external, "blocked", "External blocked")?;
    let created = run(&home, ["set", "create", "mixed"]);
    assert!(created.status.success(), "{}", stderr(&created));
    let added = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("add"),
            OsString::from("mixed"),
            OsString::from(&blocked),
            OsString::from(&free),
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let mixed = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("set"),
            OsString::from("mixed"),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(mixed.status.success(), "{}", stderr(&mixed));
    assert!(stdout(&mixed).contains("link\tenable\tfree"));
    assert!(!stdout(&mixed).contains("link\tenable\tblocked"));
    assert!(stderr(&mixed).contains("already has an external skill"));
    let mixed_token = confirm(&mixed);
    let partial = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("--apply"),
            OsString::from(&mixed_token),
            OsString::from("--"),
            OsString::from("set"),
            OsString::from("mixed"),
            OsString::from("tool"),
            OsString::from("Codex"),
        ],
    );
    assert!(!partial.status.success());
    assert!(stdout(&partial).contains("changed\t1"));
    assert!(stderr(&partial).contains("Some changes failed"));
    assert!(!is_symlink(&external));
    assert!(external.join("SKILL.md").is_file());
    assert!(is_symlink(&home.join(".agents/skills/free")));

    let all = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("set"),
            OsString::from("gstack"),
            OsString::from("all"),
        ],
    );
    assert!(all.status.success(), "{}", stderr(&all));
    assert!(stdout(&all).contains("link\t"));
    confirm(&all);

    let extra = run(
        &home,
        vec![
            OsString::from("deploy"),
            OsString::from("enable"),
            OsString::from("set"),
            OsString::from("gstack"),
            OsString::from("tool"),
            OsString::from("Codex"),
            OsString::from("extra"),
        ],
    );
    assert!(!extra.status.success());
    assert!(stdout(&extra).is_empty());
    assert!(stderr(&extra).contains("Expected a skill set name followed by one target"));
    Ok(())
}

#[test]
fn skill_set_deploy_reports_committed_cleanup_pending() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    fs::create_dir_all(home.join(".codex"))?;
    fs::create_dir_all(home.join(".agents/skills"))?;
    let source = dir.path().join("alpha");
    skill(&source, "alpha", "Alpha")?;
    let (_, alpha) = identity(&run(
        &home,
        vec![
            OsString::from("install"),
            OsString::from("--"),
            source.as_os_str().to_owned(),
        ],
    ))?;
    let created = run(&home, ["set", "create", "one"]);
    assert!(created.status.success(), "{}", stderr(&created));
    let added = run(
        &home,
        vec![
            OsString::from("set"),
            OsString::from("add"),
            OsString::from("one"),
            OsString::from(&alpha),
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let environment = Environment::under(home.clone(), None);
    let database_path = environment.data.join("library.sqlite3");
    let link = home.join(".agents/skills/alpha");
    let interrupt = || -> Result<()> {
        let database = rusqlite::Connection::open(&database_path)?;
        database.execute_batch(
            "CREATE TRIGGER interrupt_cleanup BEFORE INSERT ON staging_cleanup
             BEGIN SELECT RAISE(ABORT, 'test cleanup interruption'); END;",
        )?;
        Ok(())
    };
    let resume = || -> Result<()> {
        let database = rusqlite::Connection::open(&database_path)?;
        database.execute_batch("DROP TRIGGER interrupt_cleanup;")?;
        Ok(())
    };
    let pending_path = |output: &Output| -> String {
        let text = stderr(output);
        let field = text
            .lines()
            .find_map(|line| line.strip_prefix("pending-cleanup\t"))
            .expect("pending cleanup line")
            .split('\t')
            .next()
            .expect("pending cleanup path");
        field
            .strip_prefix("$'")
            .and_then(|field| field.strip_suffix('\''))
            .expect("escaped path")
            .to_owned()
    };
    let deploy = |enable: bool, apply: Option<&str>| {
        let mut args = vec![OsString::from("deploy")];
        args.push(OsString::from(if enable { "enable" } else { "disable" }));
        if let Some(token) = apply {
            args.push(OsString::from("--apply"));
            args.push(OsString::from(token));
            args.push(OsString::from("--"));
        }
        args.extend([
            OsString::from("set"),
            OsString::from("one"),
            OsString::from("tool"),
            OsString::from("Codex"),
        ]);
        run(&home, args)
    };

    let enable_preview = deploy(true, None);
    assert!(
        enable_preview.status.success(),
        "{}",
        stderr(&enable_preview)
    );
    let enable_token = confirm(&enable_preview);
    interrupt()?;
    let enabled = deploy(true, Some(enable_token.as_str()));
    assert!(enabled.status.success(), "{}", stderr(&enabled));
    assert!(stdout(&enabled).contains("changed\t1"));
    assert!(!stderr(&enabled).contains("note\t"));
    assert!(stderr(&enabled).contains("Deployment is awaiting staging cleanup"));
    assert!(stderr(&enabled).contains("test cleanup interruption"));
    assert!(is_symlink(&link));
    let enable_staging = pending_path(&enabled);
    assert!(enable_staging.contains(".skilldock-"), "{enable_staging}");
    resume()?;

    let disable_preview = deploy(false, None);
    assert!(
        disable_preview.status.success(),
        "{}",
        stderr(&disable_preview)
    );
    assert!(!Path::new(&enable_staging).exists());
    let disable_token = confirm(&disable_preview);
    interrupt()?;
    let disabled = deploy(false, Some(disable_token.as_str()));
    assert!(disabled.status.success(), "{}", stderr(&disabled));
    assert!(stdout(&disabled).contains("changed\t1"));
    assert!(!stderr(&disabled).contains("note\t"));
    assert!(stderr(&disabled).contains("Deployment is awaiting staging cleanup"));
    assert!(stderr(&disabled).contains("test cleanup interruption"));
    assert!(!is_symlink(&link));
    let disable_staging = pending_path(&disabled);
    assert!(disable_staging.contains(".skilldock-"), "{disable_staging}");
    resume()?;

    let recovered = deploy(false, None);
    assert!(recovered.status.success(), "{}", stderr(&recovered));
    assert!(!Path::new(&disable_staging).exists());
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
