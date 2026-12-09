//! Discovery of skill installations in directories read by agent tools.
//!
//! Root paths are canonicalized and merged: several tools often read the same
//! directory, and each contributes its own layout rules. An installation is
//! only reported when at least one reader of its root can see that shape at
//! that depth.

use crate::i18n::LocalizedText as Text;

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

use anyhow::{Result, bail};
use rustix::fs::{Access, AtFlags, CWD, accessat};

use crate::package::{FileCache, Metadata, SKILL_FILE, document_summary, valid_name};

/// Filesystem locations and the executable search path used to discover
/// tools. `under` builds a self-contained environment for tests; `current`
/// overlays process environment variables and XDG directories.
#[derive(Clone, Debug)]
pub struct Environment {
    /// The user's home directory.
    pub home: PathBuf,
    /// XDG config directory, normally `~/.config`.
    pub config: PathBuf,
    /// SkillDock's data directory.
    pub data: PathBuf,
    /// Codex config directory (`CODEX_HOME`).
    pub codex: PathBuf,
    /// Claude Code config directory (`CLAUDE_CONFIG_DIR`).
    pub claude: PathBuf,
    /// Home used for Gemini CLI (`GEMINI_CLI_HOME`).
    pub gemini_home: PathBuf,
    /// Pi agent directory (`PI_CODING_AGENT_DIR`).
    pub pi: PathBuf,
    /// Executable search path used to detect installed tools.
    pub path: Vec<PathBuf>,
}

impl Environment {
    /// Builds the environment from the process environment.
    ///
    /// `SKILLDOCK_HOME` overrides every directory, isolating a test or a
    /// temporary library from the real home directory.
    pub fn current() -> Result<Self> {
        let search_path =
            env::var_os("PATH").map_or_else(Vec::new, |p| env::split_paths(&p).collect());
        if let Some(home) = env_dir("SKILLDOCK_HOME") {
            let mut environment = Self::under(home, None);
            environment.path = search_path;
            return Ok(environment);
        }

        let home = dirs::home_dir().ok_or_else(|| {
            anyhow::anyhow!(Text::new(
                "Could not identify the current user's home directory",
                "无法确定当前用户目录"
            ))
        })?;
        let mut environment = Self::under(home, None);
        environment.config = dirs::config_dir().unwrap_or(environment.config);
        if let Some(data) = dirs::data_dir() {
            environment.data = data.join("skilldock");
        }
        environment.codex = env_dir("CODEX_HOME").unwrap_or(environment.codex);
        environment.claude = env_dir("CLAUDE_CONFIG_DIR").unwrap_or(environment.claude);
        environment.gemini_home = env_dir("GEMINI_CLI_HOME").unwrap_or(environment.gemini_home);
        environment.pi = env_dir("PI_CODING_AGENT_DIR").unwrap_or(environment.pi);
        environment.path = search_path;
        Ok(environment)
    }

    /// Builds an environment rooted at `home`, optionally overriding the data
    /// directory. Primarily used by tests and `SKILLDOCK_HOME`.
    pub fn under(home: PathBuf, data: Option<PathBuf>) -> Self {
        Self {
            config: home.join(".config"),
            data: data.unwrap_or_else(|| home.join(".local/share/skilldock")),
            codex: home.join(".codex"),
            claude: home.join(".claude"),
            gemini_home: home.clone(),
            pi: home.join(".pi/agent"),
            home,
            path: Vec::new(),
        }
    }
}

/// Reads an environment variable as an absolute directory path; relative
/// values are ignored so a stray variable cannot redirect discovery.
fn env_dir(variable: &str) -> Option<PathBuf> {
    env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// A tool known to read skills, and whether it was detected.
#[derive(Clone, Debug)]
pub struct Harness {
    /// Display name of the tool.
    pub name: String,
    /// Whether the tool's config directory or executable was found.
    pub present: bool,
}

/// Whether an installation is a directory package or a single Markdown file.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Shape {
    /// A directory containing `SKILL.md`.
    Directory,
    /// A standalone `.md` document.
    File,
}

