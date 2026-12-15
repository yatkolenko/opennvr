//! Schema owner: local OpenNVR service. Browser clients do not replicate it.
//! The caller holds the instance lock before opening SQLite or upgrading it.
use super::{
    Connection, File, MetadataExt, OpenOptions, OpenOptionsExt, Path, Result, ensure, fs,
    private_file,
};
use rusqlite::OpenFlags;
use rustix::fs::{RenameFlags, renameat_with};

pub(super) const INITIAL: &str = include_str!("../schema/001.sql.txt");
const CAMERA_QUOTAS: &str = include_str!("../schema/002.sql.txt");
const SNAPSHOT: &str = "index.v1.sqlite";
const TEMP: &str = "index.v1.sqlite.part";

pub(super) fn upgrade(db: &Connection, root: &Path) -> Result<()> {
    match db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? {
        0 => db.execute_batch(INITIAL)?,
        1 => backup(db, root)?,
        2 => return Ok(()),
        _ => anyhow::bail!("unsupported schema"),
    }
    db.execute_batch(CAMERA_QUOTAS)?;
    Ok(())
}

fn private_snapshot(path: &Path, root: &File) -> Result<File> {
    let file = private_file(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.mode() & 0o777 == 0o600
            && meta.uid() == root.metadata()?.uid()
            && meta.dev() == root.metadata()?.dev()
    );
    Ok(file)
}

fn verify(path: &Path) -> Result<()> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF")?;
    ensure!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? == 1);
    ensure!(db.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))? == "ok");
    ensure!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type='table'
            AND name IN ('cameras','clips','heartbeat','events','limits','users')",
            [],
            |r| r.get::<_, i64>(0)
        )? == 6
    );
    Ok(())
}

fn backup(db: &Connection, root: &Path) -> Result<()> {
    snapshot(root, |temp| {
        // VACUUM sees committed WAL pages as well as the main database.
        let name = temp
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid database path"))?;
        db.execute("VACUUM INTO ?1", [name])?;
        Ok(())
    })
}

const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

fn standalone(root: &Path, name: &str) -> Result<()> {
    for suffix in SIDECARS {
        let path = root.join(format!("{name}{suffix}"));
        ensure!(!path.is_symlink() && !path.try_exists()?);
    }
    Ok(())
}

fn discard_partial(root: &Path, dir: &File) -> Result<()> {
    let temp = root.join(TEMP);
    if !temp.is_symlink() && !temp.try_exists()? {
        return standalone(root, TEMP);
    }
    // A power cut during VACUUM can leave a partial database and a journal.
    // These names belong to staging only. Reject links and foreign ownership.
    private_snapshot(&temp, dir)?;
    for suffix in SIDECARS {
        let path = root.join(format!("{TEMP}{suffix}"));
        if path.is_symlink() || path.try_exists()? {
            private_snapshot(&path, dir)?;
            fs::remove_file(path)?;
        }
    }
    fs::remove_file(temp)?;
    dir.sync_all()?;
    Ok(())
}

