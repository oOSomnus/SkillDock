#![cfg(all(feature = "desktop", target_os = "linux"))]

use std::{
    fs,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use x11rb::{
    connection::Connection,
    protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, MapState},
};

x11rb::atom_manager! {
    Atoms: AtomCookies {
        _NET_WM_PID,
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
    }
}

#[test]
#[ignore = "requires an isolated X11 display and a Vulkan driver (see README)"]
fn closing_last_x11_window_exits_cleanly() -> Result<()> {
    let (connection, screen) = x11rb::connect(None).context("run this test under xvfb-run")?;
    let root = connection.setup().roots[screen].root;
    let atoms = Atoms::new(&connection)?.reply()?;
    let dir = tempfile::tempdir()?;
    let stderr = dir.path().join("stderr.log");
    let mut app = Command::new(env!("CARGO_BIN_EXE_skilldock"))
        .env_remove("WAYLAND_DISPLAY")
        .env("DBUS_SESSION_BUS_ADDRESS", "disabled:")
        .env("SKILLDOCK_HOME", dir.path().join("library"))
        .env("XDG_CACHE_HOME", dir.path().join("cache"))
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .env("XDG_RUNTIME_DIR", dir.path())
        .stdout(Stdio::null())
        .stderr(fs::File::create(&stderr)?)
        .spawn()?;

    let outcome = close_window(&mut app, &connection, root, &atoms);
    if outcome.is_err() {
        let _ = app.kill();
        app.wait()?;
    }
    let stderr = fs::read(stderr)?;
    let stderr = String::from_utf8_lossy(&stderr);
    let (status, sent_close) = outcome.with_context(|| format!("SkillDock stderr:\n{stderr}"))?;
    ensure!(status.success(), "SkillDock exited with {status}\n{stderr}");
    ensure!(sent_close, "SkillDock exited before the X11 close request");
    Ok(())
}

fn close_window(
    app: &mut Child,
    connection: &impl Connection,
    root: u32,
    atoms: &Atoms,
) -> Result<(ExitStatus, bool)> {
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut sent_close = false;
    while Instant::now() < deadline {
        if let Some(status) = app.try_wait()? {
            return Ok((status, sent_close));
        }

        for window in connection.query_tree(root)?.reply()?.children {
            let pid = connection.get_property(
                false,
                window,
                atoms._NET_WM_PID,
                AtomEnum::CARDINAL,
                0,
                1,
            )?;
            // The app can destroy the window between the tree query and these replies.
            if pid.reply().ok().and_then(|pid| pid.value32()?.next()) != Some(app.id()) {
                continue;
            }
            let attributes = connection.get_window_attributes(window)?;
            if attributes.reply().ok().map(|reply| reply.map_state) != Some(MapState::VIEWABLE) {
                continue;
            }
            let close = ClientMessageEvent::new(
                32,
                window,
                atoms.WM_PROTOCOLS,
                [atoms.WM_DELETE_WINDOW, x11rb::CURRENT_TIME, 0, 0, 0],
            );
            connection.send_event(false, window, EventMask::NO_EVENT, close)?;
            connection.flush()?;
            sent_close = true;
        }

        // The desktop can refuse a close request while its initial scan is busy.
        thread::sleep(Duration::from_millis(100));
    }
    bail!("SkillDock did not exit within 15 seconds of launch")
}
