# SkillDock

SkillDock is a native desktop manager for local Agent Skills on Linux and WSL2. It keeps skill packages in one library and uses symbolic links to make a selected version available to each agent tool.

## Run

Install stable Rust and the system packages below on Ubuntu 24.04. WSL2 needs WSLg, where SkillDock uses XWayland.

```sh
sudo apt install build-essential pkg-config libfontconfig1-dev libfreetype-dev \
  libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev \
  libvulkan1 mesa-vulkan-drivers fonts-noto-core fonts-noto-cjk
cargo run --locked
```

Choose System, Bright, Day, Dusk, or Night in the toolbar. System uses Day or Dusk to match the desktop appearance. SkillDock saves the palette and interface language between launches. The language button switches between English and Simplified Chinese. See the [OpenBridge implementation and verification notes](docs/openbridge.md).

## Install a skill directly

Install the `skilldock` command with `cargo install --path . --locked`. Run it without arguments to open the desktop. Use `--no-default-features` with Cargo to build the command without the desktop dependencies.

```sh
skilldock install-prompt
skilldock install -- /path/to/skill-directory
```

Paste the output of `install-prompt` into an agent session to have it prepare and install a requested skill. Pass the directory that contains `SKILL.md` and the rest of the package to `install`. The command prints the skill name and version ID separated by a tab. Installing the same package again returns its existing ID.

`install` copies the package into the library without migration. Use the desktop's deployment panel to enable it for individual tools. You can leave SkillDock open during installation. The new version appears on the next automatic scan when the window is idle, or after **Rescan**. Use the same `SKILLDOCK_HOME` or `XDG_DATA_HOME` configuration for the desktop and CLI.

## Manage skills

1. **Review the first scan.** Confirm the migration to copy selected packages into the library and replace their original entries with links. The preview leaves same-name skills with different contents in place. Open their sources and versions to compare them, keep separate versions, or select one version for the chosen locations.
2. **Read or edit a skill.** Use the file tree in the detail pane to browse the selected source or version. Preview Markdown, text, and supported images. Choose **Open in system app** for other attachments or files over 8 MiB. To edit a text file in a library version, select it and choose **Edit** when enabled. Aliases to non-primary files are read-only. Press `Ctrl+S` to save. Tools linked to that version read the updated copy.
3. **Enable or disable a skill.** Open the deployment panel to change one tool or all detected targets. Disabling removes SkillDock's links and keeps the library copy. Before changing a shared directory, review the list of tools that read it. A tool may need a refresh or a new session to pick up the change.
4. **Add directories or restore originals.** Register another user-level skills directory from the toolbar. To undo a migration, open the migration history from the tools and directories panel. If another file occupies the original path, SkillDock keeps the backup and reports the conflict.
5. **Migrate newly discovered skills.** SkillDock scans your directories every 15 seconds while the window is open. Choose **Rescan** or press `Ctrl+R` to scan immediately. When the status bar shows **Pending migration**, open it to review and confirm your selections.
6. **Delete a skill.** Open **Sources & versions** and choose **Delete** beside the version or installation you want to remove. Deleting a library version also removes its managed links. Migration history retains the original backups.
7. **Select multiple skills.** Choose **Select** in the sidebar, then click anywhere in a skill row or use **Space** while the row has focus. The selection count includes skills hidden by the current search.

## Discovery and storage

SkillDock scans `~/.agents/skills` and the user-level directories it knows for Amp, Claude Code, Codex, Cursor, Gemini CLI, GitHub Copilot CLI, Kiro, OpenClaw, OpenCode, Pi, Windsurf, and Zed. Project skills, built-in skills, plugin caches, and cloud skills stay outside this scan.

The library stores packages, migration backups, and its SQLite index in `~/.local/share/skilldock`, or `$XDG_DATA_HOME/skilldock` when that variable is set. Use a temporary home to try SkillDock with a separate library and separate scan roots.

```sh
SKILLDOCK_HOME="$(mktemp -d)" cargo run --locked
```

## Verify

```sh
cargo test --locked
cargo test --locked --no-default-features
```

The second command runs the core and CLI tests with the desktop feature disabled.

With `xvfb`, `xauth`, and a Vulkan driver installed, run the X11 shutdown regression in a private display.

```sh
xvfb-run -a cargo test --locked --test desktop_x11 -- --ignored
```

The release benchmarks report median and p95 times for background scans and CLI reinstalls. Each benchmark creates about 1 GiB of temporary fixture data. Use a local filesystem that supports the scan cache, such as ext4, XFS, or Btrfs. Set `SKILLDOCK_PERF_BASELINE_BIN` to the absolute path to an earlier release binary to compare CLI times on the same fixture.

```sh
cargo test --release --locked --no-default-features benchmark_ -- --ignored --nocapture
```
