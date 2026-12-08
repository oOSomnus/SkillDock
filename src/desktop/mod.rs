//! GPUI desktop application state and event handling.
//!
//! SQLite and filesystem work is serialized on the background executor.
//! UI state is only mutated on the main thread, and
//! every background result carries the `work_epoch` it was started with so a
//! stale result cannot overwrite newer work.

mod accessibility;
mod preview;
mod theme;
mod views;
mod widgets;

use std::{
    collections::BTreeSet,
    fs::{File, TryLockError},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;
use gpui::{
    AppContext, Context, Entity, FocusHandle, PathPromptOptions, ScrollHandle, Subscription, Task,
    Window, actions,
};
use gpui_component::input::{InputEvent, InputState};
use skilldock::{
    discovery::Environment,
    i18n::{Language, LocalizedContext, LocalizedText as Text},
    library::{
        Appearance, Choice, DeletePlan, DeleteTarget, Document, Entry, Library, LinkPlan,
        MigrationProgress, Report, SkillGroup, Snapshot,
    },
};

// Application key bindings; the actions are handled by the root view.
actions!(skilldock, [Find, Save, Reload]);

/// How often the opened library is rescanned while the window is visible.
const SCAN_INTERVAL: Duration = Duration::from_secs(15);
const LIBRARY_WAIT: Duration = Duration::from_secs(10);

/// Holds the desktop window lock without keeping the library locked between jobs.
struct DesktopLibrary {
    environment: Environment,
    _window_lock: File,
}

impl DesktopLibrary {
    fn open(mut environment: Environment, library: &Library) -> Result<Self> {
        environment.data = library.data_dir().to_owned();
        let window_lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(environment.data.join("window.lock"))?;
        match window_lock.try_lock() {
            Ok(()) => Ok(Self {
                environment,
                _window_lock: window_lock,
            }),
            Err(TryLockError::WouldBlock) => anyhow::bail!(Text::new(
                "Another SkillDock window is using this library",
                "另一个 SkillDock 窗口正在使用资料库",
            )),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }
}

/// The document currently shown in the detail pane.
#[derive(Clone, Debug, PartialEq)]
enum Selection {
    /// A library variant id.
    Library(String),
    /// A source entry path.
    Source(PathBuf),
}

/// Detail pane tabs.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Tab {
    /// Rendered Markdown.
    Read,
    /// Raw document editor.
    Edit,
    /// Per-tool deployment state.
    Deploy,
    /// Sources, library versions, and deletion controls.
    Sources,
}

/// State of the migration preview.
#[derive(Clone, Debug)]
struct Migration {
    /// Entries offered for migration.
    entries: Vec<Entry>,
    /// Paths the user selected.
    checked: BTreeSet<PathBuf>,
    /// Version selection strategy.
    choice: Choice,
    /// Whether this run finishes the initial setup.
    first_run: bool,
    /// Group being reviewed, if this is a per-skill migration.
    group: Option<String>,
    /// Parent batch to return to after reviewing one group.
    batch: Option<Box<Migration>>,
}

impl Migration {
    /// Toggles one path's selection.
    fn set_checked(&mut self, path: PathBuf) {
        if !self.checked.remove(&path) {
            self.checked.insert(path);
        }
    }

    /// Returns the selected entries.
    fn chosen(&self) -> Vec<Entry> {
        self.entries
            .iter()
            .filter(|entry| self.checked.contains(&entry.source.path))
            .cloned()
            .collect()
    }
}

/// Background progress shown in the migration footer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MigrationStatus {
    /// The migration worker is running.
    Running(MigrationProgress),
    /// The migration committed and the snapshot is being rebuilt.
    Refreshing,
}

/// Which page fills the main area next to the skill list.
#[derive(Default)]
enum Panel {
    /// Normal skill detail view.
    #[default]
    Detail,
    /// Migration preview.
    Migration(Migration),
    /// Tools and folders overview.
    Targets,
    /// Add-folder form; the stored path comes from the folder picker.
    AddRoot(Option<PathBuf>),
    /// Link change confirmation; `bulk` marks a multi-skill operation.
    Link {
        /// Changes to confirm.
        plan: LinkPlan,
        /// Bulk operation context, if any.
        bulk: Option<BulkLinkPreview>,
    },
    /// Delete confirmation.
    Delete(DeletePlan),
    /// Restorable migration history.
    History,
    /// Scan and operation notices.
    Issues,
}