/// One skill entry found in a tool's skills directory.
#[derive(Clone, Debug)]
pub struct Installation {
    /// Display name, from the front matter when readable, else the entry name.
    pub name: String,
    /// Description from the front matter.
    pub description: String,
    /// The entry path as found; may be a symlink.
    pub path: PathBuf,
    /// Canonical skills directory this entry was found under.
    pub root: PathBuf,
    /// Canonical package target, or `None` when the entry is a broken link.
    pub target: Option<PathBuf>,
    /// Raw symlink target, or `None` when the entry is not a symlink.
    pub link: Option<PathBuf>,
    /// Shape inferred from the target.
    pub shape: Shape,
    /// Tools that read this entry through the root's layout.
    pub readers: Vec<String>,
    /// Non-fatal problem with the package or name.
    pub warning: Option<Text>,
    /// Hash of the document text, used to detect external edits.
    pub document_revision: Option<blake3::Hash>,
}

impl Installation {
    /// Returns the `SKILL.md` path for a directory package, or the document
    /// itself for a file package. `None` when the link is broken.
    pub fn document(&self) -> Option<PathBuf> {
        self.target.as_ref().map(|target| match self.shape {
            Shape::Directory => target.join(SKILL_FILE),
            Shape::File => target.clone(),
        })
    }
}

/// A path paired with a user-facing scan or operation problem.
#[derive(Clone, Debug)]
pub struct Diagnostic {
    /// Location the message refers to; may be empty for general notices.
    pub path: PathBuf,
    /// Localized explanation.
    pub message: Text,
}

/// A user-registered skills directory and the tool name it belongs to.
#[derive(Clone, Debug)]
pub struct CustomRoot {
    /// Tool name supplied by the user.
    pub harness: String,
    /// Directory to scan; canonicalized during scanning.
    pub path: PathBuf,
}

/// Where a tool looks for skills inside a root.
///
/// `depth` is the maximum directory nesting below the root; `plain_files`
/// additionally accepts standalone `.md` files directly in the root.
#[derive(Clone, Copy, Debug)]
struct Layout {
    /// Maximum directory nesting a skill may sit at.
    depth: usize,
    /// Whether standalone `.md` files directly in the root are accepted.
    plain_files: bool,
}

impl Layout {
    /// Skills directly inside the root: `skills/<name>/SKILL.md`.
    const DIRECT: Self = Self {
        depth: 1,
        plain_files: false,
    };
    /// Nested skill folders, up to six directory levels.
    const NESTED: Self = Self {
        depth: 6,
        plain_files: false,
    };
    /// Nested folders plus standalone Markdown files, as Pi and OpenCode read.
    const LOOSE: Self = Self {
        depth: 6,
        plain_files: true,
    };

    /// Returns whether a package of `shape` at `depth` is visible to this tool.
    fn supports(self, shape: Shape, depth: usize) -> bool {
        match shape {
            Shape::Directory => (1..=self.depth).contains(&depth),
            Shape::File => depth == 1 && self.plain_files,
        }
    }
}

/// One canonical skills directory, merged with every tool that reads it.
///
/// Hidden invariant: `layouts` has one entry per reader, and scanning walks to
/// the deepest layout. Installations are then filtered by `readers_for`, so a
/// depth valid for one tool does not make the entry visible to another.
#[derive(Clone, Debug)]
pub struct Root {
    /// Canonical directory path.
    pub path: PathBuf,
    /// Tools that read this directory.
    pub readers: Vec<String>,
    /// Readers SkillDock should create new links for.
    pub preferred: Vec<String>,
    /// Whether the directory exists and is readable.
    pub available: bool,
    /// Whether the path is unusable (occupied by a file, missing, or reserved).
    pub blocked: bool,
    /// Whether this is Claude Code's built-in `skills` directory.
    claude_skills: bool,
    /// Layout contributed by each reader.
    layouts: BTreeMap<String, Layout>,
}

impl Root {
    /// Claude Code manages `skills/synced` itself at its built-in root, so
    /// SkillDock must never create or remove that entry.
    pub(crate) fn reserves(&self, path: &Path) -> bool {
        self.claude_skills
            && path.parent() == Some(&self.path)
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("synced"))
    }

    /// Returns the tools that can read a package of `shape` at `depth`.
    pub(crate) fn readers_for(&self, shape: Shape, depth: usize) -> Vec<String> {
        self.layouts
            .iter()
            .filter(|(_, layout)| layout.supports(shape, depth))
            .map(|(name, _)| name.clone())
            .collect()
    }
}

