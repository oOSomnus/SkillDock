//! Command dispatch and the optional GPUI window.

mod cli;
#[cfg(feature = "desktop")]
mod desktop;

use std::process::ExitCode;

#[cfg(feature = "desktop")]
use std::borrow::Cow;

#[cfg(feature = "desktop")]
use gpui::{
    App, AppContext, Application, AssetSource, Bounds, KeyBinding, SharedString, TitlebarOptions,
    WindowBounds, WindowOptions, px, size,
};
#[cfg(feature = "desktop")]
use gpui_component::{
    IconName, IconNamed, Root,
    input::{MoveToEnd, MoveToStart, SelectToEnd, SelectToStart},
};

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let result = match args.next() {
        Some(command) => cli::run(&command, args),
        None => launch(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let message = skilldock::i18n::LocalizedText::from_error(&error);
            eprintln!(
                "SkillDock: {}",
                message.get(skilldock::i18n::Language::system())
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(feature = "desktop"))]
fn launch() -> anyhow::Result<()> {
    anyhow::bail!("This build provides the CLI. Use skilldock --help for commands.")
}

/// GPUI asset source. SkillDock only needs the check icon; everything else is
/// drawn with native elements, so unknown paths resolve to nothing.
#[cfg(feature = "desktop")]
struct DesktopAssets;

#[cfg(feature = "desktop")]
impl AssetSource for DesktopAssets {
    /// Serves the bundled check icon at the path the component library asks
    /// for.
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let check: &[u8] = include_bytes!("desktop/check.svg");
        Ok((path == IconName::Check.path().as_ref()).then_some(Cow::Borrowed(check)))
    }

    /// Lists the single bundled asset when `path` is its parent directory.
    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let check = IconName::Check.path();
        if check.starts_with(path) {
            Ok(vec![check])
        } else {
            Ok(Vec::new())
        }
    }
}

/// Starts the application, opens the main window, and reports startup errors.
#[cfg(feature = "desktop")]
fn launch() -> anyhow::Result<()> {
    use_wslg_xwayland();
    let app = Application::new().with_assets(DesktopAssets);
    app.run(|cx: &mut App| {
        gpui_component::init(cx);
        cx.bind_keys([
            KeyBinding::new("ctrl-f", desktop::Find, Some("SkillDock")),
            KeyBinding::new("ctrl-s", desktop::Save, Some("SkillDock")),
            KeyBinding::new("ctrl-r", desktop::Reload, Some("SkillDock")),
            KeyBinding::new("ctrl-home", MoveToStart, Some("Input")),
            KeyBinding::new("ctrl-end", MoveToEnd, Some("Input")),
            KeyBinding::new("ctrl-shift-home", SelectToStart, Some("Input")),
            KeyBinding::new("ctrl-shift-end", SelectToEnd, Some("Input")),
        ]);
        let bounds = Bounds::centered(None, size(px(1120.), px(760.)), cx);
        let result = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(780.), px(530.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("SkillDock".into()),
                    ..Default::default()
                }),
                app_id: Some("skilldock".into()),
                ..Default::default()
            },
            |window, cx| {
                let app = cx.new(|cx| desktop::Desktop::new(window, cx));
                let desktop = app.downgrade();
                window.on_window_should_close(cx, move |_, cx| {
                    desktop
                        .update(cx, |view, cx| view.may_close(cx))
                        .unwrap_or(true)
                });
                cx.new(|cx| Root::new(app, window, cx))
            },
        );
        match result {
            Ok(_) => {
                cx.on_window_closed(|cx| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                })
                .detach();
                cx.activate(true);
            }
            Err(error) => {
                eprintln!("SkillDock: {error:#}");
                cx.quit();
            }
        }
    });
    Ok(())
}

/// Re-executes under WSLg's XWayland when running inside WSL with both
/// Wayland and X11 available.
///
/// GPUI 0.2.2 needs newer Wayland protocols than the WSLg compositor exposes.
/// The child process gets an X11-only environment; this process's shared
/// environment is left untouched, and the call does not return on success.
#[cfg(feature = "desktop")]
fn use_wslg_xwayland() {
    use std::{env, fs, os::unix::process::CommandExt, process::Command};

    // GPUI 0.2.2 needs newer Wayland protocols than the WSLg compositor exposes.
    // Select WSLg's XWayland server without modifying this process's shared environment.
    if env::var_os("DISPLAY").is_some()
        && env::var_os("WAYLAND_DISPLAY").is_some()
        && fs::read_to_string("/proc/sys/kernel/osrelease")
            .is_ok_and(|release| release.to_ascii_lowercase().contains("microsoft"))
    {
        let error = match env::current_exe() {
            Ok(executable) => Command::new(executable)
                .args(env::args_os().skip(1))
                .env_remove("WAYLAND_DISPLAY")
                .exec(),
            Err(error) => error,
        };
        eprintln!("SkillDock: {error}");
        std::process::exit(1);
    }
}
