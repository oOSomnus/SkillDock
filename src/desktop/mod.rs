mod preview;
mod theme;
mod views;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::Result;
use gpui::{AppContext, Context, Entity, PathPromptOptions, Subscription, Window, actions};
use gpui_component::input::{InputEvent, InputState};
use skilldock::{
    discovery::Environment,
    i18n::{Language, LocalizedContext, LocalizedText as Text},
    library::{
        Appearance, Choice, Document, Entry, Library, LinkPlan, Report, SkillGroup, Snapshot,
    },
};

actions!(skilldock, [Find, Save, Reload]);

#[derive(Clone, Debug, PartialEq)]
enum Selection {
    Library(String),
    Source(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tab {
    Read,
    Edit,
    Deploy,
    Sources,
}

#[derive(Clone, Debug)]
struct Migration {
    entries: Vec<Entry>,
    checked: BTreeSet<PathBuf>,
    choice: Choice,
    first_run: bool,
    group: Option<String>,
}

impl Migration {
    fn set_checked(&mut self, path: PathBuf) {
        if !self.checked.remove(&path) {
            self.checked.insert(path);
        }
    }

    fn chosen(&self) -> Vec<Entry> {
        self.entries
            .iter()
            .filter(|entry| self.checked.contains(&entry.source.path))
            .cloned()
            .collect()
    }
}

#[derive(Default)]
enum Panel {
    #[default]
    Detail,
    Migration(Migration),
    Targets,
    AddRoot(Option<PathBuf>),
    Link(LinkPlan),
    History,
    Issues,
}

#[derive(Default, PartialEq)]
enum Filter {
    #[default]
    All,
    Conflicts,
    Harness(String),
}

pub struct Desktop {
    engine: Arc<Mutex<Option<Library>>>,
    data: PathBuf,
    snapshot: Snapshot,
    initialized: bool,
    appearance: Appearance,
    language: Language,
    busy: bool,
    group: Option<String>,
    selection: Option<Selection>,
    document: Option<Document>,
    rendered: Option<preview::Preview>,
    tab: Tab,
    panel: Panel,
    filter: Filter,
    show_filters: bool,
    search: Entity<InputState>,
    editor: Entity<InputState>,
    harness_field: Entity<InputState>,
    path_field: Entity<InputState>,
    add_folder_visit: u64,
    folder_picker_visit: Option<u64>,
    notice: Option<(Text, bool)>,
    report: Report,
    _subscriptions: Vec<Subscription>,
}

impl Desktop {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        theme::apply(Appearance::System, window, cx);
        let language = Language::system();
        apply_widget_locale(language);
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(search_placeholder(language)));
        let editor = cx.new(|cx| InputState::new(window, cx).multi_line(true).soft_wrap(true));
        let harness_field =
            cx.new(|cx| InputState::new(window, cx).placeholder(tool_placeholder(language)));
        let path_field = cx.new(|cx| InputState::new(window, cx).placeholder("/home/…/skills"));
        let mut subscriptions: Vec<_> = [&search, &editor]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        subscriptions.push(cx.observe_window_appearance(window, |this, window, cx| {
            if this.appearance == Appearance::System {
                theme::apply(this.appearance, window, cx);
                cx.notify();
            }
        }));

        let mut this = Self {
            engine: Arc::new(Mutex::new(None)),
            data: PathBuf::new(),
            snapshot: Snapshot::default(),
            initialized: false,
            appearance: Appearance::System,
            language,
            busy: false,
            group: None,
            selection: None,
            document: None,
            rendered: None,
            tab: Tab::Read,
            panel: Panel::Detail,
            filter: Filter::All,
            show_filters: false,
            search,
            editor,
            harness_field,
            path_field,
            add_folder_visit: 0,
            folder_picker_visit: None,
            notice: None,
            report: Report::default(),
            _subscriptions: subscriptions,
        };
        this.refresh(window, cx);
        this
    }

