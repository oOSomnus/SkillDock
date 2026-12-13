use std::{
    borrow::Cow,
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fmt::Debug,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Result, anyhow, bail};
use skilldock::{
    discovery::{Diagnostic, Environment},
    i18n::Language,
    library::{
        Choice, DeleteTarget, Entry, Library, LinkPlan, PackageContents, PackageItemKind,
        PackageSource, Report, SkillSet, Snapshot,
    },
};

const DOCUMENT_LIMIT: u64 = 8 * 1024 * 1024;
const ROOT_USAGE: &str = "Usage: skilldock <command> [arguments]\n       skilldock [--help|-h]\n       skilldock help [<command>...]";

#[derive(Clone, Copy, Eq, PartialEq)]
enum Action {
    Status,
    List,
    Show,
    Install,
    Import,
    FilesList,
    FilesInfo,
    FilesRead,
    FilesWrite,
    ToolsList,
    ToolsAdd,
    DeployEnable,
    DeployDisable,
    SetList,
    SetShow,
    SetCreate,
    SetInstall,
    SetAdd,
    SetRemove,
    SetDelete,
    MigrateSuggested,
    MigrateSources,
    MigrateHistory,
    MigrateRestore,
    MigrateSkip,
    Delete,
}

struct Command {
    name: &'static str,
    summary: &'static str,
    usage: &'static str,
    details: &'static str,
    action: Option<Action>,
    children: &'static [Command],
}

const fn leaf(
    name: &'static str,
    summary: &'static str,
    usage: &'static str,
    details: &'static str,
    action: Action,
) -> Command {
    Command {
        name,
        summary,
        usage,
        details,
        action: Some(action),
        children: &[],
    }
}

const fn group(
    name: &'static str,
    summary: &'static str,
    usage: &'static str,
    children: &'static [Command],
) -> Command {
    Command {
        name,
        summary,
        usage,
        details: "",
        action: None,
        children,
    }
}

static FILES: [Command; 4] = [
    leaf(
        "list",
        "List package files in display order.",
        "skilldock files list [--] <selector>",
        "Selector: `variant <version-id>` or `source <absolute-source>`.\nPrints one `file` row per entry in display order. File warnings go to stderr.",
        Action::FilesList,
    ),
    leaf(
        "info",
        "Show size, kind, editability, and revision.",
        "skilldock files info [--] <selector> <member>",
        "Selector: `variant <version-id>` or `source <absolute-source>`.\nMember is the package-relative path shown by `files list`.\nPrints size, `text`, `binary`, or `too-large`, editability, and the text revision.",
        Action::FilesInfo,
    ),
    leaf(
        "read",
        "Stream exact file bytes to stdout.",
        "skilldock files read [--] <selector> <member>",
        "Writes exact file bytes to stdout with no headers.\nRedirect the output for binary files or attachments.",
        Action::FilesRead,
    ),
    leaf(
        "write",
        "Replace an existing editable text file.",
        "skilldock files write [--] <version-id> <member> <revision>",
        "Reads replacement UTF-8 from stdin (at most 8 MiB).\nUse the revision from `files info`; a changed file is rejected.\nOnly existing editable text files in library versions can be written.",
        Action::FilesWrite,
    ),
];

static TOOLS: [Command; 2] = [
    leaf(
        "list",
        "Show known tools and skill directories.",
        "skilldock tools list",
        "Prints `tool` rows with detection and deploy-target state,\nthen `root` rows with availability, blockage, and readers.",
        Action::ToolsList,
    ),
    leaf(
        "add",
        "Register a skills directory for a tool.",
        "skilldock tools add [--] <tool-name> <directory>",
        "Registers a user-level skills directory for the given tool name.\nThe directory is canonicalized and scanned on later commands.",
        Action::ToolsAdd,
    ),
];

static DEPLOY: [Command; 2] = [
    leaf(
        "enable",
        "Link a version, set, or skill names into tools.",
        "skilldock deploy enable [--apply <token>] [--] variant <version-id> <target>\nskilldock deploy enable [--apply <token>] [--] set <name> <target>\nskilldock deploy enable [--apply <token>] [--] skills <target> <skill-name>...",
        "<target> is `all` or `tool <tool-name>`.\nWithout --apply, prints link rows and a confirm token when changes are possible;\nwarnings go to stderr. Apply with the printed token after reviewing.\nA set deploys exactly the versions it stores. Bulk enable only chooses a single readable version and reports ambiguity instead of guessing.",
        Action::DeployEnable,
    ),
    leaf(
        "disable",
        "Remove managed links from tools.",
        "skilldock deploy disable [--apply <token>] [--] variant <version-id> <target>\nskilldock deploy disable [--apply <token>] [--] set <name> <target>\nskilldock deploy disable [--apply <token>] [--] skills <target> <skill-name>...",
        "<target> is `all` or `tool <tool-name>`.\nWithout --apply, prints link rows and a confirm token when changes are possible;\nwarnings go to stderr. Disabling keeps the library copy. A set only removes links that still point at its stored versions.",
        Action::DeployDisable,
    ),
];

static SETS: [Command; 7] = [
    leaf(
        "list",
        "List skill sets and their member counts.",
        "skilldock set list",
        "Prints one `set` row per skill set with its name and member count.",
        Action::SetList,
    ),
    leaf(
        "show",
        "Show the versions a skill set stores.",
        "skilldock set show [--] <name>",
        "Prints the `set` row, then one `member` row per skill name and version ID.",
        Action::SetShow,
    ),
    leaf(
        "create",
        "Create an empty skill set.",
        "skilldock set create [--] <name>",
        "Creates a skill set with no members. Names use lowercase letters, digits and\nsingle interior hyphens (1–64 bytes).",
        Action::SetCreate,
    ),
    leaf(
        "install",
        "Install local packages into a skill set.",
        "skilldock set install [--] <name> <directory>...",
        "Installs each local package directory into the library and adds its chosen\nversion to the skill set, creating the set when needed. Sources and tool links\nstay unchanged. Installing the same package again reuses its version.",
        Action::SetInstall,
    ),
    leaf(
        "add",
        "Add installed versions to a skill set.",
        "skilldock set add [--] <name> <version-id>...",
        "Adds the exact library versions listed. Find IDs with `skilldock show <skill-name>`.\nA skill name can appear once in a set; adding another version is refused until\nthe existing member is removed.",
        Action::SetAdd,
    ),
    leaf(
        "remove",
        "Remove skills from a skill set.",
        "skilldock set remove [--] <name> <skill-name>...",
        "Removes members by skill name. Skills, library versions, and tool links stay\nunchanged. Removing the last member leaves an empty set.",
        Action::SetRemove,
    ),
    leaf(
        "delete",
        "Delete a skill set without touching its skills.",
        "skilldock set delete [--] <name>",
        "Deletes the set and its member records. Library versions, skill files, and\ntool links stay unchanged.",
        Action::SetDelete,
    ),
];

