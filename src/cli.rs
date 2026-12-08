use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::Path,
    time::Duration,
};

use anyhow::{Result, bail};
use skilldock::{discovery::Environment, library::Library};

const USAGE: &str = "Usage: skilldock [--help | install-prompt | install <directory>]";
const INSTALL_PROMPT: &str = "Install the skill the user requested directly into their SkillDock library.\n\
Prepare the full skill package in a temporary directory outside all tool skill directories.\n\
Use the package directory containing SKILL.md at its root. Keep any scripts, references,\n\
and assets that belong to the package. If the source contains multiple skills and the user\n\
has not specified which one to install, ask them to choose.\n\
Run `skilldock install -- \"/absolute/path/to/skill-directory\"` as the same user and with\n\
the same SkillDock environment as the desktop app. Leave tool directories and the library\n\
database to SkillDock. This command imports the package without migration or tool activation.\n\
On success it prints two tab-separated fields: the skill name and the library version ID.\n\
Report both to the user. If the installation fails, report the error and retry only after\n\
resolving it. The user can enable the imported skill for their tools in SkillDock.\n";

pub fn run(command: &OsStr, mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let mut stdout = io::stdout().lock();
    match command.to_str() {
        Some("--help" | "-h" | "help") if args.next().is_none() => writeln!(
            stdout,
            "{USAGE}\n\ninstall-prompt        Print direct installation instructions for an agent.\ninstall <directory>   Import a local skill package into the library."
        )?,
        Some("install-prompt") if args.next().is_none() => {
            stdout.write_all(INSTALL_PROMPT.as_bytes())?;
        }
        Some("install") => {
            let directory = match args.next() {
                Some(value) if value == "--" => args.next(),
                other => other,
            };
            let Some(directory) = directory.filter(|path| !path.is_empty()) else {
                bail!("Expected a skill directory.\n{USAGE}");
            };
            if args.next().is_some() {
                bail!("Expected exactly one skill directory.\n{USAGE}");
            }
            let library = Library::open_wait(Environment::current()?, Duration::from_secs(10))?;
            let variant = library.install_from_directory(Path::new(&directory))?;
            writeln!(stdout, "{}\t{}", variant.name, variant.id)?;
        }
        _ => bail!("Invalid command or arguments.\n{USAGE}"),
    }
    Ok(())
}