/// Result of one discovery pass.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    /// Merged, canonical skill roots.
    pub roots: Vec<Root>,
    /// Known tools and their detection state.
    pub harnesses: Vec<Harness>,
    /// Discovered installations, sorted by name then path.
    pub installations: Vec<Installation>,
    /// Non-fatal problems found during the scan.
    pub diagnostics: Vec<Diagnostic>,
}

/// Layouts of the cross-tool Agent Skills directories (`~/.agents/skills`).
///
/// The directory is scanned once; each entry here contributes a reader and
/// its layout to the merged root.
const SHARED: &[(&str, Layout)] = &[
    ("Amp", Layout::NESTED),
    ("Codex", Layout::NESTED),
    ("Copilot CLI", Layout::DIRECT),
    ("Cursor", Layout::DIRECT),
    ("Gemini CLI", Layout::DIRECT),
    ("Kiro", Layout::DIRECT),
    ("OpenClaw", Layout::DIRECT),
    ("OpenCode", Layout::LOOSE),
    ("Pi", Layout::NESTED),
    ("Zed", Layout::DIRECT),
];

/// Static description of a tool before its roots are merged.
struct Definition {
    /// Display name of the tool.
    name: &'static str,
    /// Executable name searched for on `PATH`.
    executable: &'static str,
    /// Directory that indicates the tool is installed.
    config: PathBuf,
    /// Candidate roots with their layout and preferred flag.
    roots: Vec<(PathBuf, Layout, bool)>,
}

/// Returns every known tool with the roots it reads.
///
/// The boolean marks a root as preferred: the directory SkillDock should write
/// new links into when that tool is selected. Fallback roots such as
/// `~/.claude/skills` are scanned but not preferred for tools that only read
/// them for compatibility.
fn definitions(environment: &Environment) -> Vec<Definition> {
    let home = &environment.home;
    let config = &environment.config;
    let single = |name, executable, config: PathBuf, layout| Definition {
        name,
        executable,
        roots: vec![(config.join("skills"), layout, true)],
        config,
    };
    let claude_skills = environment.claude.join("skills");
    let shared_config = config.join("agents/skills");
    let opencode = config.join("opencode");
    let amp = config.join("amp");
    vec![
        Definition {
            name: "Codex",
            executable: "codex",
            config: environment.codex.clone(),
            roots: vec![(environment.codex.join("skills"), Layout::NESTED, false)],
        },
        single(
            "Claude Code",
            "claude",
            environment.claude.clone(),
            Layout::DIRECT,
        ),
        single("Cursor", "cursor", home.join(".cursor"), Layout::DIRECT),
        Definition {
            name: "OpenCode",
            executable: "opencode",
            config: opencode.clone(),
            roots: vec![
                (opencode.join("skills"), Layout::LOOSE, true),
                (claude_skills.clone(), Layout::LOOSE, false),
            ],
        },
        single(
            "Gemini CLI",
            "gemini",
            environment.gemini_home.join(".gemini"),
            Layout::DIRECT,
        ),
        single(
            "Copilot CLI",
            "copilot",
            home.join(".copilot"),
            Layout::DIRECT,
        ),
        single("Pi", "pi", environment.pi.clone(), Layout::LOOSE),
        Definition {
            name: "Amp",
            executable: "amp",
            config: amp.clone(),
            roots: vec![
                (shared_config, Layout::NESTED, true),
                (amp.join("skills"), Layout::NESTED, false),
                (claude_skills, Layout::NESTED, false),
            ],
        },
        Definition {
            name: "Zed",
            executable: "zed",
            config: config.join("zed"),
            roots: vec![],
        },
        single("Kiro", "kiro-cli", home.join(".kiro"), Layout::DIRECT),
        single(
            "Windsurf",
            "windsurf",
            home.join(".codeium/windsurf"),
            Layout::DIRECT,
        ),
        single(
            "OpenClaw",
            "openclaw",
            home.join(".openclaw"),
            Layout::DIRECT,
        ),
    ]
}