static MIGRATE: [Command; 5] = [
    leaf(
        "suggested",
        "Preview or apply skills that are safe to migrate.",
        "skilldock migrate suggested [--apply <token>]",
        "Selects only conflict-free sources that are safe to migrate,\nkeeping each source's own version. Completes the first run when there are selections.\nWithout --apply, previews rows and prints a confirm token.",
        Action::MigrateSuggested,
    ),
    leaf(
        "sources",
        "Choose exact sources and a version to migrate.",
        "skilldock migrate sources [--apply <token>] [--use-variant <version-id> | --use-source <absolute-source>] [--] <absolute-source>...",
        "Migrates the exact adoptable source paths listed. Duplicates are removed.\nBy default each source keeps its own version; a shared choice requires every\nselected source to have the chosen version's skill name.\nWithout --apply, previews rows and prints a confirm token.",
        Action::MigrateSources,
    ),
    leaf(
        "history",
        "List restorable migration backups.",
        "skilldock migrate history",
        "Prints `backup` rows newest first.\nOriginal paths can be restored until another file occupies them.",
        Action::MigrateHistory,
    ),
    leaf(
        "restore",
        "Put a migration original back.",
        "skilldock migrate restore [--apply <token>] [--] <backup-id>",
        "Puts a migration original back and removes its backup record.\nThe backup survives if the destination is now occupied.\nWithout --apply, previews a `restore` row and prints a confirm token.",
        Action::MigrateRestore,
    ),
    leaf(
        "skip",
        "Mark the first scan as reviewed without migrating.",
        "skilldock migrate skip",
        "Marks the first scan as reviewed without migrating anything.\nDiscovered skills remain available for later migration.",
        Action::MigrateSkip,
    ),
];

static ROOT: [Command; 11] = [
    leaf(
        "status",
        "Show first-run state and pending migrations.",
        "skilldock status",
        "Prints `first-run` and `pending-migrations` rows.\nScan warnings go to stderr.",
        Action::Status,
    ),
    leaf(
        "list",
        "List skills in the library and discovered directories.",
        "skilldock list [--] [<query>]",
        "Prints one `skill` row per group: name, conflict, version count,\nsource count, and description. The optional query matches names and\ndescriptions case-insensitively.",
        Action::List,
    ),
    leaf(
        "show",
        "Show one skill's versions, sources, and warnings.",
        "skilldock show [--] <skill-name>",
        "Prints the skill row, then `variant` and `source` rows.\nWarnings go to stderr as `source-warning`.",
        Action::Show,
    ),
    leaf(
        "install",
        "Copy a local skill package directory into the library.",
        "skilldock install [--] <directory>",
        "Pass the single package directory that contains SKILL.md at its root.\nKeep scripts, references, and assets that belong to the package.\nThe command copies the package into the library without migration or tool\nactivation and prints the skill name and version ID separated by a tab.\nInstalling the same package again returns its existing ID.",
        Action::Install,
    ),
    leaf(
        "import",
        "Copy a discovered source into the library without moving it.",
        "skilldock import [--] <absolute-source>",
        "Run `skilldock list` to find the skill name, then `skilldock show <skill-name>`\nto get the source path. Copies an adoptable source into the library. The original\nsource and tool installation stay in place. Prints the skill name and version ID.",
        Action::Import,
    ),
    group(
        "files",
        "Browse, read, and edit files in a package.",
        "skilldock files <command> [arguments]",
        &FILES,
    ),
    group(
        "tools",
        "List tools and skill directories, or register one.",
        "skilldock tools <command> [arguments]",
        &TOOLS,
    ),
    group(
        "deploy",
        "Preview or apply links for a skill version.",
        "skilldock deploy <command> [arguments]",
        &DEPLOY,
    ),
    group(
        "set",
        "Manage named groups of library versions.",
        "skilldock set <command> [arguments]",
        &SETS,
    ),
    group(
        "migrate",
        "Migrate discovered skills; inspect or restore backups.",
        "skilldock migrate <command> [arguments]",
        &MIGRATE,
    ),
    leaf(
        "delete",
        "Preview or permanently delete a version or source.",
        "skilldock delete [--apply <token>] [--] variant <version-id>\nskilldock delete [--apply <token>] [--] source <absolute-source>",
        "Deletes a library version and its managed links, or one unmanaged source.\nManaged links to a source must be disabled first. A deleted library version is\nalso removed from every skill set. Migration backups are not removed.\nDeletion is permanent; disabling links keeps library content.\nWithout --apply, previews rows and prints a confirm token.",
        Action::Delete,
    ),
];

pub fn run(command: &OsStr, args: impl Iterator<Item = OsString>) -> Result<()> {
    let args = args.collect::<Vec<_>>();
    let Some(name) = command.to_str() else {
        return Err(invalid(None));
    };
    match name {
        "-h" | "--help" if args.is_empty() => print_root_help(),
        "help" => print_help_path(&args),
        "-h" | "--help" => Err(invalid(None)),
        _ => {
            let Some(command) = ROOT.iter().find(|item| item.name == name) else {
                return Err(invalid(None));
            };
            dispatch(command, args)
        }
    }
}

fn dispatch(command: &Command, args: Vec<OsString>) -> Result<()> {
    if command.children.is_empty() {
        return run_leaf(command, args);
    }
    if args.is_empty() || (args.len() == 1 && is_help_flag(&args[0])) {
        return print_help(command);
    }
    let Some(child) = command
        .children
        .iter()
        .find(|item| args[0].to_str() == Some(item.name))
    else {
        return Err(invalid(Some(command)));
    };
    run_leaf(child, args[1..].to_vec())
}

