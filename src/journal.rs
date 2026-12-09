//! Crash-safe filesystem changes.
//!
//! Every mutation is staged in a temporary directory next to the destination,
//! recorded in the `journal` table, swapped into place with rename, and only
//! then committed in the database. Recovery replays or rolls back rows left
//! behind by a crash.
//!
//! Hidden invariants:
//! - a journal row is written before the live path is touched;
//! - both sides are identified by `dev:ino`, so a concurrent writer that
//!   replaces an entry is detected even when the contents look identical;
//! - staging lives on the destination's filesystem, so every exchange is an
//!   atomic rename that cannot cross devices.

use crate::i18n::{LocalizedContext, LocalizedText as Text};

use std::{
    ffi::OsString,
    fs,
    io::ErrorKind,
    os::fd::{AsRawFd, OwnedFd},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use anyhow::{Result, bail, ensure};
use rusqlite::{Connection, Transaction, params};
use rustix::fs::{
    AtFlags, CWD, Mode, OFlags, RenameFlags, fstat, mkdirat, openat, renameat_with, statat,
    unlinkat,
};
use rustix::io::Errno;

use crate::package::sync_directory;

/// Journal and cleanup tables, created before any change is attempted.
pub(crate) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS journal (
        id INTEGER PRIMARY KEY, path BLOB UNIQUE NOT NULL, staging BLOB NOT NULL,
        old_entry TEXT, new_entry TEXT, committed INTEGER NOT NULL DEFAULT 0,
        entry_name BLOB, staging_identity TEXT
    );
    CREATE TABLE IF NOT EXISTS staging_cleanup (
        staging BLOB PRIMARY KEY NOT NULL, path BLOB NOT NULL, staging_identity TEXT
    );
";

/// Creates the journal schema and adds columns introduced after the first
/// release, so an existing database upgrades in place.
pub(crate) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(SCHEMA)?;
    for (table, column, kind) in [
        ("journal", "entry_name", "BLOB"),
        ("journal", "staging_identity", "TEXT"),
        ("staging_cleanup", "staging_identity", "TEXT"),
    ] {
        let exists = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name = ?)",
            [table, column],
            |row| row.get::<_, bool>(0),
        )?;
        if !exists {
            db.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"),
                [],
            )?;
        }
    }
    Ok(())
}

/// Stores a path as raw OS bytes so non-UTF-8 names round-trip unchanged.
pub(crate) fn bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

/// Rebuilds a path from raw OS bytes.
pub(crate) fn path(bytes: Vec<u8>) -> PathBuf {
    PathBuf::from(std::ffi::OsString::from_vec(bytes))
}