/// Discovers roots, merges readers, and walks every available root.
///
/// `custom_roots` come from the database and are treated as present tools.
/// Roots that overlap the data directory are rejected: the library cannot be
/// both a source and a destination.
///
/// Hidden invariants: a root blocked by a scan problem is reported but not
/// walked; the Claude reserved-directory flag is set after all roots merge, so
/// a custom root that canonicalizes to the built-in path inherits it.
pub(crate) fn scan(
    environment: &Environment,
    custom_roots: &[CustomRoot],
    mut files: Option<&mut FileCache>,
) -> Scan {
    let mut result = Scan::default();
    let mut roots = BTreeMap::new();
    let mut harnesses = BTreeMap::new();
    let shared = environment.home.join(".agents/skills");
    let gemini_shared = environment.gemini_home.join(".agents/skills");
    let opens = definitions(environment);
    let data = canonical_location(&environment.data).unwrap_or_else(|_| environment.data.clone());

    for definition in opens {
        let present = definition.config.is_dir()
            || definition
                .roots
                .iter()
                .any(|(path, _, preferred)| *preferred && path.is_dir())
            || environment.path.iter().any(|dir| {
                let executable = dir.join(definition.executable);
                executable.is_file()
                    && (definition.name != "Pi"
                        || accessat(CWD, &executable, Access::EXEC_OK, AtFlags::EACCESS).is_ok())
            });
        harnesses.insert(definition.name.to_owned(), present);
        for (path, layout, preferred) in definition.roots {
            add_root(
                &mut roots,
                &mut result.diagnostics,
                &data,
                &path,
                definition.name,
                layout,
                preferred,
            );
        }
    }
    for (harness, layout) in SHARED {
        let path = if *harness == "Gemini CLI" {
            &gemini_shared
        } else {
            &shared
        };
        add_root(
            &mut roots,
            &mut result.diagnostics,
            &data,
            path,
            harness,
            *layout,
            true,
        );
    }
    for custom in custom_roots {
        harnesses.insert(custom.harness.clone(), true);
        add_root(
            &mut roots,
            &mut result.diagnostics,
            &data,
            &custom.path,
            &custom.harness,
            Layout::NESTED,
            true,
        );
    }

    if let Ok(claude_skills) = canonical_location(&environment.claude.join("skills"))
        && let Some(root) = roots.get_mut(&claude_skills)
    {
        root.claude_skills = true;
    }
    for root in roots.values_mut() {
        if root.blocked {
            continue;
        }
        let before_scan = result.diagnostics.len();
        match fs::metadata(&root.path) {
            Ok(info) if info.is_dir() => {
                let depth = root
                    .layouts
                    .values()
                    .map(|layout| layout.depth)
                    .max()
                    .unwrap_or(0);
                let mut walk = Walk {
                    root,
                    depth,
                    data: &data,
                    result: &mut result,
                    files: files.as_deref_mut(),
                };
                walk.directory(&root.path, 1, &mut BTreeSet::new());
            }
            Ok(_) => result.diagnostics.push(Diagnostic {
                path: root.path.clone(),
                message: Text::new(
                    "A file occupies the skills directory path",
                    "技能目录位置被文件占用",
                ),
            }),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => result.diagnostics.push(Diagnostic {
                path: root.path.clone(),
                message: Text::plain(error.to_string()),
            }),
        }
        root.blocked = result.diagnostics[before_scan..]
            .iter()
            .any(|issue| issue.path == root.path);
        // Only a problem with the root itself blocks it. Issues inside child
        // entries are reported but leave the rest of the root scannable.
    }
    result
        .installations
        .sort_by(|left, right| (&left.name, &left.path).cmp(&(&right.name, &right.path)));
    result.roots = roots.into_values().collect();
    result.harnesses = harnesses
        .into_iter()
        .map(|(name, present)| Harness { name, present })
        .collect();
    result
}