fn run_leaf(command: &Command, args: Vec<OsString>) -> Result<()> {
    let action = command.action.expect("leaf command");
    if action == Action::Install {
        if args.len() == 1 && is_help_flag(&args[0]) {
            return print_help(command);
        }
    } else if help_requested(&args) {
        return print_help(command);
    }
    match action {
        Action::Status => {
            require_no_operands(command, parse_operands(command, args)?)?;
            let library = open()?;
            let snapshot = library.snapshot()?;
            print_scan_warnings(&snapshot.scan.diagnostics);
            println!("first-run\t{}", snapshot.first_run);
            println!("pending-migrations\t{}", snapshot.pending_migration_count());
            Ok(())
        }
        Action::List => command_list(command, parse_operands(command, args)?),
        Action::Show => command_show(command, parse_operands(command, args)?),
        Action::Install => command_install(command, args),
        Action::Import => command_import(command, parse_operands(command, args)?),
        Action::FilesList | Action::FilesInfo | Action::FilesRead => {
            command_files(command, action, parse_operands(command, args)?)
        }
        Action::FilesWrite => command_files_write(command, parse_operands(command, args)?),
        Action::ToolsList => {
            require_no_operands(command, parse_operands(command, args)?)?;
            command_tools_list()
        }
        Action::ToolsAdd => command_tools_add(command, parse_operands(command, args)?),
        Action::DeployEnable | Action::DeployDisable => {
            command_deploy(command, action == Action::DeployEnable, args)
        }
        Action::SetList => {
            require_no_operands(command, parse_operands(command, args)?)?;
            command_set_list()
        }
        Action::SetShow => command_set_show(command, parse_operands(command, args)?),
        Action::SetCreate => command_set_create(command, parse_operands(command, args)?),
        Action::SetInstall => command_set_install(command, args),
        Action::SetAdd => command_set_add(command, parse_operands(command, args)?),
        Action::SetRemove => command_set_remove(command, parse_operands(command, args)?),
        Action::SetDelete => command_set_delete(command, parse_operands(command, args)?),
        Action::MigrateSuggested | Action::MigrateSources => {
            command_migrate(command, action == Action::MigrateSuggested, args)
        }
        Action::MigrateHistory => {
            require_no_operands(command, parse_operands(command, args)?)?;
            command_migrate_history()
        }
        Action::MigrateRestore => command_migrate_restore(command, args),
        Action::MigrateSkip => {
            require_no_operands(command, parse_operands(command, args)?)?;
            open()?.finish_first_run()
        }
        Action::Delete => command_delete(command, args),
    }
}

// ---------------------------------------------------------------------------
// Help and argument syntax

fn print_root_help() -> Result<()> {
    let mut output = format!("{ROOT_USAGE}\n\nCommands:\n");
    for command in &ROOT {
        output.push_str(&format!("  {:<9} {}\n", command.name, command.summary));
    }
    output.push_str("\nStart with `skilldock list`; use `skilldock <command> -h` for details.\n");
    io::stdout().lock().write_all(output.as_bytes())?;
    Ok(())
}

fn print_help(command: &Command) -> Result<()> {
    io::stdout()
        .lock()
        .write_all(help_text(command).as_bytes())?;
    Ok(())
}

fn help_text(command: &Command) -> String {
    if command.children.is_empty() {
        let mut output = String::from("Usage:\n");
        for line in command.usage.lines() {
            output.push_str("  ");
            output.push_str(line);
            output.push('\n');
        }
        output.push('\n');
        output.push_str(command.details);
        output.push('\n');
        return output;
    }
    let mut output = format!("Usage: {}\n\nCommands:\n", command.usage);
    for child in command.children {
        output.push_str(&format!("  {:<9} {}\n", child.name, child.summary));
    }
    output.push_str(&format!(
        "\nUse `skilldock {} <command> -h` for details.\n",
        command.name
    ));
    output
}

fn print_help_path(args: &[OsString]) -> Result<()> {
    if args.is_empty() {
        return print_root_help();
    }
    let mut level: &[Command] = &ROOT;
    let mut current = None;
    for (index, argument) in args.iter().enumerate() {
        let Some(name) = argument.to_str() else {
            return Err(invalid(current));
        };
        let Some(command) = level.iter().find(|item| item.name == name) else {
            return Err(invalid(current));
        };
        current = Some(command);
        if command.children.is_empty() {
            if index + 1 != args.len() {
                return Err(invalid(Some(command)));
            }
        } else {
            level = command.children;
        }
    }
    print_help(current.expect("help path is non-empty"))
}

fn is_help_flag(argument: &OsStr) -> bool {
    argument == "-h" || argument == "--help"
}

fn help_requested(args: &[OsString]) -> bool {
    args.iter()
        .take_while(|argument| argument.as_os_str() != "--")
        .any(|argument| is_help_flag(argument))
}

fn invalid(command: Option<&Command>) -> anyhow::Error {
    anyhow!(
        "Invalid command or arguments.\n{}",
        command.map_or(ROOT_USAGE, |item| item.usage)
    )
}

fn syntax(command: &Command, message: impl Into<String>) -> anyhow::Error {
    anyhow!("{}\n{}", message.into(), command.usage)
}

fn parse_operands(command: &Command, args: Vec<OsString>) -> Result<Vec<OsString>> {
    let mut operands = Vec::new();
    let mut literal = false;
    for argument in args {
        if literal {
            operands.push(argument);
            continue;
        }
        if argument.as_os_str() == "--" {
            literal = true;
            continue;
        }
        if argument
            .to_str()
            .is_some_and(|value| value.starts_with('-'))
        {
            return Err(syntax(command, "Unknown option."));
        }
        operands.push(argument);
    }
    Ok(operands)
}

fn require_no_operands(command: &Command, operands: Vec<OsString>) -> Result<()> {
    if operands.is_empty() {
        Ok(())
    } else {
        Err(syntax(command, "This command takes no operands."))
    }
}

fn utf8_operand(command: &Command, value: &OsStr, what: &str) -> Result<String> {
    value
        .to_str()
        .map(|text| text.to_owned())
        .ok_or_else(|| syntax(command, format!("{what} must be UTF-8 text.")))
}

fn parse_token(command: &Command, value: &OsStr) -> Result<blake3::Hash> {
    let Some(text) = value.to_str() else {
        return Err(syntax(
            command,
            "The confirmation token must be 64 hexadecimal characters.",
        ));
    };
    blake3::Hash::from_hex(text).map_err(|_| {
        syntax(
            command,
            "The confirmation token must be 64 hexadecimal characters.",
        )
    })
}