/// Describes a bulk link preview.
struct BulkLinkPreview {
    /// Tool filter, or `None` for all detected tools.
    tool: Option<String>,
    /// Whether the preview enables or disables links.
    enable: bool,
}

/// Sidebar filter.
#[derive(Default, PartialEq)]
enum Filter {
    /// All skills.
    #[default]
    All,
    /// Only groups with a name conflict.
    Conflicts,
    /// Skills visible to one tool.
    Harness(String),
}

impl Filter {
    /// Whether `group` belongs in the current filter.
    fn includes(&self, group: &SkillGroup) -> bool {
        match self {
            Self::All => true,
            Self::Conflicts => group.conflict(),
            Self::Harness(tool) => {
                !group.variants.is_empty()
                    || group
                        .entries
                        .iter()
                        .any(|entry| entry.source.readers.contains(tool))
            }
        }
    }
}

/// The root view and all UI state.
pub struct Desktop {
    /// Desktop instance and mutex for serializing its library jobs.
    engine: Arc<Mutex<Option<DesktopLibrary>>>,
    /// Library data directory, shown in the tools page.
    data: PathBuf,
    /// Last received snapshot.
    snapshot: Snapshot,
    /// Number of distinct migratable paths, for the status bar.
    pending_migrations: usize,
    /// Live migration progress, if a migration is running.
    migration_status: Option<MigrationStatus>,
    /// Whether the first successful refresh has completed.
    initialized: bool,
    /// Current appearance preference.
    appearance: Appearance,
    /// Current interface language.
    language: Language,
    /// Whether a background job is in flight; blocks conflicting actions.
    busy: bool,
    /// Incremented for every background job; results from older epochs are
    /// dropped.
    work_epoch: u64,
    /// Selected skill name.
    group: Option<String>,
    /// Selected document within the skill.
    selection: Option<Selection>,
    /// Document loaded for the current selection.
    document: Option<Document>,
    /// Parsed preview of the loaded document.
    rendered: Option<preview::Preview>,
    /// Active detail tab.
    tab: Tab,
    tab_focus: [FocusHandle; 4],
    /// Active main panel.
    panel: Panel,
    /// Active sidebar filter.
    filter: Filter,
    /// Selected skill names in bulk mode; `None` when bulk mode is off.
    bulk_selection: Option<BTreeSet<String>>,
    /// Whether the filter picker is expanded.
    show_filters: bool,
    /// Sidebar search input.
    search: Entity<InputState>,
    skill_scroll: ScrollHandle,
    migration_scroll: ScrollHandle,
    /// Markdown editor input.
    editor: Entity<InputState>,
    /// Custom tool-name input.
    harness_field: Entity<InputState>,
    /// Custom folder-path input.
    path_field: Entity<InputState>,
    /// Bumped whenever the add-folder form opens, invalidating older picker
    /// results.
    add_folder_visit: u64,
    /// Picker request currently awaiting a result.
    folder_picker_visit: Option<u64>,
    /// Status-bar message and whether it is a warning.
    notice: Option<(Text, bool)>,
    /// Last background scan error.
    scan_error: Option<Text>,
    /// Outcome of the last bulk operation.
    report: Report,
    /// Background rescan loop; kept alive for the window's lifetime.
    _scan_task: Task<()>,
    /// Input and appearance subscriptions; dropped with the view.
    _subscriptions: Vec<Subscription>,
}