/// Adds `path` to the merged root map, or extends the root another tool
/// already registered.
///
/// A path that cannot be canonicalized is recorded as blocked rather than
/// dropped, so the UI can show the problem and offer a retry.
fn add_root(
    roots: &mut BTreeMap<PathBuf, Root>,
    diagnostics: &mut Vec<Diagnostic>,
    data: &Path,
    path: &Path,
    harness: &str,
    layout: Layout,
    preferred: bool,
) {
    let (path, blocked) = match canonical_location(path) {
        Ok(path) => (path, false),
        Err(error) => {
            diagnostics.push(Diagnostic {
                path: path.to_owned(),
                message: Text::plain(error.to_string()),
            });
            (path.to_owned(), true)
        }
    };
    if path.starts_with(data) || data.starts_with(&path) {
        diagnostics.push(Diagnostic {
            path,
            message: Text::new(
                "A skill source cannot overlap the SkillDock data directory",
                "技能来源不能与 SkillDock 数据目录重叠",
            ),
        });
        return;
    }
    let root = roots.entry(path.clone()).or_insert_with(|| Root {
        available: !blocked && path.is_dir(),
        blocked,
        claude_skills: false,
        path,
        readers: Vec::new(),
        preferred: Vec::new(),
        layouts: BTreeMap::new(),
    });
    if !root.readers.iter().any(|name| name == harness) {
        root.readers.push(harness.to_owned());
    }
    root.layouts
        .entry(harness.to_owned())
        .and_modify(|current| {
            current.depth = current.depth.max(layout.depth);
            current.plain_files |= layout.plain_files;
        })
        .or_insert(layout);
    if preferred && !root.preferred.iter().any(|name| name == harness) {
        root.preferred.push(harness.to_owned());
    }
}

/// One root traversal.
///
/// `seen` stores canonical directory paths, preventing symlink cycles from
/// recursing forever; `data` excludes the library's own packages from being
/// rediscovered as skill sources.
struct Walk<'a> {
    root: &'a Root,
    depth: usize,
    data: &'a Path,
    result: &'a mut Scan,
    files: Option<&'a mut FileCache>,
}

