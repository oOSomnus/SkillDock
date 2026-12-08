use crate::i18n::{LocalizedContext, LocalizedText as Text};

use std::{
    fs,
    io::ErrorKind,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
};

use anyhow::{Result, bail};
use rusqlite::{Connection, Transaction, params};
use rustix::fs::{CWD, RenameFlags, renameat_with};

use crate::package::sync_directory;

pub(crate) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS journal (
        id INTEGER PRIMARY KEY, path BLOB UNIQUE NOT NULL, staging BLOB NOT NULL,
        old_entry TEXT, new_entry TEXT, committed INTEGER NOT NULL DEFAULT 0
    );
";

pub(crate) fn bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

pub(crate) fn path(bytes: Vec<u8>) -> PathBuf {
    PathBuf::from(std::ffi::OsString::from_vec(bytes))
}

pub(crate) fn identity(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(Some(format!("{}:{}", info.dev(), info.ino()))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

struct Change {
    id: i64,
    path: PathBuf,
    staging: PathBuf,
    old: Option<String>,
    new: Option<String>,
    committed: bool,
}

impl Change {
    fn entry(&self) -> PathBuf {
        self.staging.join("entry")
    }

    fn verify(&self, before: bool) -> Result<bool> {
        let (live, staged) = if before {
            (&self.old, &self.new)
        } else {
            (&self.new, &self.old)
        };
        Ok(identity(&self.path)? == *live && identity(&self.entry())? == *staged)
    }

    fn exchange(&self, forward: bool) -> Result<()> {
        let entry = self.entry();
        let (old, new) = if forward {
            (&self.old, &self.new)
        } else {
            (&self.new, &self.old)
        };
        match (old.is_some(), new.is_some()) {
            (true, true) => renameat_with(CWD, &self.path, CWD, &entry, RenameFlags::EXCHANGE)?,
            (true, false) => renameat_with(CWD, &self.path, CWD, &entry, RenameFlags::NOREPLACE)?,
            (false, true) => renameat_with(CWD, &entry, CWD, &self.path, RenameFlags::NOREPLACE)?,
            (false, false) => bail!(Text::new(
                "There are no files to change",
                "没有需要变更的文件"
            )),
        };
        sync_directory(self.path.parent().localized(Text::new(
            "The destination has no parent directory",
            "缺少目标父目录",
        ))?)?;
        sync_directory(&self.staging)?;
        Ok(())
    }

    fn clean(self, db: &Connection) -> Result<()> {
        if !self.committed && !self.verify(true)? {
            if self.verify(false)? {
                self.exchange(false)?;
            } else if identity(&self.entry())? != self.new {
                bail!(Text::new(
                    format!(
                        "The path changed outside SkillDock. The original is staged at {}",
                        self.staging.display()
                    ),
                    format!("路径发生外部变更，原件暂存于 {}", self.staging.display()),
                ));
            }
        }
        match fs::remove_dir_all(&self.staging) {
            Ok(()) => sync_directory(self.staging.parent().localized(Text::new(
                "The staging directory has no parent",
                "缺少暂存父目录",
            ))?)?,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        db.execute("DELETE FROM journal WHERE id = ?", [self.id])?;
        Ok(())
    }
}

pub(crate) fn recover(db: &Connection) -> Result<Vec<(PathBuf, Text)>> {
    let mut query = db.prepare(
        "SELECT id, path, staging, old_entry, new_entry, committed FROM journal ORDER BY id",
    )?;
    let changes = query
        .query_map([], |row| {
            Ok(Change {
                id: row.get(0)?,
                path: path(row.get(1)?),
                staging: path(row.get(2)?),
                old: row.get(3)?,
                new: row.get(4)?,
                committed: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(query);
    let mut failures = Vec::new();
    for change in changes {
        let path = change.path.clone();
        if let Err(error) = change.clean(db) {
            failures.push((path, Text::from_error(&error)));
        }
    }
    Ok(failures)
}

pub(crate) fn change(
    db: &mut Connection,
    destination: &Path,
    outside_root: &Path,
    old: Option<String>,
    prepare: impl FnOnce(&Path) -> Result<()>,
    record: impl FnOnce(&Transaction<'_>, &Path) -> Result<()>,
) -> Result<()> {
    let stage = tempfile::Builder::new()
        .prefix(".skilldock-")
        .tempdir_in(outside_root)?;
    let entry = stage.path().join("entry");
    prepare(&entry)?;
    sync_directory(stage.path())?;
    sync_directory(outside_root)?;
    let new = identity(&entry)?;
    // Record the inode on each side. It works for files, directories and even dangling links.
    db.execute(
        "INSERT INTO journal (path, staging, old_entry, new_entry) VALUES (?, ?, ?, ?)",
        params![bytes(destination), bytes(stage.path()), old, new],
    )?;
    let mut change = Change {
        id: db.last_insert_rowid(),
        path: destination.to_owned(),
        staging: stage.keep(),
        old,
        new,
        committed: false,
    };
    let result = (|| {
        if !change.verify(true)? {
            bail!(Text::new(
                "The destination changed after the preview. Rescan and try again.",
                "目标在预览之后发生变化，请刷新"
            ));
        }
        change.exchange(true)?;
        if !change.verify(false)? {
            // If an outside writer won the race, return its entry to the live path.
            if identity(destination)? == change.new
                && identity(&change.entry())?.is_some()
                && change.old.is_some()
            {
                change.exchange(false)?;
                change.old = identity(destination)?;
                db.execute(
                    "UPDATE journal SET old_entry = ? WHERE id = ?",
                    params![change.old, change.id],
                )?;
            }
            bail!(Text::new(
                "The destination changed while it was being written. Rescan and try again.",
                "目标在写入期间发生变化，请刷新"
            ));
        }
        let tx = db.transaction()?;
        record(&tx, &change.entry())?;
        tx.execute("UPDATE journal SET committed = 1 WHERE id = ?", [change.id])?;
        tx.commit()?;
        change.committed = true;
        Ok(())
    })();
    let recovery = change.clean(db);
    match (result, recovery) {
        (Ok(()), _) => Ok(()), // A committed operation can clean its private staging directory on the next scan.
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

    #[test]
    fn resumes_an_interrupted_exchange_without_losing_the_original() -> Result<()> {
        let root = tempfile::tempdir()?;
        let destination = root.path().join("skill");
        let staging = root.path().join(".stage");
        fs::create_dir(&destination)?;
        fs::write(destination.join("SKILL.md"), "original package")?;
        fs::create_dir(&staging)?;
        symlink(root.path().join("stored"), staging.join("entry"))?;
        let mut connection = Connection::open(root.path().join("journal.sqlite3"))?;
        connection.execute_batch(SCHEMA)?;
        let old = identity(&destination)?;
        let new = identity(&staging.join("entry"))?;
        let change = Change {
            id: 1,
            path: destination.clone(),
            staging: staging.clone(),
            old,
            new,
            committed: false,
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
        change.exchange(true)?;
        assert!(destination.is_symlink());
        drop(connection);

        connection = Connection::open(root.path().join("journal.sqlite3"))?;
        assert!(recover(&connection)?.is_empty());
        assert_eq!(
            fs::read_to_string(destination.join("SKILL.md"))?,
            "original package"
        );
        assert!(!staging.exists());
        assert!(recover(&connection)?.is_empty());
        Ok(())
    }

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
            root.path(),
            identity(&original)?,
            |staged| Ok(symlink("dest", staged)?),
            |_, _| bail!("simulated database failure"),
        );
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&original)?, "original");
        assert!(recover(&db)?.is_empty());
        Ok(())
    }
}