fn parse_apply(
    command: &Command,
    args: Vec<OsString>,
) -> Result<(Option<blake3::Hash>, Vec<OsString>)> {
    let mut apply = None;
    let mut operands = Vec::new();
    let mut literal = false;
    let mut args = args.into_iter();
    while let Some(argument) = args.next() {
        if literal {
            operands.push(argument);
            continue;
        }
        if argument.as_os_str() == "--" {
            literal = true;
            continue;
        }
        if argument.to_str() == Some("--apply") {
            if apply.is_some() {
                return Err(syntax(command, "Duplicate --apply."));
            }
            let Some(value) = args.next() else {
                return Err(syntax(command, "--apply needs a token."));
            };
            apply = Some(parse_token(command, &value)?);
        } else if argument
            .to_str()
            .is_some_and(|value| value.starts_with('-'))
        {
            return Err(syntax(command, "Unknown option."));
        } else {
            operands.push(argument);
        }
    }
    Ok((apply, operands))
}

fn parse_revision(command: &Command, value: &OsStr) -> Result<blake3::Hash> {
    let Some(text) = value.to_str() else {
        return Err(syntax(
            command,
            "The revision must be 64 hexadecimal characters.",
        ));
    };
    blake3::Hash::from_hex(text)
        .map_err(|_| syntax(command, "The revision must be 64 hexadecimal characters."))
}

// ---------------------------------------------------------------------------
// Output field encoders

fn quote(value: &str) -> String {
    format!("{value:?}")
}

/// Escapes control characters in names that discovery may have taken from a
/// directory, keeping ordinary valid skill names unchanged.
fn escaped_name(value: &str) -> Cow<'_, str> {
    if value.chars().any(char::is_control) {
        Cow::Owned(value.chars().flat_map(|c| c.escape_default()).collect())
    } else {
        Cow::Borrowed(value)
    }
}

fn quote_list(values: &[String]) -> String {
    format!("{values:?}")
}

fn escaped_path(path: &Path) -> String {
    let mut output = String::from("$'");
    for byte in path.as_os_str().as_bytes() {
        output.extend(std::ascii::escape_default(*byte).map(char::from));
    }
    output.push('\'');
    output
}

fn print_scan_warnings(diagnostics: &[Diagnostic]) {
    let language = Language::system();
    for diagnostic in diagnostics {
        eprintln!(
            "scan-warning\t{}\t{}",
            escaped_path(&diagnostic.path),
            quote(diagnostic.message.get(language))
        );
    }
}

fn print_notes(notes: &[Diagnostic], tag: &str) {
    let language = Language::system();
    for note in notes {
        eprintln!(
            "{tag}\t{}\t{}",
            escaped_path(&note.path),
            quote(note.message.get(language))
        );
    }
}

fn print_report(report: Report, first_run_completed: bool) -> Result<()> {
    print_notes(&report.notes, "note");
    print_notes(&report.pending_cleanup, "pending-cleanup");
    println!("changed\t{}", report.changed);
    if first_run_completed {
        println!("first-run\tfalse");
    }
    if !report.notes.is_empty() {
        if report.changed > 0 {
            bail!("Some changes failed; see notes above.");
        }
        bail!("No requested paths changed; see notes above.");
    }
    Ok(())
}

fn confirm_token(library: &Library, operation: &str, evidence: &impl Debug) -> blake3::Hash {
    blake3::hash(format!("{:?}", (library.data_dir(), operation, evidence)).as_bytes())
}

fn changed_token_message() -> &'static str {
    "Preview changed. Run the command without --apply and review it again."
}

// ---------------------------------------------------------------------------
// Discovery commands

fn open() -> Result<Library> {
    Library::open_wait(Environment::current()?, Duration::from_secs(10))
}

fn find_entry<'a>(snapshot: &'a Snapshot, path: &Path) -> Option<&'a Entry> {
    snapshot
        .groups
        .iter()
        .flat_map(|group| &group.entries)
        .find(|entry| entry.source.path == path)
}

fn skill_row(group: &skilldock::library::SkillGroup) -> String {
    format!(
        "skill\t{}\t{}\t{}\t{}\t{}",
        escaped_name(&group.name),
        group.conflict(),
        group.variants.len(),
        group.entries.len(),
        quote(group.description())
    )
}

fn command_list(command: &Command, operands: Vec<OsString>) -> Result<()> {
    if operands.len() > 1 {
        return Err(syntax(command, "Expected at most one query."));
    }
    let query = operands
        .first()
        .map(|value| value.to_string_lossy().to_lowercase());
    let library = open()?;
    let snapshot = library.snapshot()?;
    print_scan_warnings(&snapshot.scan.diagnostics);
    for group in &snapshot.groups {
        if let Some(query) = &query {
            let name = group.name.to_lowercase();
            let description = group.description().to_lowercase();
            if !name.contains(query) && !description.contains(query) {
                continue;
            }
        }
        println!("{}", skill_row(group));
    }
    Ok(())
}

