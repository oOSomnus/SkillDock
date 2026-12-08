# SkillDock

SkillDock is a native desktop manager for local Agent Skills on Linux and WSL2. It keeps skill packages in one library and uses symbolic links to make a selected version available to each agent tool.

## Run

Install stable Rust and the system packages below on Ubuntu 24.04. WSL2 needs WSLg, where SkillDock uses XWayland.

```sh
sudo apt install build-essential pkg-config libfontconfig1-dev libfreetype-dev \
  libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev \
  libvulkan1 mesa-vulkan-drivers fonts-noto-cjk
cargo run --locked
```

Choose System, Light, or Dark in the toolbar. SkillDock remembers the choice between launches. System mode follows the desktop appearance. Use the language button next to the appearance controls to switch between English and Simplified Chinese. SkillDock saves the choice and initially follows your system locale.

## Manage skills

1. **Review the first scan.** Confirm the migration to copy selected packages into the library and replace their original entries with links. The preview leaves same-name skills with different contents in place. Open their sources and versions to compare them, keep separate versions, or select one version for the chosen locations.
2. **Read or edit a skill.** Open its Markdown preview or edit the library copy of `SKILL.md`. Press `Ctrl+S` to save. Tools linked to that version read the updated copy.
3. **Enable or disable a skill.** Open the deployment panel to change one tool or all detected targets. Disabling removes SkillDock's links and keeps the library copy. Before changing a shared directory, review the list of tools that read it. A tool may need a refresh or a new session to pick up the change.
4. **Add directories or restore originals.** Register another user-level skills directory from the toolbar. To undo a migration, open the migration history from the tools and directories panel. If another file occupies the original path, SkillDock keeps the backup and reports the conflict.
5. **Migrate newly discovered skills.** SkillDock scans your directories every 15 seconds while the window is open. Choose **Rescan** or press `Ctrl+R` to scan immediately. When the status bar shows **Pending migration**, open it to review and confirm your selections.
6. **Delete a skill.** Open **Sources & versions** and choose **Delete** beside the version or installation you want to remove. Deleting a library version also removes its managed links. Migration history retains the original backups.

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

The second command runs the core tests without GPUI or the desktop libraries.