    fn work<T: Send + 'static>(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        job: impl FnOnce(&mut Library) -> Result<T> + Send + 'static,
        done: impl FnOnce(&mut Desktop, T, &mut Window, &mut Context<Desktop>) + 'static,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.notice = None;
        cx.notify();
        let engine = self.engine.clone();
        let task = cx.background_executor().spawn(async move {
            let mut engine = engine.lock().map_err(|_| {
                anyhow::anyhow!(Text::new(
                    "The library worker stopped",
                    "资料库处理线程已停止"
                ))
            })?;
            if engine.is_none() {
                *engine = Some(Library::open(Environment::current()?)?);
            }
            job(engine.as_mut().expect("initialized library"))
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = cx.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.busy = false;
                    match result {
                        Ok(value) => done(this, value, window, cx),
                        Err(error) => this.notice = Some((Text::from_error(&error), true)),
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    fn refresh(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.may_leave(cx) {
            return;
        }
        self.work(
            window,
            cx,
            |library| {
                Ok((
                    library.data_dir().to_owned(),
                    library.appearance()?,
                    library.language()?,
                    library.snapshot()?,
                ))
            },
            |this, (data, appearance, language, snapshot), window, cx| {
                this.data = data;
                if let Some(language) = language {
                    this.apply_language(language, window, cx);
                }
                if this.appearance != appearance {
                    this.appearance = appearance;
                    theme::apply(appearance, window, cx);
                }
                let show_first_run = !this.initialized && snapshot.first_run;
                this.initialized = true;
                this.receive_snapshot(snapshot);
                if show_first_run {
                    this.show_migration(true, None);
                } else if let Panel::Migration(plan) = &this.panel {
                    this.show_migration(plan.first_run, plan.group.clone());
                } else if matches!(this.panel, Panel::Detail) {
                    this.load_selected(window, cx);
                }
            },
        );
    }

    fn choose_appearance(
        &mut self,
        appearance: Appearance,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.appearance == appearance {
            return;
        }
        self.work(
            window,
            cx,
            move |library| library.set_appearance(appearance),
            move |this, (), window, cx| {
                this.appearance = appearance;
                theme::apply(appearance, window, cx);
            },
        );
    }

    fn choose_language(&mut self, language: Language, window: &Window, cx: &mut Context<Self>) {
        if self.language == language {
            return;
        }
        let notice = self.notice.clone();
        self.work(
            window,
            cx,
            move |library| library.set_language(language),
            move |this, (), window, cx| {
                this.apply_language(language, window, cx);
                this.notice = notice;
            },
        );
    }

    fn apply_language(&mut self, language: Language, window: &mut Window, cx: &mut Context<Self>) {
        if self.language == language {
            return;
        }
        self.language = language;
        apply_widget_locale(language);
        self.search.update(cx, |input, cx| {
            input.set_placeholder(search_placeholder(language), window, cx);
        });
        self.harness_field.update(cx, |input, cx| {
            input.set_placeholder(tool_placeholder(language), window, cx);
        });
    }

    fn receive_snapshot(&mut self, snapshot: Snapshot) {
        self.snapshot = snapshot;
        self.document = None;
        self.rendered = None;
        if !self
            .snapshot
            .groups
            .iter()
            .any(|group| Some(&group.name) == self.group.as_ref())
        {
            self.group = self.snapshot.groups.first().map(|group| group.name.clone());
            self.selection = None;
        }
        self.normalize_selection();
    }

    fn group(&self) -> Option<&SkillGroup> {
        self.snapshot
            .groups
            .iter()
            .find(|group| Some(&group.name) == self.group.as_ref())
    }

    fn normalize_selection(&mut self) {
        let current = self.selection.as_ref();
        self.selection = self.group().and_then(|group| {
            let matching = match current {
                Some(Selection::Library(id)) => {
                    group.variants.iter().any(|variant| &variant.id == id)
                }
                Some(Selection::Source(path)) => {
                    group.entries.iter().any(|entry| &entry.source.path == path)
                }
                None => false,
            };
            if matching {
                return current.cloned();
            }
            group
                .variants
                .first()
                .map(|variant| Selection::Library(variant.id.clone()))
                .or_else(|| {
                    group
                        .entries
                        .first()
                        .map(|entry| Selection::Source(entry.source.path.clone()))
                })
        });
    }

    fn change_group(&mut self, name: String, window: &Window, cx: &mut Context<Self>) {
        if self.busy || !self.may_leave(cx) {
            return;
        }
        if self.group.as_ref() != Some(&name) {
            self.group = Some(name);
            self.selection = None;
        }
        self.normalize_selection();
        self.panel = Panel::Detail;
        let tab = if self.group().is_some_and(|group| group.conflict()) {
            Tab::Sources
        } else {
            Tab::Read
        };
        self.tab = tab;
        self.load_selected(window, cx);
    }

    fn load_selected(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.document = None;
        self.rendered = None;
        let Some(selection) = self.selection.clone() else {
            return;
        };
        let info = match &selection {
            Selection::Library(_) => None,
            Selection::Source(path) => self.group().and_then(|group| {
                group
                    .entries
                    .iter()
                    .find(|entry| &entry.source.path == path)
                    .cloned()
            }),
        };
        self.work(
            window,
            cx,
            move |library| match selection {
                Selection::Library(id) => library.read_variant(&id),
                Selection::Source(_) => library.read_entry(&info.localized(Text::new(
                    "There is no readable skill document",
                    "没有可读的技能文档",
                ))?),
            },
            |this, document, window, cx| this.show_document(document, window, cx),
        );
    }

    fn show_document(&mut self, document: Document, window: &mut Window, cx: &mut Context<Self>) {
        self.rendered = Some(preview::Preview::new(document.body()));
        self.editor.update(cx, |input, cx| {
            input.set_value(document.text.clone(), window, cx)
        });
        self.document = Some(document);
    }

    fn dirty(&self, cx: &Context<Self>) -> bool {
        self.tab == Tab::Edit
            && self
                .document
                .as_ref()
                .is_some_and(|document| self.editor.read(cx).value().as_ref() != document.text)
    }

    pub(super) fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        !self.busy && self.may_leave(cx)
    }

    fn may_leave(&mut self, cx: &mut Context<Self>) -> bool {
        if self.dirty(cx) {
            self.notice = Some((
                Text::new(
                    "Save or discard your changes first.",
                    "请先保存或放弃更改。",
                ),
                true,
            ));
            cx.notify();
            false
        } else {
            true
        }
    }

    fn save(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.dirty(cx) {
            return;
        }
        let (Some(Selection::Library(id)), Some(document)) =
            (self.selection.clone(), self.document.as_ref())
        else {
            return;
        };
        let revision = document.revision;
        let text = self.editor.read(cx).value().to_string();
        self.work(
            window,
            cx,
            move |library| {
                let document = library.save(&id, revision, &text)?;
                Ok((document, library.snapshot()))
            },
            |this, (document, snapshot), window, cx| {
                let refresh_error = match snapshot {
                    Ok(snapshot) => {
                        this.receive_snapshot(snapshot);
                        None
                    }
                    Err(error) => Some(error),
                };
                this.show_document(document, window, cx);
                this.notice = Some(match refresh_error {
                    Some(error) => (
                        Text::from_error(&error).prefixed(Text::new(
                            "Saved, but could not refresh the library",
                            "已保存，但无法刷新资料库",
                        )),
                        true,
                    ),
                    None => (
                        Text::new(
                            "Saved. Linked tools can read the updated file.",
                            "已保存。使用此版本的工具可以读取更新后的文件。",
                        ),
                        false,
                    ),
                });
            },
        );
    }

    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.tab = Tab::Read;
        self.load_selected(window, cx);
    }

    fn change_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || (self.tab != tab && !self.may_leave(cx)) {
            return;
        }
        self.tab = tab;
        if tab == Tab::Edit {
            self.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
        cx.notify();
    }

    fn open_panel(&mut self, panel: Panel, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !self.may_leave(cx) {
            return;
        }
        let returning = matches!(panel, Panel::Detail);
        if matches!(panel, Panel::AddRoot(_)) {
            self.add_folder_visit += 1;
        }
        self.panel = panel;
        if returning && self.document.is_none() {
            self.load_selected(window, cx);
        }
        cx.notify();
    }

    fn show_migration(&mut self, first_run: bool, group: Option<String>) {
        let (entries, checked) = if let Some(name) = &group {
            let entries: Vec<_> = self
                .snapshot
                .groups
                .iter()
                .find(|group| &group.name == name)
                .map(|group| {
                    group
                        .entries
                        .iter()
                        .filter(|entry| entry.adoptable())
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let checked = entries
                .iter()
                .filter(|entry| entry.source.link.is_none())
                .map(|entry| entry.source.path.clone())
                .collect();
            (entries, checked)
        } else {
            let entries = self.snapshot.suggested_migrations();
            let checked = entries
                .iter()
                .map(|entry| entry.source.path.clone())
                .collect();
            (entries, checked)
        };
        self.panel = Panel::Migration(Migration {
            entries,
            checked,
            choice: Choice::KeepVersions,
            first_run,
            group,
        });
    }

    fn run_migration(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Panel::Migration(plan) = &self.panel else {
            return;
        };
        let selections = plan.chosen();
        let choice = plan.choice.clone();
        let finish_first_run = plan.first_run || self.snapshot.first_run;
        self.work(
            window,
            cx,
            move |library| {
                Ok((
                    library.migrate(&selections, choice, finish_first_run)?,
                    library.snapshot()?,
                ))
            },
            |this, (report, snapshot), window, cx| {
                this.accept_report(report, snapshot, window, cx, |count| {
                    Text::new(
                        format!(
                            "Migrated {}.",
                            Language::English.count(count, "location", "locations", "")
                        ),
                        format!("已迁移 {count} 个位置"),
                    )
                });
            },
        );
    }

    fn skip_first_run(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.work(
            window,
            cx,
            |library| {
                library.finish_first_run()?;
                library.snapshot()
            },
            |this, snapshot, window, cx| {
                this.panel = Panel::Detail;
                this.receive_snapshot(snapshot);
                this.load_selected(window, cx);
            },
        );
    }

    fn import(&mut self, entry: Entry, window: &Window, cx: &mut Context<Self>) {
        self.work(
            window,
            cx,
            move |library| Ok((library.import(&entry)?, library.snapshot()?)),
            |this, (variant, snapshot), window, cx| {
                this.group = Some(variant.name);
                this.selection = Some(Selection::Library(variant.id));
                this.panel = Panel::Detail;
                this.tab = Tab::Read;
                this.receive_snapshot(snapshot);
                this.load_selected(window, cx);
            },
        );
    }

    fn plan_links(&mut self, targets: Vec<String>, enable: bool, cx: &mut Context<Self>) {
        let (Some(group), Some(Selection::Library(id))) = (&self.group, &self.selection) else {
            return;
        };
        let plan = self.snapshot.plan_links(group, id, &targets, enable);
        self.panel = Panel::Link(plan);
        cx.notify();
    }

    fn apply_links(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Panel::Link(plan) = &self.panel else {
            return;
        };
        let plan = plan.clone();
        self.work(
            window,
            cx,
            move |library| Ok((library.apply_links(plan)?, library.snapshot()?)),
            |this, (report, snapshot), window, cx| {
                this.accept_report(report, snapshot, window, cx, |count| {
                    Text::new(
                        format!(
                            "Updated {}.",
                            Language::English.count(count, "location", "locations", "")
                        ),
                        format!("已更新 {count} 个位置"),
                    )
                });
            },
        );
    }

    fn accept_report(
        &mut self,
        report: Report,
        snapshot: Snapshot,
        window: &Window,
        cx: &mut Context<Self>,
        notice: impl FnOnce(usize) -> Text,
    ) {
        self.receive_snapshot(snapshot);
        if let Some(Selection::Source(path)) = &self.selection
            && let Some(id) = self.group().and_then(|group| {
                group
                    .entries
                    .iter()
                    .find(|entry| &entry.source.path == path)
                    .and_then(|entry| entry.owned_by.clone())
            })
        {
            self.selection = Some(Selection::Library(id));
        }
        self.report = report;
        self.panel = if self.report.notes.is_empty() {
            Panel::Detail
        } else {
            Panel::Issues
        };
        if matches!(self.panel, Panel::Detail) {
            self.load_selected(window, cx);
        }
        self.notice = Some((notice(self.report.changed), !self.report.notes.is_empty()));
    }

    fn choose_folder(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.folder_picker_visit.is_some() || !matches!(self.panel, Panel::AddRoot(_)) {
            return;
        }
        let visit = self.add_folder_visit;
        self.folder_picker_visit = Some(visit);
        cx.notify();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            directories: true,
            files: false,
            multiple: false,
            prompt: Some(
                self.language
                    .text("Choose a skills directory", "选择技能目录")
                    .into(),
            ),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = picker.await;
            let _ = cx.update(|window, cx| {
                view.update(cx, |this, cx| {
                    if this.folder_picker_visit != Some(visit) {
                        return;
                    }
                    this.folder_picker_visit = None;
                    cx.notify();
                    if this.add_folder_visit != visit || !matches!(this.panel, Panel::AddRoot(_)) {
                        return;
                    }
                    match result {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.into_iter().next() {
                                this.path_field.update(cx, |field, cx| {
                                    field.set_value(path.to_string_lossy().into_owned(), window, cx)
                                });
                                this.panel = Panel::AddRoot(Some(path));
                            }
                        }
                        Err(error) => this.notice = Some((Text::plain(error.to_string()), true)),
                        Ok(Err(error)) => {
                            this.notice = Some((
                                Text::from_error(&error).prefixed(Text::new(
                                    "The folder picker is unavailable. Enter the path instead.",
                                    "目录选择器不可用，请直接输入路径。",
                                )),
                                true,
                            ));
                        }
                        _ => {}
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    fn add_folder(&mut self, window: &Window, cx: &mut Context<Self>) {
        let name = self.harness_field.read(cx).value().trim().to_owned();
        let entered = self.path_field.read(cx).value();
        let path = match &self.panel {
            Panel::AddRoot(Some(path)) if path.to_string_lossy() == entered.as_ref() => {
                path.clone()
            }
            _ => PathBuf::from(entered.trim()),
        };
        self.work(
            window,
            cx,
            move |library| {
                library.add_root(&name, &path)?;
                library.snapshot()
            },
            |this, snapshot, _, _| {
                this.receive_snapshot(snapshot);
                this.panel = Panel::Targets;
                this.notice = Some((
                    Text::new("Directory added and scanned.", "目录已添加并完成扫描。"),
                    false,
                ));
            },
        );
    }

    fn restore(&mut self, id: String, window: &Window, cx: &mut Context<Self>) {
        self.work(
            window,
            cx,
            move |library| {
                library.restore(&id)?;
                library.snapshot()
            },
            |this, snapshot, _, _| {
                this.receive_snapshot(snapshot);
                this.notice = Some((Text::new("Restored to its original location. The library version is still available.", "已恢复到原位置。资料库中的版本仍可使用。"), false));
            },
        );
    }

    fn source_selected(&mut self, selection: Selection, window: &Window, cx: &mut Context<Self>) {
        if !self.may_leave(cx) {
            return;
        }
        self.selection = Some(selection);
        self.panel = Panel::Detail;
        self.tab = Tab::Read;
        self.load_selected(window, cx);
    }
}

fn display_path(path: &Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(relative) = path.strip_prefix(home)
    {
        return format!("~/{}", relative.display());
    }
    path.to_string_lossy().into_owned()
}

fn search_placeholder(language: Language) -> &'static str {
    language.text("Search skills", "搜索技能名称或描述")
}

fn tool_placeholder(language: Language) -> &'static str {
    language.text("For example, Claude Code", "例如 Claude Code")
}

fn apply_widget_locale(language: Language) {
    gpui_component::set_locale(language.text("en", "zh-CN"));
}