impl Walk<'_> {
    /// Recursively walks `path`, skipping directories already visited in this
    /// traversal.
    fn directory(&mut self, path: &Path, depth: usize, seen: &mut BTreeSet<PathBuf>) {
        let actual_path = match path.canonicalize() {
            Ok(actual_path) => actual_path,
            Err(error) => {
                self.diagnostic(path, Text::plain(error.to_string()));
                return;
            }
        };
        if !seen.insert(actual_path) {
            return;
        }
        let entries = match fs::read_dir(path) {
            Ok(entries) => entries,
            Err(error) => {
                self.diagnostic(path, Text::plain(error.to_string()));
                return;
            }
        };
        for entry in entries {
            match entry {
                Ok(entry) => self.entry(&entry.path(), depth, seen),
                Err(error) => self.diagnostic(path, Text::plain(error.to_string())),
            }
        }
    }

    /// Classifies one directory entry as a skill installation, a folder to
    /// descend into, or an ignored entry.
    ///
    /// Hidden invariants:
    /// - dot entries and `node_modules` are never skills;
    /// - a directory without `SKILL.md` may be descended into, but a directory
    ///   that has one is itself the package;
    /// - broken symlinks are reported but still listed, so they can be
    ///   diagnosed and deleted;
    /// - the document must canonicalize inside the package.
    fn entry(&mut self, path: &Path, depth: usize, seen: &mut BTreeSet<PathBuf>) {
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            self.diagnostic(
                path,
                Text::new(
                    "Skill names must be valid UTF-8",
                    "技能名称必须是有效的 UTF-8",
                ),
            );
            return;
        };
        if file_name.starts_with('.') || file_name == "node_modules" {
            return;
        }
        if self.root.reserves(path) {
            return;
        }
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) => {
                self.diagnostic(path, Text::plain(error.to_string()));
                return;
            }
        };
        let is_link = metadata.is_symlink();
        let link = is_link.then(|| fs::read_link(path).ok()).flatten();
        let target = match path.canonicalize() {
            Ok(target) => target,
            Err(error) => {
                let warning = if is_link && error.kind() == ErrorKind::NotFound {
                    Text::new("The skill link's target is missing", "技能链接的目标不存在")
                } else {
                    Text::new(
                        format!("Could not resolve the path: {error}"),
                        format!("无法解析路径：{error}"),
                    )
                };
                self.diagnostic(path, warning.clone());
                if is_link {
                    let shape = if path.extension().is_some_and(|ext| ext == "md") {
                        Shape::File
                    } else {
                        Shape::Directory
                    };
                    let readers = self.root.readers_for(shape, depth);
                    if !readers.is_empty() {
                        self.result.installations.push(Installation {
                            name: path
                                .file_stem()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                            path: path.to_owned(),
                            root: self.root.path.clone(),
                            readers,
                            target: None,
                            link,
                            shape,
                            description: String::new(),
                            warning: Some(warning),
                            document_revision: None,
                        });
                    }
                }
                return;
            }
        };

        let (shape, document) = if target.is_dir() {
            let document = target.join(SKILL_FILE);
            match fs::symlink_metadata(&document) {
                Ok(_) => (Shape::Directory, document),
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    if depth < self.depth && !is_link && !target.starts_with(self.data) {
                        self.directory(path, depth + 1, seen);
                    }
                    return;
                }
                Err(error) => {
                    self.diagnostic(path, Text::plain(error.to_string()));
                    return;
                }
            }
        } else if target.is_file() && file_name.ends_with(".md") && file_name != SKILL_FILE {
            (Shape::File, target.clone())
        } else {
            return;
        };

        let readers = self.root.readers_for(shape, depth);
        if readers.is_empty() {
            return;
        }
        let fallback = match shape {
            Shape::Directory => file_name,
            Shape::File => path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or(file_name),
        };
        let safe_document = document.canonicalize().ok().filter(|actual| {
            actual.is_file() && (shape == Shape::File || actual.starts_with(&target))
        });
        let summary = safe_document
            .ok_or_else(|| {
                Text::new(
                    "The skill document is outside its skill folder or cannot be read",
                    "技能文档不在技能目录内，或无法读取",
                )
            })
            .and_then(|document| {
                document_summary(&document, self.files.as_deref_mut())
                    .map_err(|error| Text::from_error(&error))
            });
        let document_revision = summary.as_ref().ok().map(|summary| summary.revision);
        let (name, description, warning) =
            self.metadata(summary.and_then(|summary| summary.metadata), fallback);
        self.result.installations.push(Installation {
            name,
            description,
            path: path.to_owned(),
            root: self.root.path.clone(),
            target: Some(target),
            link,
            shape,
            readers,
            warning,
            document_revision,
        });
    }

    /// Derives display metadata, falling back to the folder name with a
    /// warning when the front matter is missing, invalid, or disagrees with
    /// the folder name.
    fn metadata(
        &self,
        metadata: std::result::Result<Metadata, Text>,
        fallback: &str,
    ) -> (String, String, Option<Text>) {
        match metadata {
            Ok(metadata) if valid_name(&metadata.name) => {
                let warning = (metadata.name != fallback).then(|| {
                    Text::new(
                        format!("The folder name ({fallback}) differs from the skill name"),
                        format!("目录名称与声明的技能名称不同（{fallback}）"),
                    )
                });
                (metadata.name, metadata.description, warning)
            }
            Ok(_) => (
                fallback.to_owned(),
                String::new(),
                Some(Text::new("The skill name is invalid", "技能名称需要修正")),
            ),
            Err(error) => (fallback.to_owned(), String::new(), Some(error)),
        }
    }

    /// Records a scan problem at `path`.
    fn diagnostic(&mut self, path: &Path, message: Text) {
        self.result.diagnostics.push(Diagnostic {
            path: path.to_owned(),
            message,
        });
    }
}

/// Resolves `path` to an absolute canonical location, allowing a missing
/// suffix so a root that will be created later can still be registered.
///
/// Relative paths and `..` components are rejected: stored roots must not move
/// when their parent changes or a link is retargeted.
pub(crate) fn canonical_location(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        bail!(Text::new(
            "Enter an absolute path without .. components",
            "需要不包含 .. 的绝对路径"
        ));
    }
    match path.canonicalize() {
        Ok(actual) => Ok(actual),
        Err(error) if error.kind() == ErrorKind::NotFound && !path.is_symlink() => {
            let parent = path.parent().ok_or(error)?;
            Ok(canonical_location(parent)?.join(path.file_name().unwrap_or_default()))
        }
        Err(error) => Err(error.into()),
    }
}