fn command_show(command: &Command, operands: Vec<OsString>) -> Result<()> {
    if operands.len() != 1 {
        return Err(syntax(command, "Expected one skill name."));
    }
    let name = utf8_operand(command, &operands[0], "The skill name")?;
    let library = open()?;
    let snapshot = library.snapshot()?;
    print_scan_warnings(&snapshot.scan.diagnostics);
    let Some(group) = snapshot.groups.iter().find(|group| group.name == name) else {
        bail!("No skill named {name} was found.");
    };
    println!("{}", skill_row(group));
    for variant in &group.variants {
        println!(
            "variant\t{}\t{}\t{}\t{}",
            variant.id,
            variant.digest.is_some(),
            escaped_path(&variant.origin),
            quote(&variant.description)
        );
    }
    let language = Language::system();
    for entry in &group.entries {
        println!(
            "source\t{}\t{}\t{}\t{}\t{}",
            escaped_path(&entry.source.path),
            entry.owned_by.as_deref().unwrap_or_default(),
            entry.adoptable(),
            entry.deletable(),
            quote_list(&entry.source.readers)
        );
        let mut warnings: Vec<&skilldock::i18n::LocalizedText> = Vec::new();
        for warning in [&entry.issue, &entry.deletion_issue, &entry.source.warning]
            .into_iter()
            .flatten()
        {
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
        for warning in warnings {
            eprintln!(
                "source-warning\t{}\t{}",
                escaped_path(&entry.source.path),
                quote(warning.get(language))
            );
        }
    }
    Ok(())
}

fn print_skill_set(set: &SkillSet) -> Result<()> {
    let mut stdout = io::stdout().lock();
    writeln!(
        stdout,
        "set\t{}\t{}",
        escaped_name(&set.name),
        set.members.len()
    )?;
    for member in &set.members {
        writeln!(
            stdout,
            "member\t{}\t{}",
            escaped_name(&member.skill_name),
            member.variant_id
        )?;
    }
    Ok(())
}

fn command_set_list() -> Result<()> {
    let library = open()?;
    let mut stdout = io::stdout().lock();
    for (name, count) in library.skill_sets()? {
        writeln!(stdout, "set\t{}\t{count}", escaped_name(&name))?;
    }
    Ok(())
}

fn command_set_show(command: &Command, operands: Vec<OsString>) -> Result<()> {
    if operands.len() != 1 {
        return Err(syntax(command, "Expected one skill set name."));
    }
    let name = utf8_operand(command, &operands[0], "The skill set name")?;
    let library = open()?;
    print_skill_set(&library.skill_set(&name)?)
}

fn command_set_create(command: &Command, operands: Vec<OsString>) -> Result<()> {
    if operands.len() != 1 {
        return Err(syntax(command, "Expected one skill set name."));
    }
    let name = utf8_operand(command, &operands[0], "The skill set name")?;
    let mut library = open()?;
    let set = library.create_skill_set(&name)?;
    print_skill_set(&set)
}

fn command_set_install(command: &Command, args: Vec<OsString>) -> Result<()> {
    let mut operands = parse_operands(command, args)?.into_iter();
    let Some(name) = operands.next() else {
        return Err(syntax(
            command,
            "Expected a skill set name and at least one skill directory.",
        ));
    };
    let name = utf8_operand(command, &name, "The skill set name")?;
    let directories = operands.map(PathBuf::from).collect::<Vec<_>>();
    if directories.is_empty() {
        return Err(syntax(command, "Expected at least one skill directory."));
    }
    let mut library = open()?;
    let set = library.install_skill_set(&name, &directories)?;
    print_skill_set(&set)
}

fn command_set_add(command: &Command, operands: Vec<OsString>) -> Result<()> {
    let mut operands = operands.into_iter();
    let Some(name) = operands.next() else {
        return Err(syntax(
            command,
            "Expected a skill set name and at least one version ID.",
        ));
    };
    let name = utf8_operand(command, &name, "The skill set name")?;
    let variant_ids = operands
        .map(|value| utf8_operand(command, &value, "The version ID"))
        .collect::<Result<Vec<_>>>()?;
    if variant_ids.is_empty() {
        return Err(syntax(command, "Expected at least one version ID."));
    }
    let mut library = open()?;
    let set = library.add_skill_set_members(&name, &variant_ids)?;
    print_skill_set(&set)
}

fn command_set_remove(command: &Command, operands: Vec<OsString>) -> Result<()> {
    let mut operands = operands.into_iter();
    let Some(name) = operands.next() else {
        return Err(syntax(
            command,
            "Expected a skill set name and at least one skill name.",
        ));
    };
    let name = utf8_operand(command, &name, "The skill set name")?;
    let skill_names = operands
        .map(|value| utf8_operand(command, &value, "The skill name"))
        .collect::<Result<Vec<_>>>()?;
    if skill_names.is_empty() {
        return Err(syntax(command, "Expected at least one skill name."));
    }
    let mut library = open()?;
    let set = library.remove_skill_set_members(&name, &skill_names)?;
    print_skill_set(&set)
}

fn command_set_delete(command: &Command, operands: Vec<OsString>) -> Result<()> {
    if operands.len() != 1 {
        return Err(syntax(command, "Expected one skill set name."));
    }
    let name = utf8_operand(command, &operands[0], "The skill set name")?;
    open()?.delete_skill_set(&name)?;
    println!("deleted\t{}", escaped_name(&name));
    Ok(())
}

fn command_install(command: &Command, args: Vec<OsString>) -> Result<()> {
    let mut args = args.into_iter();
    let directory = match args.next() {
        Some(value) if value == "--" => args.next(),
        other => other,
    };
    let Some(directory) = directory.filter(|path| !path.is_empty()) else {
        bail!("Expected a skill directory.\n{}", command.usage);
    };
    if args.next().is_some() {
        bail!("Expected exactly one skill directory.\n{}", command.usage);
    }
    let library = open()?;
    let variant = library.install_from_directory(Path::new(&directory))?;
    writeln!(io::stdout().lock(), "{}\t{}", variant.name, variant.id)?;
    Ok(())
}

fn command_import(command: &Command, operands: Vec<OsString>) -> Result<()> {
    if operands.len() != 1 {
        return Err(syntax(command, "Expected one source path."));
    }
    let path = PathBuf::from(&operands[0]);
    let mut library = open()?;
    let snapshot = library.snapshot()?;
    let entry = find_entry(&snapshot, &path).ok_or_else(|| {
        anyhow!(
            "No discovered source has the exact path {}.",
            path.display()
        )
    })?;
    if !entry.adoptable() {
        bail!("This source cannot be imported. Check its warnings with `skilldock show`.");
    }
    let variant = library.import(entry)?;
    println!("{}\t{}", variant.name, variant.id);
    Ok(())
}

fn command_tools_list() -> Result<()> {
    let library = open()?;
    let snapshot = library.snapshot()?;
    print_scan_warnings(&snapshot.scan.diagnostics);
    let targets = snapshot.present_targets();
    for harness in &snapshot.scan.harnesses {
        println!(
            "tool\t{}\t{}\t{}",
            harness.name,
            harness.present,
            targets.contains(&harness.name)
        );
    }
    for root in &snapshot.scan.roots {
        println!(
            "root\t{}\t{}\t{}\t{}",
            escaped_path(&root.path),
            root.available,
            root.blocked,
            quote_list(&root.readers)
        );
    }
    Ok(())
}

fn command_tools_add(command: &Command, operands: Vec<OsString>) -> Result<()> {
    if operands.len() != 2 {
        return Err(syntax(command, "Expected a tool name and a directory."));
    }
    let name = utf8_operand(command, &operands[0], "The tool name")?;
    let path = PathBuf::from(&operands[1]);
    open()?.add_root(&name, &path)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Package files

enum Selector {
    Variant(String),
    Source(PathBuf),
}

fn parse_selector(command: &Command, operands: &[OsString]) -> Result<Selector> {
    if operands.len() < 2 {
        return Err(syntax(
            command,
            "Expected `variant <version-id>` or `source <absolute-source>`.",
        ));
    }
    match operands[0].to_str() {
        Some("variant") => Ok(Selector::Variant(utf8_operand(
            command,
            &operands[1],
            "The version ID",
        )?)),
        Some("source") => Ok(Selector::Source(PathBuf::from(&operands[1]))),
        _ => Err(syntax(
            command,
            "Expected `variant <version-id>` or `source <absolute-source>`.",
        )),
    }
}

fn with_package_source<T>(
    library: &Library,
    selector: &Selector,
    use_source: impl FnOnce(PackageSource<'_>) -> Result<T>,
) -> Result<T> {
    match selector {
        Selector::Variant(id) => use_source(PackageSource::Variant(id)),
        Selector::Source(path) => {
            let source = library.find_installation(path)?.ok_or_else(|| {
                anyhow!(
                    "No discovered source has the exact path {}.",
                    path.display()
                )
            })?;
            use_source(PackageSource::Installation(&source))
        }
    }
}

fn item_kind(kind: PackageItemKind) -> &'static str {
    match kind {
        PackageItemKind::Directory => "directory",
        PackageItemKind::File => "file",
        PackageItemKind::Link => "link",
        PackageItemKind::Other => "other",
    }
}

fn command_files(command: &Command, action: Action, operands: Vec<OsString>) -> Result<()> {
    let selector = parse_selector(command, &operands)?;
    let expected = if action == Action::FilesList { 2 } else { 3 };
    if operands.len() != expected {
        return Err(syntax(
            command,
            if action == Action::FilesList {
                "Expected a selector and no member."
            } else {
                "Expected a selector and one member."
            },
        ));
    }
    let member = operands
        .get(2)
        .map(|value| PathBuf::from(value))
        .unwrap_or_default();
    let library = open()?;
    if action == Action::FilesRead {
        let mut file = with_package_source(&library, &selector, |source| {
            library.open_package_file(source, &member)
        })?;
        drop(library);
        let mut stdout = io::stdout().lock();
        io::copy(&mut file, &mut stdout)?;
        stdout.flush()?;
        return Ok(());
    }
    match action {
        Action::FilesList => with_package_source(&library, &selector, |source| {
            let items = library.package_files(source)?;
            let language = Language::system();
            for item in items {
                println!(
                    "file\t{}\t{}",
                    item_kind(item.kind),
                    escaped_path(&item.path)
                );
                if let Some(issue) = item.issue {
                    eprintln!(
                        "file-warning\t{}\t{}",
                        escaped_path(&item.path),
                        quote(issue.get(language))
                    );
                }
            }
            Ok(())
        }),
        Action::FilesInfo => with_package_source(&library, &selector, |source| {
            let file = library.read_package_file(source, &member)?;
            let (kind, revision) = match &file.contents {
                PackageContents::Text(document) => {
                    ("text", Some(document.revision.to_hex().to_string()))
                }
                PackageContents::Bytes(_) => ("binary", None),
                PackageContents::TooLarge => ("too-large", None),
            };
            println!(
                "file\t{}\t{}\t{}\t{}\t{}",
                escaped_path(&member),
                file.size,
                kind,
                file.editable,
                revision.unwrap_or_default()
            );
            Ok(())
        }),
        _ => unreachable!("not a files read command"),
    }
}

fn command_files_write(command: &Command, operands: Vec<OsString>) -> Result<()> {
    if operands.len() != 3 {
        return Err(syntax(
            command,
            "Expected a version ID, member, and revision.",
        ));
    }
    let id = utf8_operand(command, &operands[0], "The version ID")?;
    let member = PathBuf::from(&operands[1]);
    let revision = parse_revision(command, &operands[2])?;
    let text = read_stdin_text(command)?;
    let mut library = open()?;
    let document = library.save_package_file(&id, &member, revision, &text)?;
    println!("revision\t{}", document.revision.to_hex());
    Ok(())
}

fn read_stdin_text(command: &Command) -> Result<String> {
    let mut bytes = Vec::new();
    io::stdin()
        .lock()
        .take(DOCUMENT_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > DOCUMENT_LIMIT {
        return Err(syntax(command, "The document exceeds 8 MiB."));
    }
    String::from_utf8(bytes).map_err(|_| syntax(command, "The replacement must be UTF-8 text."))
}

// ---------------------------------------------------------------------------
// Deployment

enum DeploySelection {
    Variant(String),
    Set(String),
    Skills(Vec<String>),
}

fn parse_deploy(
    command: &Command,
    args: Vec<OsString>,
) -> Result<(Option<blake3::Hash>, DeploySelection, Option<String>)> {
    let (apply, operands) = parse_apply(command, args)?;
    if operands.len() < 2 {
        return Err(syntax(
            command,
            "Expected `variant <version-id>`, `set <name>`, or `skills` with a target.",
        ));
    }
    let (selection, index) = match operands[0].to_str() {
        Some("variant") => (
            DeploySelection::Variant(utf8_operand(command, &operands[1], "The version ID")?),
            2,
        ),
        Some("set") => (
            DeploySelection::Set(utf8_operand(command, &operands[1], "The skill set name")?),
            2,
        ),
        Some("skills") => (DeploySelection::Skills(Vec::new()), 1),
        _ => {
            return Err(syntax(
                command,
                "Expected `variant <version-id>`, `set <name>`, or `skills`.",
            ));
        }
    };
    let Some(kind) = operands.get(index).and_then(|value| value.to_str()) else {
        return Err(syntax(command, "Expected a target."));
    };
    let (tool, names_start) = match kind {
        "all" => (None, index + 1),
        "tool" => {
            let Some(name) = operands.get(index + 1) else {
                return Err(syntax(command, "Expected a tool name after `tool`."));
            };
            (
                Some(utf8_operand(command, name, "The tool name")?),
                index + 2,
            )
        }
        _ => return Err(syntax(command, "Expected `all` or `tool <tool-name>`.")),
    };
    match selection {
        DeploySelection::Variant(id) => {
            if operands.len() != names_start {
                return Err(syntax(
                    command,
                    "Expected a version ID followed by one target.",
                ));
            }
            Ok((apply, DeploySelection::Variant(id), tool))
        }
        DeploySelection::Set(name) => {
            if operands.len() != names_start {
                return Err(syntax(
                    command,
                    "Expected a skill set name followed by one target.",
                ));
            }
            Ok((apply, DeploySelection::Set(name), tool))
        }
        DeploySelection::Skills(_) => {
            if operands.len() == names_start {
                return Err(syntax(command, "Expected at least one skill name."));
            }
            let names = operands[names_start..]
                .iter()
                .map(|value| utf8_operand(command, value, "The skill name"))
                .collect::<Result<Vec<_>>>()?;
            Ok((apply, DeploySelection::Skills(names), tool))
        }
    }
}

fn command_deploy(command: &Command, enable: bool, args: Vec<OsString>) -> Result<()> {
    let (apply, selection, tool) = parse_deploy(command, args)?;
    let library = open()?;
    let snapshot = library.snapshot()?;
    print_scan_warnings(&snapshot.scan.diagnostics);
    let targets = match tool {
        Some(tool) => {
            let known = snapshot
                .scan
                .harnesses
                .iter()
                .any(|harness| harness.name == tool)
                || snapshot.present_targets().contains(&tool);
            if !known {
                bail!("Unknown tool {tool}. Use `skilldock tools list`.");
            }
            vec![tool]
        }
        None => {
            let targets = snapshot.present_targets();
            if targets.is_empty() {
                bail!("No deploy targets are available. Run `skilldock tools list`.");
            }
            targets
        }
    };
    let (plan, evidence): (LinkPlan, Box<dyn Debug>) = match selection {
        DeploySelection::Variant(id) => {
            let Some(group) = snapshot
                .groups
                .iter()
                .find(|group| group.variants.iter().any(|variant| variant.id == id))
            else {
                bail!("No library version has ID {id}.");
            };
            let variant = group
                .variants
                .iter()
                .find(|variant| variant.id == id)
                .expect("variant belongs to group");
            if enable && variant.digest.is_none() {
                bail!("This library version is unreadable and cannot be enabled.");
            }
            (
                snapshot.plan_links(&group.name, &id, &targets, enable),
                Box::new(vec![(variant.id.clone(), variant.digest)]),
            )
        }
        DeploySelection::Set(name) => {
            let set = library.skill_set(&name)?;
            let plan = snapshot.plan_skill_set_links(&set, &targets, enable)?;
            (plan, Box::new((set, targets)))
        }
        DeploySelection::Skills(names) => {
            let names: BTreeSet<String> = names.into_iter().collect();
            for name in &names {
                if !snapshot.groups.iter().any(|group| &group.name == name) {
                    bail!("No skill named {name} was found.");
                }
            }
            let mut evidence = Vec::new();
            for group in &snapshot.groups {
                if names.contains(&group.name) {
                    evidence.extend(
                        group
                            .variants
                            .iter()
                            .map(|variant| (variant.id.clone(), variant.digest)),
                    );
                }
            }
            (
                snapshot.plan_bulk_links(&names, &targets, enable),
                Box::new(evidence),
            )
        }
    };
    let operation = if enable {
        "deploy enable"
    } else {
        "deploy disable"
    };
    finish_link_plan(library, operation, plan, evidence, apply)
}

fn change_tag(change: &skilldock::library::LinkChange) -> &'static str {
    if !change.enabling() {
        "disable"
    } else if change.replacing() {
        "replace"
    } else {
        "enable"
    }
}

fn finish_link_plan(
    mut library: Library,
    operation: &str,
    plan: LinkPlan,
    evidence: impl Debug,
    apply: Option<blake3::Hash>,
) -> Result<()> {
    let token = confirm_token(&library, operation, &(&plan, &evidence));
    match apply {
        Some(expected) => {
            if expected != token {
                bail!("{}", changed_token_message());
            }
            let report = library.apply_links(plan)?;
            print_report(report, false)
        }
        None => {
            for change in &plan.changes {
                println!(
                    "link\t{}\t{}\t{}\t{}",
                    change_tag(change),
                    escaped_name(&change.skill_name),
                    escaped_path(&change.path),
                    quote_list(&change.readers)
                );
            }
            print_notes(&plan.notes, "note");
            if plan.changes.is_empty() {
                if !plan.notes.is_empty() {
                    bail!("No changes planned; see notes above.");
                }
                println!("changed\t0");
                return Ok(());
            }
            println!("confirm\t{}", token.to_hex());
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Migration

enum ChoiceArg {
    Keep,
    Variant(OsString),
    Source(OsString),
}

fn command_migrate(command: &Command, suggested: bool, args: Vec<OsString>) -> Result<()> {
    let (apply, choice_arg, operands) = if suggested {
        let (apply, operands) = parse_apply(command, args)?;
        (apply, ChoiceArg::Keep, operands)
    } else {
        parse_migrate_sources(command, args)?
    };
    if suggested && !operands.is_empty() {
        return Err(syntax(command, "This command takes no operands."));
    }
    if !suggested && operands.is_empty() {
        return Err(syntax(command, "Expected at least one source path."));
    }
    let mut library = open()?;
    let snapshot = library.snapshot()?;
    print_scan_warnings(&snapshot.scan.diagnostics);
    let (choice, chosen_digest) = match choice_arg {
        ChoiceArg::Keep => (Choice::KeepVersions, None),
        ChoiceArg::Variant(value) => {
            let id = utf8_operand(command, &value, "The version ID")?;
            let Some(variant) = snapshot
                .groups
                .iter()
                .flat_map(|group| &group.variants)
                .find(|variant| variant.id == id)
            else {
                bail!("No library version has ID {id}.");
            };
            if variant.digest.is_none() {
                bail!("This library version is unreadable.");
            }
            (Choice::UseVariant(id), variant.digest)
        }
        ChoiceArg::Source(value) => {
            let path = PathBuf::from(value);
            let entry = find_entry(&snapshot, &path).ok_or_else(|| {
                anyhow!(
                    "No discovered source has the exact path {}.",
                    path.display()
                )
            })?;
            if !entry.adoptable() {
                bail!("The chosen source {} cannot be migrated.", path.display());
            }
            (Choice::UseEntry(Box::new(entry.clone())), None)
        }
    };
    let selections = if suggested {
        snapshot.suggested_migrations()
    } else {
        let mut selections = Vec::new();
        let mut seen = BTreeSet::new();
        for operand in &operands {
            let path = PathBuf::from(operand);
            let entry = find_entry(&snapshot, &path).ok_or_else(|| {
                anyhow!(
                    "No discovered source has the exact path {}.",
                    path.display()
                )
            })?;
            if !entry.adoptable() {
                bail!(
                    "The source {} cannot be migrated. Check its warnings with `skilldock show`.",
                    path.display()
                );
            }
            if seen.insert(path) {
                selections.push(entry.clone());
            }
        }
        selections
    };
    if let Some(name) = chosen_name(&snapshot, &choice)
        && selections.iter().any(|entry| entry.source.name != name)
    {
        bail!("A shared version requires every selected source to have the same skill name.");
    }
    let token = confirm_token(
        &library,
        if suggested {
            "migrate suggested"
        } else {
            "migrate sources"
        },
        &(&selections, &choice, chosen_digest, snapshot.first_run),
    );
    if let Some(expected) = apply {
        if expected != token {
            bail!("{}", changed_token_message());
        }
    }
    if selections.is_empty() {
        println!("changed\t0");
        return Ok(());
    }
    if apply.is_some() {
        let report =
            library.migrate_checked(&selections, choice, snapshot.first_run, chosen_digest)?;
        return print_report(report, snapshot.first_run);
    }
    for entry in &selections {
        println!(
            "migration\t{}\t{}\t{}",
            escaped_name(&entry.source.name),
            escaped_path(&entry.source.path),
            quote_list(&entry.source.readers)
        );
    }
    match &choice {
        Choice::KeepVersions => println!("use\tkeep-versions"),
        Choice::UseVariant(id) => println!("use\tvariant\t{id}"),
        Choice::UseEntry(entry) => {
            println!("use\tsource\t{}", escaped_path(&entry.source.path))
        }
    }
    println!("finish-first-run\t{}", snapshot.first_run);
    println!("confirm\t{}", token.to_hex());
    Ok(())
}

fn parse_migrate_sources(
    command: &Command,
    args: Vec<OsString>,
) -> Result<(Option<blake3::Hash>, ChoiceArg, Vec<OsString>)> {
    let mut apply = None;
    let mut choice = ChoiceArg::Keep;
    let mut choice_set = false;
    let mut operands = Vec::new();
    let mut literal = false;
    let mut args = args.into_iter();
    while let Some(argument) = args.next() {
        if literal {
            operands.push(argument);
            continue;
        }
        if argument.as_os_str() == "--" {
            literal = true;
            continue;
        }
        match argument.to_str() {
            Some("--apply") => {
                if apply.is_some() {
                    return Err(syntax(command, "Duplicate --apply."));
                }
                let Some(value) = args.next() else {
                    return Err(syntax(command, "--apply needs a token."));
                };
                apply = Some(parse_token(command, &value)?);
            }
            Some("--use-variant" | "--use-source") => {
                if choice_set {
                    return Err(syntax(
                        command,
                        "Use at most one of --use-variant and --use-source.",
                    ));
                }
                let Some(value) = args.next() else {
                    return Err(syntax(command, "The version choice needs a value."));
                };
                choice_set = true;
                choice = if argument.to_str() == Some("--use-variant") {
                    ChoiceArg::Variant(value)
                } else {
                    ChoiceArg::Source(value)
                };
            }
            Some(value) if value.starts_with('-') => {
                return Err(syntax(command, "Unknown option."));
            }
            _ => operands.push(argument),
        }
    }
    Ok((apply, choice, operands))
}

fn chosen_name<'a>(snapshot: &'a Snapshot, choice: &'a Choice) -> Option<&'a str> {
    match choice {
        Choice::KeepVersions => None,
        Choice::UseEntry(entry) => Some(&entry.source.name),
        Choice::UseVariant(id) => snapshot
            .groups
            .iter()
            .flat_map(|group| &group.variants)
            .find(|variant| &variant.id == id)
            .map(|variant| variant.name.as_str()),
    }
}

fn command_migrate_history() -> Result<()> {
    let library = open()?;
    let snapshot = library.snapshot()?;
    print_scan_warnings(&snapshot.scan.diagnostics);
    for record in &snapshot.history {
        println!(
            "backup\t{}\t{}\t{}",
            record.id,
            escaped_path(&record.path),
            record.variant
        );
    }
    Ok(())
}

fn command_migrate_restore(command: &Command, args: Vec<OsString>) -> Result<()> {
    let (apply, operands) = parse_apply(command, args)?;
    if operands.len() != 1 {
        return Err(syntax(command, "Expected one backup ID."));
    }
    let id = utf8_operand(command, &operands[0], "The backup ID")?;
    let mut library = open()?;
    let snapshot = library.snapshot()?;
    print_scan_warnings(&snapshot.scan.diagnostics);
    let Some(record) = snapshot.history.iter().find(|record| record.id == id) else {
        bail!("No migration backup has ID {id}.");
    };
    let current = snapshot
        .scan
        .installations
        .iter()
        .find(|entry| entry.path == record.path);
    let token = confirm_token(&library, "migrate restore", &(record, current));
    if let Some(expected) = apply {
        if expected != token {
            bail!("{}", changed_token_message());
        }
        library.restore(&id)?;
        println!("changed\t1");
        return Ok(());
    }
    println!(
        "restore\t{}\t{}\t{}",
        record.id,
        escaped_path(&record.path),
        record.variant
    );
    println!("confirm\t{}", token.to_hex());
    Ok(())
}

// ---------------------------------------------------------------------------
// Deletion

fn command_delete(command: &Command, args: Vec<OsString>) -> Result<()> {
    let (apply, operands) = parse_apply(command, args)?;
    if operands.len() != 2 {
        return Err(syntax(
            command,
            "Expected `variant <version-id>` or `source <absolute-source>`.",
        ));
    }
    let (target, operation) = match operands[0].to_str() {
        Some("variant") => (
            DeleteTarget::Variant(utf8_operand(command, &operands[1], "The version ID")?),
            "delete variant",
        ),
        Some("source") => (
            DeleteTarget::Source(PathBuf::from(&operands[1])),
            "delete source",
        ),
        _ => {
            return Err(syntax(
                command,
                "Expected `variant <version-id>` or `source <absolute-source>`.",
            ));
        }
    };
    let mut library = open()?;
    let plan = library.plan_delete(target.clone())?;
    let token = confirm_token(&library, operation, &plan);
    if let Some(expected) = apply {
        if expected != token {
            bail!("{}", changed_token_message());
        }
        let report = library.apply_delete(plan)?;
        return print_report(report, false);
    }
    for link in &plan.links {
        println!(
            "delete\tmanaged-link\t{}\t{}",
            escaped_path(&link.path),
            quote_list(&link.readers)
        );
    }
    let kind = if plan.is_variant() {
        "variant"
    } else if plan.is_link() {
        "source-link"
    } else {
        "source"
    };
    println!(
        "delete\t{}\t{}\t{}",
        kind,
        escaped_path(&plan.location.path),
        quote_list(&plan.location.readers)
    );
    println!("confirm\t{}", token.to_hex());
    Ok(())
}
