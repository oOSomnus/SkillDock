use crate::i18n::LocalizedText as Text;

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

use anyhow::{Result, bail};
use rustix::fs::{Access, AtFlags, CWD, accessat};

use crate::package::{SKILL_FILE, parse_metadata, read_document, valid_name};

#[derive(Clone, Debug)]
pub struct Environment {
    pub home: PathBuf,
    pub config: PathBuf,
    pub data: PathBuf,
    pub codex: PathBuf,
    pub claude: PathBuf,
    pub gemini_home: PathBuf,
    pub pi: PathBuf,
    pub path: Vec<PathBuf>,
}

impl Environment {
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

fn env_dir(variable: &str) -> Option<PathBuf> {
    env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

#[derive(Clone, Debug)]
pub struct Harness {
    pub name: String,
    pub present: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Shape {
    Directory,
    File,
}

#[derive(Clone, Debug)]
pub struct Installation {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub root: PathBuf,
    pub target: Option<PathBuf>,
    pub link: Option<PathBuf>,
    pub shape: Shape,
    pub readers: Vec<String>,
    pub warning: Option<Text>,
    pub document_revision: Option<blake3::Hash>,
}

impl Installation {
    pub fn document(&self) -> Option<PathBuf> {
        self.target.as_ref().map(|target| match self.shape {
            Shape::Directory => target.join(SKILL_FILE),
            Shape::File => target.clone(),
        })
    }
}

#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub path: PathBuf,
    pub message: Text,
}

#[derive(Clone, Debug)]
pub struct CustomRoot {
    pub harness: String,
    pub path: PathBuf,
}

#[derive(Clone, Copy, Debug)]
struct Layout {
    depth: usize,
    plain_files: bool,
}

impl Layout {
    const DIRECT: Self = Self {
        depth: 1,
        plain_files: false,
    };
    const NESTED: Self = Self {
        depth: 6,
        plain_files: false,
    };
    const LOOSE: Self = Self {
        depth: 6,
        plain_files: true,
    };

    fn supports(self, shape: Shape, depth: usize) -> bool {
        match shape {
            Shape::Directory => (1..=self.depth).contains(&depth),
            Shape::File => depth == 1 && self.plain_files,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Root {
    pub path: PathBuf,
    pub readers: Vec<String>,
    pub preferred: Vec<String>,
    pub available: bool,
    pub blocked: bool,
    claude_skills: bool,
    layouts: BTreeMap<String, Layout>,
}

impl Root {
    pub(crate) fn reserves(&self, path: &Path) -> bool {
        self.claude_skills
            && path.parent() == Some(&self.path)
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("synced"))
    }

    pub(crate) fn readers_for(&self, shape: Shape, depth: usize) -> Vec<String> {
        self.layouts
            .iter()
            .filter(|(_, layout)| layout.supports(shape, depth))
            .map(|(name, _)| name.clone())
            .collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub roots: Vec<Root>,
    pub harnesses: Vec<Harness>,
    pub installations: Vec<Installation>,
    pub diagnostics: Vec<Diagnostic>,
}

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

struct Definition {
    name: &'static str,
    executable: &'static str,
    config: PathBuf,
    roots: Vec<(PathBuf, Layout, bool)>,
}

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

pub(crate) fn scan(environment: &Environment, custom_roots: &[CustomRoot]) -> Scan {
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

struct Walk<'a> {
    root: &'a Root,
    depth: usize,
    data: &'a Path,
    result: &'a mut Scan,
}

impl Walk<'_> {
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
        let text = safe_document
            .ok_or_else(|| {
                Text::new(
                    "The skill document is outside its skill folder or cannot be read",
                    "技能文档不在技能目录内，或无法读取",
                )
                .into()
            })
            .and_then(|document| read_document(&document));
        let document_revision = text.as_ref().ok().map(|text| blake3::hash(text.as_bytes()));
        let (name, description, warning) = self.metadata(text, fallback);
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

    fn metadata(&self, text: Result<String>, fallback: &str) -> (String, String, Option<Text>) {
        match text.and_then(|text| parse_metadata(&text)) {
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
            Err(error) => (
                fallback.to_owned(),
                String::new(),
                Some(Text::from_error(&error)),
            ),
        }
    }

    fn diagnostic(&mut self, path: &Path, message: Text) {
        self.result.diagnostics.push(Diagnostic {
            path: path.to_owned(),
            message,
        });
    }
}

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