impl Desktop {
    /// Builds the view, wires input subscriptions, and starts the periodic
    /// scan loop.
    ///
    /// The scan loop only runs when the view is initialized and idle; it
    /// captures the current `work_epoch` and skips applying a result if the
    /// user started another job in the meantime.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        theme::apply(Appearance::System, window, cx);
        let language = Language::system();
        apply_widget_locale(language);
        let accessibility_requests = accessibility::Accessibility::install(cx);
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
        subscriptions.push(cx.observe_window_activation(window, |_, _, cx| cx.notify()));
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(request) = accessibility_requests.recv().await {
                if cx
                    .update(|window, cx| match request {
                        accessibility::Request::Refresh => {
                            accessibility::Accessibility::invalidate(cx);
                            let _ = view.update(cx, |_, cx| cx.notify());
                        }
                        accessibility::Request::Action(request) => {
                            accessibility::Accessibility::dispatch(request, window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        let engine = Arc::new(Mutex::new(None::<DesktopLibrary>));
        let scan_engine = engine.clone();
        let executor = cx.background_executor().clone();
        let scan_task = cx.spawn_in(window, async move |view, cx| {
            loop {
                executor.timer(SCAN_INTERVAL).await;
                let Ok(Ok(epoch)) = cx.update(|_, cx| {
                    view.update(cx, |this, _| {
                        (this.initialized && !this.busy).then_some(this.work_epoch)
                    })
                }) else {
                    break;
                };
                let Some(epoch) = epoch else { continue };
                let engine = scan_engine.clone();
                let result = executor
                    .spawn(async move {
                        let engine = engine.try_lock().ok()?;
                        let session = engine.as_ref()?;
                        match Library::try_open(session.environment.clone()) {
                            Ok(Some(library)) => Some(library.snapshot()),
                            Ok(None) => None,
                            Err(error) => Some(Err(error)),
                        }
                    })
                    .await;
                let Some(result) = result else { continue };
                let updated = cx.update(|window, cx| {
                    view.update(cx, |this, cx| {
                        if this.work_epoch == epoch {
                            this.receive_background_scan(result, window, cx);
                        }
                    })
                });
                if !matches!(updated, Ok(Ok(()))) {
                    break;
                }
            }
        });

        let mut this = Self {
            engine,
            data: PathBuf::new(),
            snapshot: Snapshot::default(),
            pending_migrations: 0,
            migration_status: None,
            initialized: false,
            appearance: Appearance::System,
            language,
            busy: false,
            work_epoch: 0,
            group: None,
            selection: None,
            document: None,
            rendered: None,
            tab: Tab::Read,
            tab_focus: std::array::from_fn(|_| cx.focus_handle()),
            panel: Panel::Detail,
            filter: Filter::All,
            bulk_selection: None,
            show_filters: false,
            search,
            skill_scroll: ScrollHandle::new(),
            migration_scroll: ScrollHandle::new(),
            editor,
            harness_field,
            path_field,
            add_folder_visit: 0,
            folder_picker_visit: None,
            notice: None,
            scan_error: None,
            report: Report::default(),
            _scan_task: scan_task,
            _subscriptions: subscriptions,
        };
        this.refresh(window, cx);
        this
    }

    /// Runs one library job on the background executor and applies its result
    /// on the main thread.
    ///
    /// Hidden invariants: only one job runs at a time; a new job bumps
    /// `work_epoch`, so a late result cannot mutate state after a newer
    /// action; the library is opened lazily inside the worker, which keeps
    /// startup fast and moves environment resolution off the UI thread.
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
        self.work_epoch += 1;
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
            let mut library = if let Some(session) = engine.as_ref() {
                Library::open_wait(session.environment.clone(), LIBRARY_WAIT)?
            } else {
                let environment = Environment::current()?;
                let library = Library::open_wait(environment.clone(), LIBRARY_WAIT)?;
                *engine = Some(DesktopLibrary::open(environment, &library)?);
                library
            };
            job(&mut library)
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = cx.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.busy = false;
                    this.migration_status = None;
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

    /// Reloads settings and a snapshot from the library.
    ///
    /// During first run, or while a modal operation is open, the snapshot is
    /// only recorded; the panel is rebuilt afterward so it keeps the current
    /// user selections.
    fn refresh(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.work(
            window,
            cx,
            |library| {
                let mut snapshot = library.snapshot()?;
                if snapshot.first_run && snapshot.pending_migration_count() == 0 {
                    library.finish_first_run()?;
                    snapshot.first_run = false;
                }
                Ok((
                    library.data_dir().to_owned(),
                    library.appearance()?,
                    library.language()?,
                    snapshot,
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
                if this.dirty(cx) {
                    this.record_scan(&snapshot);
                    return;
                }
                this.receive_snapshot(snapshot);
                if show_first_run {
                    this.show_migration(true, None, None);
                } else if let Panel::Migration(plan) = &this.panel {
                    this.show_migration(plan.first_run, plan.group.clone(), plan.batch.clone());
                } else if matches!(this.panel, Panel::Detail) {
                    this.load_selected(window, cx);
                }
            },
        );
    }

    /// Applies a periodic scan result unless the user is editing or a
    /// confirmation panel is open.
    ///
    /// The selected revision is compared after the update: if the document
    /// changed on disk, its preview and editor text are dropped rather than
    /// showing stale content.
    fn receive_background_scan(
        &mut self,
        result: Result<Snapshot>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(snapshot) => {
                self.record_scan(&snapshot);
                if !self.dirty(cx)
                    && !matches!(
                        self.panel,
                        Panel::Migration(_) | Panel::Link { .. } | Panel::Delete(_)
                    )
                {
                    let selection = (self.group.clone(), self.selection.clone());
                    let revision = self
                        .document
                        .as_ref()
                        .map(|document| document.revision)
                        .or_else(|| self.selected_document_revision());
                    self.update_snapshot(snapshot);
                    if selection != (self.group.clone(), self.selection.clone())
                        || revision != self.selected_document_revision()
                    {
                        self.document = None;
                        self.rendered = None;
                        if matches!(self.panel, Panel::Detail) {
                            self.load_selected(window, cx);
                        }
                    }
                }
            }
            Err(error) => {
                self.scan_error = Some(
                    Text::from_error(&error)
                        .prefixed(Text::new("Could not scan skills", "无法扫描技能")),
                )
            }
        }
        cx.notify();
    }

    /// Persists and applies a new appearance preference.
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

    /// Persists and applies a new language.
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

    /// Switches the interface language, including widget placeholders and the
    /// component library locale.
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

    /// Replaces the snapshot and drops the current document so it cannot be
    /// shown against new state.
    fn receive_snapshot(&mut self, snapshot: Snapshot) {
        self.document = None;
        self.rendered = None;
        self.record_scan(&snapshot);
        self.update_snapshot(snapshot);
    }

    /// Updates status-bar counters from a snapshot without replacing it.
    fn record_scan(&mut self, snapshot: &Snapshot) {
        self.pending_migrations = snapshot.pending_migration_count();
        self.scan_error = None;
    }

    /// Installs a new snapshot and repairs selections that disappeared.
    ///
    /// Hidden invariants: a removed tool filter resets to `All` and closes a
    /// bulk link preview; bulk selection is intersected with visible groups;
    /// the selected skill and document fall back to the first available item;
    /// the edit tab is only valid for library variants.
    fn update_snapshot(&mut self, snapshot: Snapshot) {
        self.snapshot = snapshot;
        if let Filter::Harness(tool) = &self.filter
            && !self.snapshot.present_targets().contains(tool)
        {
            self.set_filter(Filter::All);
            if matches!(self.panel, Panel::Link { bulk: Some(_), .. }) {
                self.panel = Panel::Detail;
            }
        }
        if let Some(selected) = &mut self.bulk_selection {
            *selected = self
                .snapshot
                .groups
                .iter()
                .filter(|group| selected.contains(&group.name) && self.filter.includes(group))
                .map(|group| group.name.clone())
                .collect();
        }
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
        if self.tab == Tab::Edit && !matches!(self.selection, Some(Selection::Library(_))) {
            self.tab = Tab::Read;
        }
    }

    /// Changes the sidebar filter, clearing bulk selection and closing the
    /// filter picker.
    fn set_filter(&mut self, filter: Filter) {
        if self.filter != filter {
            self.filter = filter;
            self.bulk_selection = None;
        }
        self.show_filters = false;
    }

    /// Returns the selected skill group.
    fn group(&self) -> Option<&SkillGroup> {
        self.snapshot
            .groups
            .iter()
            .find(|group| Some(&group.name) == self.group.as_ref())
    }

    /// Returns the revision of the selected document as recorded by the
    /// snapshot, used to detect an external change after a rescan.
    fn selected_document_revision(&self) -> Option<blake3::Hash> {
        let group = self.group()?;
        match self.selection.as_ref()? {
            Selection::Library(id) => {
                group
                    .variants
                    .iter()
                    .find(|variant| &variant.id == id)?
                    .document_revision
            }
            Selection::Source(path) => {
                group
                    .entries
                    .iter()
                    .find(|entry| &entry.source.path == path)?
                    .source
                    .document_revision
            }
        }
    }

    /// Keeps the current selection if it still exists, otherwise selects the
    /// first variant or entry in the group.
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

    /// Opens a skill from the sidebar.
    fn change_group(&mut self, name: String, window: &Window, cx: &mut Context<Self>) {
        self.open_skill(name, None, window, cx);
    }

    /// Opens a skill and optionally a specific tab.
    ///
    /// Conflicted skills default to the sources tab, where the conflict can be
    /// resolved.
    fn open_skill(
        &mut self,
        name: String,
        tab: Option<Tab>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || !self.may_leave(cx) {
            return;
        }
        if self.group.as_ref() != Some(&name) {
            self.group = Some(name);
            self.selection = None;
        }
        self.normalize_selection();
        self.panel = Panel::Detail;
        self.tab = tab.unwrap_or_else(|| {
            if self.group().is_some_and(|group| group.conflict()) {
                Tab::Sources
            } else {
                Tab::Read
            }
        });
        self.load_selected(window, cx);
        cx.notify();
    }

    /// Loads the selected document in the background.
    ///
    /// A source entry is captured before spawning so a concurrent snapshot
    /// cannot swap the selection under the job.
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

    /// Displays a loaded document in both the preview and the editor.
    fn show_document(&mut self, document: Document, window: &mut Window, cx: &mut Context<Self>) {
        self.rendered = Some(preview::Preview::new(document.body()));
        self.editor.update(cx, |input, cx| {
            input.set_value(document.text.clone(), window, cx)
        });
        self.document = Some(document);
    }

    /// Whether the editor has unsaved changes against the loaded document.
    fn dirty(&self, cx: &Context<Self>) -> bool {
        self.tab == Tab::Edit
            && self
                .document
                .as_ref()
                .is_some_and(|document| self.editor.read(cx).value().as_ref() != document.text)
    }

    /// Whether the window may close now; used by the window close handler.
    pub(super) fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        !self.busy && self.may_leave(cx)
    }

    /// Whether navigation away from the editor is safe.
    ///
    /// Refuses and posts a notice when there are unsaved changes; the caller
    /// must not change state in that case.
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

    /// Saves the editor contents to the selected library variant.
    ///
    /// The revision captured when the document was opened is passed to the
    /// library, which rejects the write if the file changed externally.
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

    /// Discards unsaved edits by reloading the selected document.
    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.tab = Tab::Read;
        self.load_selected(window, cx);
    }

    /// Switches detail tabs, refusing to leave unsaved edits.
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

    /// Shows a main panel, refusing to leave unsaved edits.
    ///
    /// Opening the add-folder form bumps `add_folder_visit`, so a folder
    /// picker result from a previous visit is ignored.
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

    /// Builds a migration preview for one group or for all suggested entries.
    ///
    /// Directories are checked by default; existing symlinks are not, because
    /// migrating them changes what their target link implies.
    fn show_migration(
        &mut self,
        first_run: bool,
        group: Option<String>,
        batch: Option<Box<Migration>>,
    ) {
        let (entries, checked) = if let Some(name) = &group {
            let entries: Vec<_> = self
                .snapshot
                .groups
                .iter()
                .find(|group| &group.name == name)
                .map(|group| {
                    let mut included = BTreeSet::new();
                    group
                        .entries
                        .iter()
                        .filter(|entry| entry.adoptable() && included.insert(&entry.source.path))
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
            batch,
        });
    }

    /// Rescans and opens the migration preview for newly discovered skills.
    fn review_pending(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.may_leave(cx) {
            return;
        }
        self.work(
            window,
            cx,
            |library| library.snapshot(),
            |this, snapshot, _, _| {
                this.receive_snapshot(snapshot);
                this.show_migration(this.snapshot.first_run, None, None);
            },
        );
    }

    /// Starts the selected migration and polls its progress.
    ///
    /// Progress is published through a shared mutex because the library job
    /// cannot touch view state; the poller stops when the epoch changes or the
    /// job clears `migration_status`.
    fn run_migration(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Panel::Migration(plan) = &self.panel else {
            return;
        };
        let selections = plan.chosen();
        if self.busy || selections.is_empty() {
            return;
        }
        let choice = plan.choice.clone();
        let finish_first_run = plan.first_run || self.snapshot.first_run;
        let initial = MigrationStatus::Running(MigrationProgress::Preparing {
            processed: 0,
            total: selections.len(),
        });
        self.migration_status = Some(initial);
        let latest = Arc::new(Mutex::new(initial));
        let progress = latest.clone();
        self.work(
            window,
            cx,
            move |library| {
                let report = library.migrate_with_progress(
                    &selections,
                    choice,
                    finish_first_run,
                    |event| {
                        *progress.lock().expect("migration progress lock") =
                            MigrationStatus::Running(event);
                    },
                )?;
                *progress.lock().expect("migration progress lock") = MigrationStatus::Refreshing;
                Ok((report, library.snapshot()?))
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
        let epoch = self.work_epoch;
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |view, cx| {
            loop {
                executor.timer(Duration::from_millis(50)).await;
                let status = *latest.lock().expect("migration progress lock");
                let active = cx.update(|_, cx| {
                    view.update(cx, |this, cx| {
                        if this.work_epoch != epoch || this.migration_status.is_none() {
                            return false;
                        }
                        if this.migration_status != Some(status) {
                            this.migration_status = Some(status);
                            cx.notify();
                        }
                        true
                    })
                });
                if !matches!(active, Ok(Ok(true))) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Dismisses the first-run migration prompt without migrating.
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

    /// Copies an installation into the library and selects the new variant.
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

    /// Opens a confirmation panel for toggling one variant in `targets`.
    fn plan_links(&mut self, targets: Vec<String>, enable: bool, cx: &mut Context<Self>) {
        let (Some(group), Some(Selection::Library(id))) = (&self.group, &self.selection) else {
            return;
        };
        let plan = self.snapshot.plan_links(group, id, &targets, enable);
        self.panel = Panel::Link { plan, bulk: None };
        cx.notify();
    }

    /// Opens a bulk link preview for the selected skills.
    ///
    /// The target set depends on the filter: all detected tools, one tool, or
    /// nothing for the conflict filter.
    fn plan_bulk_links(&mut self, enable: bool, cx: &mut Context<Self>) {
        if self.busy || !matches!(self.panel, Panel::Detail) || !self.may_leave(cx) {
            return;
        }
        let Some(selected) = self
            .bulk_selection
            .as_ref()
            .filter(|names| !names.is_empty())
        else {
            return;
        };
        let (tool, targets) = match &self.filter {
            Filter::All => (None, self.snapshot.present_targets()),
            Filter::Harness(tool) => (Some(tool.clone()), vec![tool.clone()]),
            Filter::Conflicts => return,
        };
        if targets.is_empty() {
            return;
        }

        self.panel = Panel::Link {
            plan: self.snapshot.plan_bulk_links(selected, &targets, enable),
            bulk: Some(BulkLinkPreview { tool, enable }),
        };
        self.show_filters = false;
        cx.notify();
    }

    /// Applies the link plan currently shown in the confirmation panel.
    fn apply_links(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Panel::Link { plan, bulk } = &self.panel else {
            return;
        };
        if !plan.changes.is_empty() {
            self.run_link_plan(plan.clone(), bulk.is_some(), window, cx);
        }
    }

    /// Applies a one-tool link plan directly when it only affects that tool,
    /// otherwise opens the normal confirmation panel.
    ///
    /// This keeps the common enable/disable action to a single click while
    /// still forcing review for shared directories.
    fn apply_tool_links(
        &mut self,
        plan: LinkPlan,
        tool: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy
            || !matches!(self.panel, Panel::Detail)
            || !matches!(&self.filter, Filter::Harness(current) if current == tool)
            || !self.may_leave(cx)
        {
            return;
        }
        if plan.changes.is_empty() || plan.changes.iter().any(|change| change.readers != [tool]) {
            self.panel = Panel::Link { plan, bulk: None };
            cx.notify();
        } else {
            self.run_link_plan(plan, false, window, cx);
        }
    }

    /// Applies a link plan in the background and shows the resulting report.
    fn run_link_plan(
        &mut self,
        plan: LinkPlan,
        bulk: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.work(
            window,
            cx,
            move |library| Ok((library.apply_links(plan)?, library.snapshot()?)),
            move |this, (report, snapshot), window, cx| {
                if bulk {
                    this.bulk_selection = None;
                }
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

    /// Builds a delete plan and opens the confirmation panel.
    fn plan_delete(&mut self, target: DeleteTarget, window: &Window, cx: &mut Context<Self>) {
        self.work(
            window,
            cx,
            move |library| library.plan_delete(target),
            |this, plan, _, _| {
                this.panel = Panel::Delete(plan);
            },
        );
    }

    /// Applies the confirmed deletion and reports its outcome.
    fn apply_delete(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Panel::Delete(plan) = &self.panel else {
            return;
        };
        let plan = plan.clone();
        self.work(
            window,
            cx,
            move |library| Ok((library.apply_delete(plan)?, library.snapshot()?)),
            |this, (report, snapshot), window, cx| {
                let removed = report.notes.is_empty();
                let pending_cleanup = !report.pending_cleanup.is_empty();
                this.accept_report(report, snapshot, window, cx, |count| {
                    if removed && pending_cleanup {
                        Text::new(
                            "Skill removed. Permanent deletion is awaiting cleanup.",
                            "技能已移除。暂存文件清理后将完成永久删除。",
                        )
                    } else if removed {
                        Text::new("Skill deleted.", "技能已删除。")
                    } else if count == 0 {
                        Text::new("Could not delete the skill.", "无法删除技能。")
                    } else {
                        Text::new(
                            format!(
                                "Removed {}. The library version was kept.",
                                Language::English.count(count, "managed link", "managed links", "")
                            ),
                            format!("已移除 {count} 个托管链接。资料库版本已保留。"),
                        )
                    }
                });
            },
        );
    }

    /// Installs a post-operation snapshot and selects the resulting state.
    ///
    /// A selected source that is now managed switches to its library variant.
    /// Any notes or pending cleanup open the issues panel instead of the
    /// detail view.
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
        let has_notices = self.report.has_notices();
        self.panel = if has_notices {
            Panel::Issues
        } else {
            Panel::Detail
        };
        if matches!(self.panel, Panel::Detail) {
            self.load_selected(window, cx);
        }
        self.notice = Some((notice(self.report.changed), has_notices));
    }

    /// Opens the platform folder picker and fills the path field.
    ///
    /// Visit counters discard a result that arrives after the form was
    /// reopened or closed; picker errors fall back to manual path entry.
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

    /// Registers the entered folder and rescans.
    ///
    /// The picker's canonical path is used only while the text field still
    /// shows exactly that picked value; otherwise the typed text wins.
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

    /// Restores a migration backup to its original location.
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
                this.notice = Some((
                    Text::new("Restored to its original location.", "已恢复到原位置。"),
                    false,
                ));
            },
        );
    }

    /// Selects a document from the sources list and returns to the read tab.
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

/// Formats a path relative to the user's home directory when possible.
fn display_path(path: &Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(relative) = path.strip_prefix(home)
    {
        return format!("~/{}", relative.display());
    }
    path.to_string_lossy().into_owned()
}

/// Search box placeholder for `language`.
fn search_placeholder(language: Language) -> &'static str {
    language.text("Search skills", "搜索技能名称或描述")
}

/// Tool-name placeholder for `language`.
fn tool_placeholder(language: Language) -> &'static str {
    language.text("For example, Claude Code", "例如 Claude Code")
}

/// Applies the language to the component library's built-in widgets.
fn apply_widget_locale(language: Language) {
    gpui_component::set_locale(language.text("en", "zh-CN"));
}