fn snapshot(root: &Path, vacuum: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let dir = File::open(root)?;
    let target = root.join(SNAPSHOT);
    let temp = root.join(TEMP);
    // Never let a substituted SQLite sidecar affect verification.
    standalone(root, SNAPSHOT)?;
    if target.is_symlink() || target.try_exists()? {
        let file = private_snapshot(&target, &dir)?;
        verify(&target)?;
        file.sync_all()?;
        dir.sync_all()?;
        return Ok(());
    }
    discard_partial(root, &dir)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temp)?;
    let matches = || -> Result<bool> {
        let actual = private_snapshot(&temp, &dir)?.metadata()?;
        Ok(actual.ino() == file.metadata()?.ino())
    };
    let result = (|| -> Result<()> {
        vacuum(&temp)?;
        standalone(root, TEMP)?;
        ensure!(matches()?);
        verify(&temp)?;
        file.sync_all()?;
        ensure!(matches()?);
        renameat_with(&dir, TEMP, &dir, SNAPSHOT, RenameFlags::NOREPLACE)?;
        dir.sync_all()?;
        Ok(())
    })();
    if result.is_err() && matches().unwrap_or(false) {
        let _ = discard_partial(root, &dir);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use tempfile::TempDir;

    fn legacy() -> (TempDir, Connection) {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let db = Connection::open(dir.path().join("index.sqlite")).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF;",
        )
        .unwrap();
        db.execute_batch(INITIAL).unwrap();
        db.execute_batch(
            "INSERT INTO cameras VALUES('a','{}','secret',3,20),('b','{}','other',4,0);
             INSERT INTO clips VALUES('x','a',1,2,10,1,1),('y','a',2,3,20,0,0);
             INSERT INTO users VALUES('admin','hash',1,'[]');",
        )
        .unwrap();
        (dir, db)
    }

    fn version(db: &Connection) -> i64 {
        db.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn upgrade_snapshots_committed_wal_and_preserves_a_completed_backup() {
        let (dir, db) = legacy();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join(SNAPSHOT);
        // Power cut during VACUUM and then after the durable rename but
        // before the migration transaction starts.
        super::super::write_new(&root.join(TEMP), b"torn output").unwrap();
        backup(&db, &root).unwrap();
        assert_eq!(version(&db), 1);
        assert!(!root.join(TEMP).exists());
        let meta = path.metadata().unwrap();
        assert_eq!(meta.mode() & 0o777, 0o600);
        let before = fs::read(&path).unwrap();
        upgrade(&db, &root).unwrap();
        upgrade(&db, &root).unwrap();
        assert_eq!(version(&db), 2);
        assert_eq!(path.metadata().unwrap().ino(), meta.ino());
        assert_eq!(fs::read(&path).unwrap(), before);
        let copy = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(version(&copy), 1);
        assert_eq!(
            copy.query_row("SELECT sum(size) FROM clips", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            30
        );
        assert_eq!(
            copy.query_row("SELECT hash FROM users", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "hash"
        );
        let usage = || {
            db.query_row(
            "SELECT sum(quota),sum(used),sum(CASE WHEN id='a' THEN used ELSE 0 END) FROM cameras",
            [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
        ).unwrap()
        };
        assert_eq!(usage(), (0, 30, 30));
        db.execute_batch("UPDATE clips SET size=25,camera='b' WHERE id='y';")
            .unwrap();
        assert_eq!(usage(), (0, 35, 10));
        db.execute_batch("DELETE FROM clips WHERE id='x';").unwrap();
        assert_eq!(usage(), (0, 25, 0));
        db.execute_batch("BEGIN; DELETE FROM clips; ROLLBACK;")
            .unwrap();
        assert_eq!(usage(), (0, 25, 0));
    }

    #[test]
    fn migration_rejects_links_and_invalid_snapshots_without_touching_v1() {
        let (dir, db) = legacy();
        let root = dir.path().canonicalize().unwrap();
        let unrelated = root.join("unrelated");
        super::super::write_new(&unrelated, b"preserve").unwrap();
        for path in [
            root.join(SNAPSHOT),
            root.join(TEMP),
            root.join(format!("{TEMP}-journal")),
        ] {
            symlink(&unrelated, &path).unwrap();
            assert!(upgrade(&db, &root).is_err());
            assert_eq!(version(&db), 1);
            fs::remove_file(&path).unwrap();
            fs::hard_link(&unrelated, &path).unwrap();
            assert!(upgrade(&db, &root).is_err());
            assert_eq!(version(&db), 1);
            fs::remove_file(&path).unwrap();
            assert_eq!(fs::read(&unrelated).unwrap(), b"preserve");
        }
        let target = root.join(SNAPSHOT);
        super::super::write_new(&target, b"bad backup").unwrap();
        assert!(upgrade(&db, &root).is_err());
        assert_eq!(version(&db), 1);
        assert_eq!(fs::read(&target).unwrap(), b"bad backup");
        fs::remove_file(target).unwrap();
        upgrade(&db, &root).unwrap();
        assert_eq!(version(&db), 2);
    }

    #[test]
    fn backup_out_of_space_never_publishes_a_partial_copy() {
        let (dir, db) = legacy();
        let root = dir.path().canonicalize().unwrap();
        let journal = root.join(format!("{TEMP}-journal"));
        let error = snapshot(&root, |temp| {
            fs::write(temp, b"partial output")?;
            super::super::write_new(&journal, b"incomplete journal")?;
            Err(std::io::Error::from_raw_os_error(libc::ENOSPC).into())
        })
        .unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(libc::ENOSPC)
        );
        assert_eq!(version(&db), 1);
        assert!(!root.join(SNAPSHOT).exists());
        assert!(!root.join(TEMP).exists());
        assert!(!journal.exists());
        upgrade(&db, &root).unwrap();
        verify(&root.join(SNAPSHOT)).unwrap();
        assert_eq!(version(&db), 2);
    }

    #[test]
    fn transaction_failure_leaves_v1_recoverable_and_retryable() {
        let (dir, db) = legacy();
        let root = dir.path().canonicalize().unwrap();
        // Simulate an interrupted migration without exhausting a real volume.
        db.execute_batch(
            "CREATE TRIGGER clips_account_insert AFTER INSERT ON clips BEGIN SELECT 1; END;",
        )
        .unwrap();
        assert!(upgrade(&db, &root).is_err());
        drop(db);
        let db = Connection::open(root.join("index.sqlite")).unwrap();
        assert_eq!(version(&db), 1);
        assert!(db.prepare("SELECT quota FROM cameras").is_err());
        verify(&root.join(SNAPSHOT)).unwrap();
        db.execute_batch("DROP TRIGGER clips_account_insert;")
            .unwrap();
        upgrade(&db, &root).unwrap();
        assert_eq!(version(&db), 2);
    }
}