/// Returns a stable `dev:ino` identity for `path`, or `None` when it is
/// missing.
///
/// Device and inode detect replacement; modification times and contents do
/// not, because a concurrent writer can reproduce either.
pub(crate) fn identity(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(Some(format!("{}:{}", info.dev(), info.ino()))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Opens a real directory without following a symlink.
const DIRECTORY: OFlags = OFlags::PATH
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// A directory created by one change, with the identity needed to remove it
/// again without touching a directory a concurrent writer replaced.
struct CreatedDirectory {
    /// Open handle to the parent, anchoring the unlink.
    parent: Arc<OwnedFd>,
    /// Entry name inside `parent`.
    name: OsString,
    /// Device recorded when the directory was created.
    device: u64,
    /// Inode recorded when the directory was created.
    inode: u64,
}

/// Directories created by one change, removed in reverse order on drop unless
/// the change committed.
#[derive(Default)]
struct CreatedDirectories(Vec<CreatedDirectory>);

impl Drop for CreatedDirectories {
    /// Rolls back directories this change created, innermost first. An entry
    /// whose identity changed is left alone: it no longer belongs to us.
    fn drop(&mut self) {
        for directory in self.0.iter().rev() {
            if statat(
                &*directory.parent,
                &directory.name,
                AtFlags::SYMLINK_NOFOLLOW,
            )
            .is_ok_and(|stat| (stat.st_dev, stat.st_ino) == (directory.device, directory.inode))
            {
                let _ = unlinkat(&*directory.parent, &directory.name, AtFlags::REMOVEDIR);
            }
        }
    }
}

/// Opens `parent` one component at a time without following symlinks,
/// creating missing components when `create` is true.
///
/// The returned handle anchors every later path operation, so a directory
/// renamed after validation cannot redirect a write. Newly created
/// directories are recorded for rollback and fsynced through their parent.
fn destination_parent(
    parent: &Path,
    create: bool,
    created: &mut CreatedDirectories,
) -> Result<Arc<OwnedFd>> {
    if !parent.is_absolute() {
        bail!(Text::new("Invalid destination directory", "目标目录无效"));
    }
    let mut dir = Arc::new(openat(CWD, "/", DIRECTORY, Mode::empty())?);
    for component in parent.components() {
        let name = match component {
            Component::RootDir => continue,
            Component::Normal(name) => name,
            _ => bail!(Text::new("Invalid destination directory", "目标目录无效")),
        };
        let next = match openat(&*dir, name, DIRECTORY, Mode::empty()) {
            Err(Errno::NOENT) if create => {
                mkdirat(&*dir, name, Mode::from_bits_truncate(0o777))?;
                let stat = statat(&*dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
                created.0.push(CreatedDirectory {
                    parent: dir.clone(),
                    name: name.to_owned(),
                    device: stat.st_dev,
                    inode: stat.st_ino,
                });
                let child = openat(&*dir, name, DIRECTORY, Mode::empty())?;
                let opened = fstat(&child)?;
                if (opened.st_dev, opened.st_ino) != (stat.st_dev, stat.st_ino) {
                    bail!(Text::new(
                        "The destination directory changed",
                        "目标目录已更改"
                    ));
                }
                sync_directory(&directory_handle(&dir))?;
                child
            }
            next => next.localized(Text::new(
                "Could not open the destination directory without following links",
                "无法在不跟随链接的情况下打开目标目录",
            ))?,
        };
        dir = Arc::new(next);
    }
    Ok(dir)
}

/// Returns a path that resolves through an open directory handle.
///
/// Hidden invariant: the caller must keep `dir` alive for as long as the
/// returned path is used; the path stops resolving once the descriptor closes.
pub(crate) fn directory_handle(dir: &OwnedFd) -> PathBuf {
    // Keep path-based filesystem operations under the directory opened without symlinks.
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

/// Opens an existing directory without following links in any component.
pub(crate) fn open_directory(path: &Path) -> Result<Arc<OwnedFd>> {
    destination_parent(path, false, &mut CreatedDirectories::default())
}

/// One journal row: the destination, its staging directory, and the entry
/// identities expected on both sides of the exchange.
struct Change {
    /// Journal row id.
    id: i64,
    /// Live destination path.
    path: PathBuf,
    /// Absolute staging directory path.
    staging: PathBuf,
    /// Identity of `staging`, so a replaced directory is not deleted.
    staging_identity: Option<String>,
    /// `dev:ino` of the entry before the exchange.
    old: Option<String>,
    /// `dev:ino` of the replacement entry.
    new: Option<String>,
    /// Whether the database transaction committed.
    committed: bool,
    /// Name of the entry inside the staging directory.
    entry_name: PathBuf,
}

impl Change {
    /// Checks both sides of the exchange against the recorded identities.
    /// `before` selects the pre-change or post-change direction.
    fn verify(&self, live_path: &Path, staged_path: &Path, before: bool) -> Result<bool> {
        let (live, staged) = if before {
            (&self.old, &self.new)
        } else {
            (&self.new, &self.old)
        };
        Ok(identity(live_path)? == *live && identity(staged_path)? == *staged)
    }

    /// Atomically swaps or moves the entry between live and staging paths,
    /// then fsyncs both parents so the rename is durable.
    fn exchange(&self, live: &Path, entry: &Path, forward: bool) -> Result<()> {
        let (old, new) = if forward {
            (&self.old, &self.new)
        } else {
            (&self.new, &self.old)
        };
        match (old.is_some(), new.is_some()) {
            (true, true) => renameat_with(CWD, live, CWD, entry, RenameFlags::EXCHANGE)?,
            (true, false) => renameat_with(CWD, live, CWD, entry, RenameFlags::NOREPLACE)?,
            (false, true) => renameat_with(CWD, entry, CWD, live, RenameFlags::NOREPLACE)?,
            (false, false) => bail!(Text::new(
                "There are no files to change",
                "没有需要变更的文件"
            )),
        };
        sync_directory(live.parent().expect("destination has a parent"))?;
        sync_directory(entry.parent().expect("staged entry has a parent"))?;
        Ok(())
    }

    /// Rolls back an uncommitted change and removes the staging directory.
    fn clean(&self, db: &Connection, live: &Path, staging: &Path) -> Result<()> {
        self.clean_with_exchange(db, live, staging, |live, staged| {
            self.exchange(live, staged, false)
        })
    }

    /// Completes or rolls back one change, preserving unexpected entries.
    ///
    /// Hidden invariant: when the staged entry is not the value this change
    /// created, another writer won a race. The entry is moved back only if
    /// that restores a known state, otherwise it is kept and reported.
    fn clean_with_exchange(
        &self,
        db: &Connection,
        live: &Path,
        staging: &Path,
        rollback: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<()> {
        let staged = staging.join(&self.entry_name);
        if !self.committed {
            let stage_exists = match self.staging_identity.as_deref() {
                Some(expected) => match verify_staging(&self.staging, staging, Some(expected)) {
                    Ok(exists) => exists,
                    Err(error) => {
                        if self.new.is_none() && identity(live)? == self.old {
                            sync_directory(live.parent().expect("destination has a parent"))?;
                            self.queue_cleanup(db)?;
                        }
                        return Err(error);
                    }
                },
                None => identity(staging)?.is_some(),
            };
            if stage_exists {
                if identity(&staged)? != self.new {
                    if !self.verify(live, &staged, false)? {
                        return Err(self.conflict(&staged)?.into());
                    }
                    rollback(live, &staged)?;
                    if identity(&staged)? != self.new {
                        return Err(self.conflict(&staged)?.into());
                    }
                }
                sync_directory(live.parent().expect("destination has a parent"))?;
                sync_directory(staging)?;
            } else if identity(live)? != self.old {
                return Err(self.conflict(&staged)?.into());
            }
        }
        self.queue_cleanup(db)?;
        clean_staging(db, &self.staging, staging, self.staging_identity.as_deref())
    }

    /// Moves the row from `journal` to `staging_cleanup` in one transaction.
    fn queue_cleanup(&self, db: &Connection) -> Result<()> {
        // Once the exchange is settled, a failed deletion must not lock the live path.
        let tx = db.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO staging_cleanup (staging, path, staging_identity) VALUES (?, ?, ?)",
            params![
                bytes(&self.staging),
                bytes(&self.path),
                self.staging_identity
            ],
        )?;
        tx.execute("DELETE FROM journal WHERE id = ?", [self.id])?;
        Ok(tx.commit()?)
    }

    /// Builds the user-facing conflict message describing where the original
    /// or the unexpected entry was preserved.
    fn conflict(&self, staged: &Path) -> Result<Text> {
        let location = self.staging.display();
        Ok(if self.old.is_none() {
            Text::new(
                format!(
                    "The destination changed while creating the skill. Check staging at {location}"
                ),
                format!("创建技能期间目标已更改，请检查暂存目录 {location}"),
            )
        } else if identity(staged)? == self.old {
            Text::new(
                format!("The path changed outside SkillDock. The original is staged at {location}"),
                format!("路径发生外部变更，原件暂存于 {location}"),
            )
        } else {
            Text::new(
                format!("The path changed outside SkillDock. Check staging at {location}"),
                format!("路径发生外部变更，请检查暂存目录 {location}"),
            )
        })
    }
}

/// Confirms that `staging` is still the directory created for `key`.
///
/// A replaced staging directory is preserved and reported as an error, never
/// deleted: it may contain another writer's data.
fn verify_staging(key: &Path, staging: &Path, expected: Option<&str>) -> Result<bool> {
    match fs::symlink_metadata(staging) {
        Ok(info)
            if info.is_dir() && expected == Some(&format!("{}:{}", info.dev(), info.ino())) =>
        {
            Ok(true)
        }
        Ok(_) => bail!(Text::new(
            format!(
                "Could not verify the staging directory. It was kept at {}",
                key.display()
            ),
            format!("无法确认暂存目录，已保留在 {}", key.display()),
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Removes the staging directory only after its identity is verified, then
/// fsyncs the parent when it still exists.
fn remove_staging(key: &Path, staging: &Path, expected: Option<&str>) -> Result<()> {
    if verify_staging(key, staging, expected)? {
        fs::remove_dir_all(staging)?;
    }
    if let Some(parent) = staging.parent().filter(|parent| parent.is_dir()) {
        sync_directory(parent)?;
    }
    Ok(())
}

/// Removes a staged directory and drops its cleanup row.
fn clean_staging(
    db: &Connection,
    key: &Path,
    staging: &Path,
    expected: Option<&str>,
) -> Result<()> {
    remove_staging(key, staging, expected)?;
    db.execute(
        "DELETE FROM staging_cleanup WHERE staging = ?",
        [bytes(key)],
    )?;
    Ok(())
}

/// Re-opens the staging parent without creating it and retries cleanup.
///
/// A parent that no longer exists means the whole subtree is gone, so the
/// cleanup row can be dropped.
fn recover_staging(db: &Connection, staging: &Path, expected: Option<&str>) -> Result<()> {
    let parent = staging.parent().expect("staging has a parent");
    let handle = match destination_parent(parent, false, &mut CreatedDirectories::default()) {
        Ok(handle) => handle,
        Err(error)
            if error
                .chain()
                .any(|cause| cause.downcast_ref::<Errno>() == Some(&Errno::NOENT)) =>
        {
            db.execute(
                "DELETE FROM staging_cleanup WHERE staging = ?",
                [bytes(staging)],
            )?;
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let anchored = directory_handle(&handle).join(staging.file_name().expect("staging has a name"));
    clean_staging(db, staging, &anchored, expected)
}

/// Replays leftover journal rows after a crash.
///
/// Cleanup rows are retried first: they represent committed changes whose
/// staging directory could not be removed. Returns one diagnostic per path
/// that still needs attention, which the caller surfaces in the UI.
pub(crate) fn recover(db: &Connection) -> Result<Vec<(PathBuf, Text)>> {
    let mut query = db.prepare(
        "SELECT id, path, staging, old_entry, new_entry, committed, entry_name, staging_identity FROM journal ORDER BY id",
    )?;
    let changes = query
        .query_map([], |row| {
            Ok(Change {
                id: row.get(0)?,
                path: path(row.get(1)?),
                staging: path(row.get(2)?),
                staging_identity: row.get(7)?,
                old: row.get(3)?,
                new: row.get(4)?,
                committed: row.get(5)?,
                entry_name: row
                    .get::<_, Option<Vec<u8>>>(6)?
                    .map_or_else(|| PathBuf::from("entry"), path),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(query);
    let mut failures = Vec::new();
    let pending = {
        let mut query =
            db.prepare("SELECT staging, path, staging_identity FROM staging_cleanup")?;
        query
            .query_map([], |row| {
                Ok((
                    path(row.get(0)?),
                    path(row.get(1)?),
                    row.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (staging, destination, expected) in pending {
        if let Err(error) = recover_staging(db, &staging, expected.as_deref()) {
            failures.push((destination, Text::from_error(&error)));
        }
    }
    for change in changes {
        let cleanup = (|| {
            if change.committed {
                change.queue_cleanup(db)?;
                return recover_staging(db, &change.staging, change.staging_identity.as_deref());
            }
            let mut created = CreatedDirectories::default();
            let parent = change.path.parent().expect("destination has a parent");
            let handle = destination_parent(parent, false, &mut created)?;
            let live = directory_handle(&handle)
                .join(change.path.file_name().expect("destination has a name"));
            let stage_parent = change.staging.parent().expect("staging has a parent");
            let stage_handle = if stage_parent == parent {
                handle
            } else {
                destination_parent(stage_parent, false, &mut created)?
            };
            let stage = directory_handle(&stage_handle)
                .join(change.staging.file_name().expect("staging has a name"));
            change.clean(db, &live, &stage)
        })();
        if let Err(error) = cleanup {
            failures.push((change.path, Text::from_error(&error)));
        }
    }
    Ok(failures)
}

/// Result of a change: fully cleaned up, or committed with staging cleanup
/// still pending.
#[derive(Debug)]
pub(crate) enum ChangeOutcome {
    /// The change and its cleanup are complete.
    Complete,
    /// The change is durable, but the staging directory still needs removal.
    CleanupPending {
        /// Staging directory left on disk.
        staging: PathBuf,
        /// Why cleanup failed.
        error: anyhow::Error,
    },
}

/// Applies one filesystem change with crash recovery.
///
/// The protocol is:
/// 1. open the destination parent without following links;
/// 2. create and fsync a staging directory on the same filesystem;
/// 3. let `prepare` build the replacement entry, then record both identities;
/// 4. verify the destination still matches the identity captured in `old`;
/// 5. exchange live and staged entries, then verify the result;
/// 6. commit the database transaction (`record`) and mark the row committed;
/// 7. remove the staged original.
///
/// A failure before the exchange restores the live path; a crash after the
/// exchange is repaired by [`recover`]. `create_parent` allows missing parent
/// directories, which are removed again if the change does not commit.
pub(crate) fn change(
    db: &mut Connection,
    destination: &Path,
    create_parent: bool,
    old: Option<String>,
    prepare: impl FnOnce(&Path, &Path) -> Result<()>,
    record: impl FnOnce(&Transaction<'_>, &Path) -> Result<()>,
) -> Result<ChangeOutcome> {
    let parent = destination.parent().localized(Text::new(
        "The destination has no parent directory",
        "缺少目标父目录",
    ))?;
    let name = destination
        .file_name()
        .localized(Text::new("The destination has no name", "缺少目标名称"))?;
    let mut created = CreatedDirectories::default();
    let handle = destination_parent(parent, create_parent, &mut created)?;
    let anchored_parent = directory_handle(&handle);
    let live = anchored_parent.join(name);
    let stage = tempfile::Builder::new()
        .prefix(".skilldock-")
        .tempdir_in(&anchored_parent)?;
    let stage_name = stage.path().file_name().expect("tempdir has a name");
    let stage_handle = openat(&*handle, stage_name, DIRECTORY, Mode::empty())?;
    let stat = fstat(&stage_handle)?;
    let staging_identity = format!("{}:{}", stat.st_dev, stat.st_ino);
    let staging = parent.join(stage_name);
    // Take ownership before the journal row exists: dropping the TempDir would
    // delete the staging directory that crash recovery needs.
    let active_stage = stage.keep();
    let stage_dir = directory_handle(&stage_handle);
    let entry = stage_dir.join(name);
    let prepared = (|| {
        prepare(&entry, &anchored_parent)?;
        sync_directory(&stage_dir)?;
        sync_directory(&anchored_parent)?;
        let new = identity(&entry)?;
        // Record the inode on each side. It works for files, directories and even dangling links.
        db.execute(
            "INSERT INTO journal (path, staging, old_entry, new_entry, entry_name, staging_identity)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![bytes(destination), bytes(&staging), old, new, name.as_bytes(), staging_identity],
        )?;
        Ok(new)
    })();
    let new = match prepared {
        Ok(new) => new,
        Err(error) => {
            return match remove_staging(&staging, &active_stage, Some(&staging_identity)) {
                Ok(()) => Err(error),
                Err(cleanup) => Err(error).localized(Text::from_error(&cleanup)),
            };
        }
    };
    let mut change = Change {
        id: db.last_insert_rowid(),
        path: destination.to_owned(),
        staging,
        staging_identity: Some(staging_identity),
        old,
        new,
        committed: false,
        entry_name: name.into(),
    };
    let result = (|| {
        ensure!(
            verify_staging(
                &change.staging,
                &active_stage,
                change.staging_identity.as_deref()
            )?,
            Text::new("The staging directory disappeared", "暂存目录已消失")
        );
        if !change.verify(&live, &entry, true)? {
            bail!(Text::new(
                "The destination changed after the preview. Rescan and try again.",
                "目标在预览之后发生变化，请刷新"
            ));
        }
        change.exchange(&live, &entry, true)?;
        if !change.verify(&live, &entry, false)? {
            // If an outside writer won the race, return its entry to the live path.
            if identity(&live)? == change.new && identity(&entry)?.is_some() && change.old.is_some()
            {
                change.exchange(&live, &entry, false)?;
                if identity(&entry)? != change.new {
                    return Err(change.conflict(&entry)?.into());
                }
            }
            bail!(Text::new(
                "The destination changed while it was being written. Rescan and try again.",
                "目标在写入期间发生变化，请刷新"
            ));
        }
        let tx = db.transaction()?;
        record(&tx, &entry)?;
        tx.execute("UPDATE journal SET committed = 1 WHERE id = ?", [change.id])?;
        tx.commit()?;
        change.committed = true;
        created.0.clear();
        Ok(())
    })();
    let recovery = change.clean(db, &live, &active_stage);
    match (result, recovery) {
        (Ok(()), Ok(())) => Ok(ChangeOutcome::Complete),
        (Ok(()), Err(error)) => Ok(ChangeOutcome::CleanupPending {
            staging: change.staging,
            error,
        }),
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(recovery)) => Err(error).localized(
            Text::from_error(&recovery)
                .prefixed(Text::new("Recovery needs attention", "恢复操作需要处理")),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A cleanup row whose staging directory was replaced must not delete the
    /// replacement, and a later change must still work.
    #[test]
    fn pending_cleanup_can_resume_without_blocking_the_destination() -> Result<()> {
        let root = tempfile::tempdir()?;
        let destination = root.path().join("skill");
        fs::write(&destination, "original")?;
        let connection_path = root.path().join("library.sqlite3");
        let staging = {
            let mut db = Connection::open(&connection_path)?;
            initialize(&db)?;
            db.execute_batch(
                "CREATE TRIGGER interrupt_cleanup BEFORE DELETE ON journal
                 BEGIN SELECT RAISE(ABORT, 'test cleanup interruption'); END;",
            )?;
            change(
                &mut db,
                &destination,
                false,
                identity(&destination)?,
                |staged, _| Ok(fs::write(staged, "committed")?),
                |_, _| Ok(()),
            )?;
            let (staging_path, expected) =
                db.query_row("SELECT staging, staging_identity FROM journal", [], |row| {
                    Ok((path(row.get(0)?), row.get::<_, Option<String>>(1)?))
                })?;
            assert_eq!(expected, identity(&staging_path)?);
            db.execute_batch("DROP TRIGGER interrupt_cleanup")?;
            staging_path
        };
        let original_stage = root.path().join(".original");
        fs::rename(&staging, &original_stage)?;
        fs::create_dir(&staging)?;
        fs::write(staging.join("keep"), "unrelated files")?;
        let mut db = Connection::open(&connection_path)?;
        assert_eq!(recover(&db)?.len(), 1);
        assert_eq!(recover(&db)?.len(), 1);
        assert_eq!(fs::read_to_string(staging.join("keep"))?, "unrelated files");
        change(
            &mut db,
            &destination,
            false,
            identity(&destination)?,
            |staged, _| Ok(fs::write(staged, "next change")?),
            |_, _| Ok(()),
        )?;
        assert_eq!(fs::read_to_string(&destination)?, "next change");
        fs::rename(&staging, root.path().join(".foreign"))?;
        fs::rename(&original_stage, &staging)?;
        assert!(recover(&db)?.is_empty());
        assert!(!staging.exists());
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM staging_cleanup", [], |row| row
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }

    /// Recovery only releases the staging cleanup row when the original link
    /// is verifiably live again.
    #[test]
    fn interrupted_disable_unlocks_only_when_the_original_link_is_live() -> Result<()> {
        for original_is_live in [true, false] {
            let root = tempfile::tempdir()?;
            let live = root.path().join("skill");
            let staging = root.path().join(".stage");
            fs::create_dir(&staging)?;
            symlink("library-copy", &live)?;
            let old = identity(&live)?;
            let staging_identity = identity(&staging)?;
            if !original_is_live {
                fs::rename(&live, staging.join("skill"))?;
            }
            let saved_stage = root.path().join(".saved-stage");
            fs::rename(&staging, &saved_stage)?;
            fs::create_dir(&staging)?;
            fs::write(staging.join("keep"), "replacement")?;
            let db = Connection::open_in_memory()?;
            initialize(&db)?;
            db.execute(
                "INSERT INTO journal (path, staging, old_entry, entry_name, staging_identity)
                 VALUES (?, ?, ?, ?, ?)",
                params![
                    bytes(&live),
                    bytes(&staging),
                    old,
                    b"skill",
                    staging_identity
                ],
            )?;

            let failures = recover(&db)?;
            assert_eq!(failures.len(), 1);
            assert!(
                failures[0]
                    .1
                    .to_string()
                    .contains("Could not verify the staging directory")
            );
            assert_eq!(fs::read_to_string(staging.join("keep"))?, "replacement");
            assert_eq!(
                db.query_row("SELECT COUNT(*) FROM journal", [], |row| row
                    .get::<_, i64>(0))?,
                i64::from(!original_is_live)
            );
            assert_eq!(identity(&live)? == old, original_is_live);
            if !original_is_live {
                assert_eq!(identity(&saved_stage.join("skill"))?, old);
            }
        }
        Ok(())
    }

    /// A rollback that finds an unexpected entry preserves it rather than
    /// losing another writer's data.
    #[test]
    fn rollback_conflict_keeps_the_unexpected_displaced_entry() -> Result<()> {
        let root = tempfile::tempdir()?;
        let live = root.path().join("skill");
        let staging = root.path().join(".stage");
        let staged = staging.join("skill");
        let unexpected = root.path().join("unexpected");
        fs::create_dir(&staging)?;
        fs::write(&live, "prepared replacement")?;
        fs::write(&staged, "original entry")?;
        fs::write(&unexpected, "other writer's entry")?;
        let db = Connection::open_in_memory()?;
        initialize(&db)?;
        let change = Change {
            id: 1,
            path: live.clone(),
            staging: staging.clone(),
            staging_identity: identity(&staging)?,
            old: identity(&staged)?,
            new: identity(&live)?,
            committed: false,
            entry_name: "skill".into(),
        };
        db.execute(
            "INSERT INTO journal (id, path, staging, old_entry, new_entry, entry_name, staging_identity)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![change.id, bytes(&live), bytes(&staging), change.old, change.new,
                bytes(&change.entry_name), change.staging_identity],
        )?;
        assert!(change.verify(&live, &staged, false)?);
        let error = change
            .clean_with_exchange(&db, &live, &staging, |live, staged| {
                fs::rename(&unexpected, live)?;
                change.exchange(live, staged, false)
            })
            .unwrap_err()
            .to_string();
        assert!(error.contains("Check staging"));
        assert!(!error.contains("original is staged"));
        assert_eq!(fs::read_to_string(&live)?, "original entry");
        assert_eq!(fs::read_to_string(&staged)?, "other writer's entry");
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM staging_cleanup", [], |row| row
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }

    /// Failed changes remove created parents, and creation never follows a
    /// symlinked component.
    #[test]
    fn missing_components_are_removed_on_failure_and_never_created_through_a_link() -> Result<()> {
        let root = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        let mut db = Connection::open_in_memory()?;
        initialize(&db)?;
        let destination = root.path().join("parent/skills/review");
        let result = change(
            &mut db,
            &destination,
            true,
            None,
            |staged, _| Ok(fs::write(staged, "test package")?),
            |_, _| bail!("simulated database failure"),
        );
        assert!(result.is_err());
        assert!(!root.path().join("parent").exists());
        symlink(other.path(), root.path().join("parent"))?;
        let result = change(
            &mut db,
            &destination,
            true,
            None,
            |staged, _| Ok(fs::write(staged, "test package")?),
            |_, _| Ok(()),
        );
        assert!(result.is_err());
        assert!(fs::read_dir(other.path())?.next().is_none());
        Ok(())
    }

    /// An interrupted exchange is rolled back without losing the original;
    /// a legacy row without staging identity keeps its contents.
    #[test]
    fn resumes_an_interrupted_exchange_without_losing_the_original() -> Result<()> {
        let root = tempfile::tempdir()?;
        let destination = root.path().join("skill");
        let staging = root.path().join(".stage");
        fs::create_dir(&destination)?;
        fs::write(destination.join("SKILL.md"), "original package")?;
        fs::create_dir(&staging)?;
        symlink(root.path().join("stored"), staging.join("entry"))?;
        let connection = Connection::open(root.path().join("journal.sqlite3"))?;
        connection.execute_batch(
            "CREATE TABLE journal (
            id INTEGER PRIMARY KEY, path BLOB UNIQUE NOT NULL, staging BLOB NOT NULL,
            old_entry TEXT, new_entry TEXT, committed INTEGER NOT NULL DEFAULT 0
        );",
        )?;
        let old = identity(&destination)?;
        let new = identity(&staging.join("entry"))?;
        let change = Change {
            id: 1,
            path: destination.clone(),
            staging: staging.clone(),
            staging_identity: None,
            old,
            new,
            committed: false,
            entry_name: "entry".into(),
        };
        connection.execute(
            "INSERT INTO journal (id, path, staging, old_entry, new_entry) VALUES (?, ?, ?, ?, ?)",
            params![
                1,
                bytes(&destination),
                bytes(&staging),
                change.old,
                change.new
            ],
        )?;
        change.exchange(&destination, &staging.join("entry"), true)?;
        assert!(destination.is_symlink());
        drop(connection);

        let connection = Connection::open(root.path().join("journal.sqlite3"))?;
        initialize(&connection)?;
        assert_eq!(recover(&connection)?.len(), 1);
        assert_eq!(
            fs::read_to_string(destination.join("SKILL.md"))?,
            "original package"
        );
        // A legacy row has no trustworthy staging identity. Preserve its contents.
        assert!(staging.join("entry").is_symlink());
        fs::remove_dir_all(&staging)?;
        assert!(recover(&connection)?.is_empty());
        Ok(())
    }

    /// A failure after the exchange but before the database commit restores
    /// the original and leaves no journal row.
    #[test]
    fn rolls_back_when_recording_a_change_fails() -> Result<()> {
        let root = tempfile::tempdir()?;
        let original = root.path().join("skill");
        fs::write(&original, "original")?;
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(SCHEMA)?;
        let result = change(
            &mut db,
            &original,
            false,
            identity(&original)?,
            |staged, _| Ok(symlink("dest", staged)?),
            |_, _| bail!("simulated database failure"),
        );
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&original)?, "original");
        assert!(recover(&db)?.is_empty());
        Ok(())
    }
}
