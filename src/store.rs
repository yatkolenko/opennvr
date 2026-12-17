//! Single local SQLite index. Only generated file names are ever opened.
mod migration;
mod retention;
pub(crate) mod sessions;

use crate::media;
use anyhow::{Result, ensure};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305,
    aead::{Aead, Payload},
};
use rand::{RngCore, rngs::OsRng};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, atomic::AtomicBool},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
pub fn id() -> String {
    Uuid::new_v4().simple().to_string()
}
pub fn valid_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit())
}
pub fn private_file(path: &Path) -> Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = f.metadata()?;
    ensure!(m.is_file() && m.nlink() == 1);
    Ok(f)
}
fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    File::open(path.parent().unwrap())?.sync_all()?;
    Ok(())
}
#[derive(Clone, Deserialize, Serialize, PartialEq)]
pub struct Camera {
    pub id: String,
    pub name: String,
    pub mode: String,
    #[serde(default)]
    pub paused: bool,
    pub zones: Vec<Vec<[f64; 2]>>,
    pub sensitivity: u8,
    #[serde(default)]
    pub local_exposure: bool,
    #[serde(default)]
    pub headlight_filter: bool,
    pub pre: u32,
    pub post: u32,
    pub priority: u8,
    pub days: u32,
    #[serde(skip)]
    pub secret: String,
}
#[derive(Default, Serialize, Deserialize)]
pub struct Endpoint {
    pub url: String,
    pub username: String,
    pub password: String,
    pub sub_url: String,
}
#[derive(Serialize, Clone)]
pub struct Clip {
    pub id: String,
    pub camera: String,
    pub start: i64,
    pub end: i64,
    pub size: u64,
    pub protected: bool,
}
impl Clip {
    pub fn file(&self) -> Result<String> {
        ensure!(valid_id(&self.id) && valid_id(&self.camera) && self.start >= 0);
        Ok(format!("{}_{}_{}.mp4", self.camera, self.start, self.id))
    }
    fn parse(name: &str) -> Option<Self> {
        let mut fields = name.strip_suffix(".mp4")?.split('_');
        let clip = Self {
            camera: fields.next()?.into(),
            start: fields.next()?.parse().ok()?,
            id: fields.next()?.into(),
            end: 0,
            size: 0,
            protected: false,
        };
        (clip.file().ok()? == name).then_some(clip)
    }
    fn row(r: &rusqlite::Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            camera: r.get(1)?,
            start: r.get(2)?,
            end: r.get(3)?,
            size: r.get::<_, i64>(4)? as u64,
            protected: r.get(5)?,
        })
    }
}
#[derive(Serialize)]
pub struct Incident {
    pub id: i64,
    pub camera: String,
    pub start: i64,
    pub end: Option<i64>,
    pub kind: String,
    pub video: Option<String>,
}
pub struct Store {
    pub root: PathBuf,
    archive: PathBuf,
    _lock: File,
    dir: File,
    db: Mutex<Connection>,
    pending: Mutex<std::collections::HashMap<String, retention::Pending>>,
    cipher: XChaCha20Poly1305,
    pub clock_ok: AtomicBool,
}

pub const MB: u64 = 1_000_000;
impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        // Only a provisioned directory may be used. Never create its parents.
        ensure!(
            root.is_dir()
                && !root.is_symlink()
                && root.metadata()?.permissions().mode() & 0o077 == 0
        );
        let root = root.canonicalize()?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(root.join("writer.lock"))?;
        ensure!(lock.metadata()?.nlink() == 1);
        lock.try_lock()?;
        let archive = root.join("archive");
        for path in [&archive, &root.join("secrets")] {
            if !path.try_exists()? {
                fs::create_dir(path)?;
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            }
            ensure!(
                path.is_dir()
                    && !path.is_symlink()
                    && path.metadata()?.dev() == root.metadata()?.dev()
            );
        }
        let dir = File::open(&archive)?;
        let key_path = root.join("device.key");
        let db_path = root.join("index.sqlite");
        if !key_path.try_exists()? && !db_path.try_exists()? {
            let mut key = [0; 32];
            OsRng.fill_bytes(&mut key);
            write_new(&key_path, &key)?;
        }
        let mut key = Vec::new();
        private_file(&key_path)?.take(33).read_to_end(&mut key)?;
        ensure!(key.len() == 32);
        let cipher = XChaCha20Poly1305::new(key.as_slice().into());
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let p = root.join(format!("index.sqlite{suffix}"));
            ensure!(!p.is_symlink());
            if p.try_exists()? {
                private_file(&p)?;
            }
        }
        let db = Connection::open(db_path)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")?;
        migration::upgrade(&db, &root)?;
        if db.query_row("SELECT count(*) FROM users", [], |r| r.get::<_, u32>(0))? == 0
            && !root.join("setup.token").try_exists()?
        {
            write_new(&root.join("setup.token"), id().as_bytes())?;
        }
        let store = Self {
            root,
            archive,
            dir,
            _lock: lock,
            db: Mutex::new(db),
            pending: Mutex::default(),
            cipher,
            clock_ok: AtomicBool::new(false),
        };
        store.recover()?;
        Ok(store)
    }
    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn ready(&self) -> bool {
        let same = || -> Result<()> {
            let m = self.archive.symlink_metadata()?;
            let held = self.dir.metadata()?;
            ensure!(
                m.is_dir()
                    && m.dev() == held.dev()
                    && m.ino() == held.ino()
                    && self.root.metadata()?.dev() == held.dev()
            );
            ensure!(
                self.root.join("writer.lock").symlink_metadata()?.ino()
                    == self._lock.metadata()?.ino()
            );
            Ok(())
        };
        same().is_ok()
    }
    pub fn free(&self) -> Result<u64> {
        ensure!(self.ready());
        Ok(fs2::available_space(&self.archive)?)
    }
    pub fn save_camera(&self, c: &Camera, ep: &Endpoint, quota_mb: Option<i64>) -> Result<()> {
        ensure!(quota_mb.is_none_or(|n| (0..=1_000_000_000).contains(&n)));
        let quota = quota_mb.map(|n| n * MB as i64);
        let secret = id();
        let mut blob = vec![0; 24];
        OsRng.fill_bytes(&mut blob);
        let value = serde_json::to_vec(ep)?;
        let sealed = self
            .cipher
            .encrypt(
                blob.as_slice().into(),
                Payload {
                    msg: &value,
                    aad: c.id.as_bytes(),
                },
            )
            .map_err(|_| anyhow::anyhow!("seal"))?;
        blob.extend(sealed);
        write_new(&self.root.join("secrets").join(&secret), &blob)?;
        let db = self.conn();
        let old: Option<String> = db
            .query_row("SELECT secret FROM cameras WHERE id=?", [&c.id], |r| {
                r.get(0)
            })
            .optional()?;
        db.execute(
            "INSERT INTO cameras(id,config,secret,priority,days,quota)
                VALUES(?1,?2,?3,?4,?5,coalesce(?6,0))
              ON CONFLICT(id) DO UPDATE SET config=excluded.config,secret=excluded.secret,
                priority=excluded.priority,days=excluded.days,quota=coalesce(?6,cameras.quota)",
            params![
                c.id,
                serde_json::to_string(c)?,
                secret,
                c.priority,
                c.days,
                quota
            ],
        )?;
        if let Some(old) = old.filter(|s| valid_id(s)) {
            let _ = fs::remove_file(self.root.join("secrets").join(old));
        }
        Ok(())
    }
    pub fn endpoint(&self, c: &Camera) -> Result<Endpoint> {
        ensure!(valid_id(&c.secret));
        let mut blob = Vec::new();
        private_file(&self.root.join("secrets").join(&c.secret))?
            .take(32768)
            .read_to_end(&mut blob)?;
        ensure!(blob.len() >= 40);
        let bytes = self
            .cipher
            .decrypt(
                (&blob[..24]).into(),
                Payload {
                    msg: &blob[24..],
                    aad: c.id.as_bytes(),
                },
            )
            .map_err(|_| anyhow::anyhow!("unseal"))?;
        Ok(serde_json::from_slice(&bytes)?)
    }
    pub fn cameras(&self) -> Result<Vec<Camera>> {
        let db = self.conn();
        let mut s = db.prepare("SELECT config,secret FROM cameras ORDER BY rowid")?;
        s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .map(|row| {
                let (json, secret) = row?;
                let mut c: Camera = serde_json::from_str(&json)?;
                c.secret = secret;
                Ok(c)
            })
            .collect()
    }
    pub fn publish(&self, c: &Clip, info: media::Info, recovered: bool) -> Result<()> {
        let end = c
            .start
            .checked_add(info.duration_ms.try_into()?)
            .ok_or_else(|| anyhow::anyhow!("invalid timestamp"))?;
        // Replace the in-progress reservation and publish its index row under
        // the same lock, so another writer can never count a clip twice.
        let mut pending = self.pending.lock().unwrap();
        self.conn().execute("INSERT INTO clips(id,camera,start,end,size,recovered) VALUES(?,?,?,?,?,?) ON CONFLICT(id) DO NOTHING",params![c.id,c.camera,c.start,end,i64::try_from(info.size)?,recovered])?;
        pending.remove(&c.camera);
        Ok(())
    }
    fn recover(&self) -> Result<()> {
        for entry in fs::read_dir(&self.archive)? {
            let e = entry?;
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            let file = name.strip_suffix(".part").unwrap_or(name);
            let Some(c) = Clip::parse(file) else { continue };
            if !e.file_type()?.is_file() || self.clip(&c.id)?.is_some() {
                continue;
            }
            let known = self.conn().query_row(
                "SELECT EXISTS(SELECT 1 FROM cameras WHERE id=?)",
                [&c.camera],
                |r| r.get::<_, bool>(0),
            )?;
            if !known {
                continue;
            }
            let info = if file != name {
                media::recover(&e.path())
            } else {
                media::inspect(&e.path())
            };
            match info {
                Ok(info) => self.publish(&c, info, true)?,
                Err(_) => eprintln!("archive: unreadable fragment retained"),
            }
        }
        let db = self.conn();
        let mut list = db.prepare("SELECT id,camera,start,end,size,protected FROM clips")?;
        for clip in list.query_map([], Clip::row)? {
            let clip = clip?;
            let path = self.archive.join(clip.file()?);
            if !path.try_exists()? {
                db.execute("DELETE FROM clips WHERE id=?", [&clip.id])?;
            }
        }
        db.execute("UPDATE events SET end=max(start,coalesce((SELECT max(end) FROM clips WHERE camera=events.camera),start)) WHERE end IS NULL",[])?;
        for cam in db
            .prepare("SELECT id FROM cameras")?
            .query_map([], |r| r.get::<_, String>(0))?
        {
            let cam = cam?;
            let end: Option<i64> =
                db.query_row("SELECT max(end) FROM clips WHERE camera=?", [&cam], |r| {
                    r.get(0)
                })?;
            let last: Option<i64> = db
                .query_row("SELECT last FROM heartbeat WHERE camera=?", [&cam], |r| {
                    r.get(0)
                })
                .optional()?;
            let t = now();
            db.execute(
                "INSERT INTO events(camera,start,kind) VALUES(?,?,'restart')",
                params![cam, last.max(end).unwrap_or(t).min(t)],
            )?;
        }
        Ok(())
    }
    pub fn start_event(&self, c: &str, kind: &str, time: i64) -> Result<i64> {
        let db = self.conn();
        db.execute(
            "INSERT INTO events(camera,start,kind) VALUES(?,?,?)",
            params![c, time, kind],
        )?;
        Ok(db.last_insert_rowid())
    }
    pub fn end_event(&self, event: i64, t: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE events SET end=max(start,?) WHERE id=?",
            params![t, event],
        )?;
        Ok(())
    }
    pub fn online(&self, c: &str, t: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE events SET end=max(start,?) WHERE camera=? AND kind='restart' AND end IS NULL",
            params![t, c],
        )?;
        Ok(())
    }
    pub fn heartbeat(&self, latest: &[(String, i64)]) -> Result<()> {
        if latest.is_empty() {
            return Ok(());
        }
        let mut db = self.conn();
        let tx = db.transaction()?;
        {
            let mut upsert = tx.prepare(
                "INSERT INTO heartbeat(camera,last) VALUES(?,?)
                 ON CONFLICT(camera) DO UPDATE SET last=excluded.last
                 WHERE heartbeat.last<>excluded.last",
            )?;
            for (camera, time) in latest {
                upsert.execute(params![camera, time])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn events(&self, cam: &str, from: i64, to: i64) -> Result<Vec<Incident>> {
        let db = self.conn();
        let mut s=db.prepare("SELECT id,camera,start,end,kind,(SELECT id FROM clips c WHERE c.camera=e.camera AND c.end>e.start AND c.start<coalesce(e.end+1,?) ORDER BY c.start LIMIT 1) FROM events e WHERE camera=? AND start<? AND coalesce(end,?)>=? ORDER BY start DESC LIMIT 10000")?;
        Ok(s.query_map(params![now(), cam, to, now(), from], |r| {
            Ok(Incident {
                id: r.get(0)?,
                camera: r.get(1)?,
                start: r.get(2)?,
                end: r.get(3)?,
                kind: r.get(4)?,
                video: r.get(5)?,
            })
        })?
        .collect::<Result<_, _>>()?)
    }
    pub fn clips(&self, cam: &str, from: i64, to: i64) -> Result<Vec<Clip>> {
        let db = self.conn();
        let mut s=db.prepare("SELECT id,camera,start,end,size,protected FROM clips WHERE camera=? AND end>? AND start<? ORDER BY start LIMIT 10000")?;
        Ok(s.query_map(params![cam, from, to], Clip::row)?
            .collect::<Result<_, _>>()?)
    }
    pub fn clip(&self, id: &str) -> Result<Option<Clip>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id,camera,start,end,size,protected FROM clips WHERE id=?",
                [id],
                Clip::row,
            )
            .optional()?)
    }
    pub fn file(&self, c: &Clip) -> Result<File> {
        ensure!(self.ready());
        let f = private_file(&self.archive.join(c.file()?))?;
        ensure!(f.metadata()?.len() == c.size);
        Ok(f)
    }
    pub fn part(&self, c: &Clip) -> Result<PathBuf> {
        ensure!(self.ready());
        Ok(self.archive.join(format!("{}.part", c.file()?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    fn instance() -> (TempDir, Store, Camera) {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let db = Store::open(dir.path()).unwrap();
        let c = Camera {
            id: id(),
            secret: String::new(),
            name: "Synthetic".into(),
            mode: "continuous".into(),
            paused: false,
            zones: vec![],
            sensitivity: 80,
            local_exposure: false,
            headlight_filter: false,
            pre: 5,
            post: 5,
            priority: 5,
            days: 0,
        };
        db.save_camera(
            &c,
            &Endpoint {
                url: "rtsp://camera.invalid/stream".into(),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        (dir, db, c)
    }
    #[test]
    fn heartbeat_batch_is_atomic_and_tracks_clock_corrections() {
        let (_dir, db, camera) = instance();
        let read = || {
            db.conn()
                .query_row(
                    "SELECT last FROM heartbeat WHERE camera=?",
                    [&camera.id],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
        };
        db.heartbeat(&[(camera.id.clone(), 42)]).unwrap();
        assert!(
            db.heartbeat(&[(camera.id.clone(), 43), (id(), 43)])
                .is_err()
        );
        assert_eq!(read(), 42);
        db.heartbeat(&[(camera.id.clone(), 17)]).unwrap();
        assert_eq!(read(), 17);
    }

    #[test]
    fn exclusive_persistent_store() {
        let (dir, db, _) = instance();
        assert!(Store::open(dir.path()).is_err());
        let camera = &db.cameras().unwrap()[0];
        let bytes = fs::read(db.root.join("secrets").join(&camera.secret)).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("camera.invalid"));
        drop(db);
        let reopened = Store::open(dir.path()).unwrap();
        assert!(reopened.endpoint(camera).unwrap().url.ends_with("/stream"));
        assert!(!dir.path().join("missing").exists());
        assert!(Store::open(&dir.path().join("missing")).is_err());
        assert!(!dir.path().join("missing").exists());
        fs::rename(&reopened.archive, dir.path().join("old")).unwrap();
        symlink(dir.path().join("old"), &reopened.archive).unwrap();
        assert!(!reopened.ready());
    }
    fn camera(db: &Store, template: &Camera, quota_mb: i64) -> Camera {
        let c = Camera {
            id: id(),
            priority: 1,
            ..template.clone()
        };
        db.save_camera(&c, &Endpoint::default(), Some(quota_mb))
            .unwrap();
        c
    }

    fn recording(db: &Store, cam: &Camera, start: i64, size: usize, publish: bool) -> Clip {
        let mut clip = Clip {
            id: id(),
            camera: cam.id.clone(),
            start,
            end: start + 100,
            size: 0,
            protected: false,
        };
        let header = media::init(
            &[1, 66, 0, 10, 255, 225, 0, 2, 103, 1, 1, 0, 1, 104],
            128,
            96,
        );
        let data = media::Sample {
            key: true,
            pts: 0,
            duration: 9000,
            data: vec![1; size].into(),
        };
        let part = db.part(&clip).unwrap();
        let mut writer = media::Writer::create(&part, &header).unwrap();
        writer.append(&media::fragment(1, 0, &[data])).unwrap();
        clip.size = part.metadata().unwrap().len();
        if publish {
            db.publish(&clip, writer.finish().unwrap(), false).unwrap();
        }
        clip
    }

    fn protect(db: &Store, clip: &Clip) {
        db.conn()
            .execute("UPDATE clips SET protected=1 WHERE id=?", [&clip.id])
            .unwrap();
    }

    #[test]
    fn rotation_respects_protection_and_ignores_foreign_files() {
        let (_dir, db, c) = instance();
        let a = recording(&db, &c, now(), 16, true);
        let b = recording(&db, &c, a.start, 16, true);
        let other = db.archive.join("other.mp4");
        write_new(&other, b"untouched").unwrap();
        protect(&db, &a);
        db.conn()
            .execute("UPDATE limits SET quota=?,reserve=0", [a.size as i64])
            .unwrap();
        db.maintain().unwrap();
        assert!(db.clip(&a.id).unwrap().is_some());
        assert!(db.clip(&b.id).unwrap().is_none());
        assert!(db.reserve(&c.id, 1, 1).is_err());
        assert_eq!(fs::read(other).unwrap(), b"untouched");
    }

    #[test]
    fn camera_limit_evicts_only_its_oldest_unprotected_clip() {
        let (_dir, db, first) = instance();
        assert!(!db.root.join("index.v1.sqlite").exists());
        assert_eq!(db.camera_usage().unwrap()[&first.id], (0, 0));
        let other = camera(&db, &first, 0);
        let neighbor = recording(&db, &other, 10, 900_000, true);
        let locked = recording(&db, &first, 20, 200_000, true);
        let oldest = recording(&db, &first, 30, 400_000, true);
        let recent = recording(&db, &first, 40, 300_000, true);
        protect(&db, &locked);
        db.save_camera(&first, &Endpoint::default(), Some(1))
            .unwrap();
        db.save_camera(&first, &Endpoint::default(), None).unwrap();
        let before = locked.size + oldest.size + recent.size;
        assert_eq!(db.camera_usage().unwrap()[&first.id], (MB, before));
        // A request larger than the room left by protected clips cannot
        // succeed. Do not lose recordings to an impossible request.
        assert!(db.reserve(&first.id, 900_000, 900_000).is_err());
        assert!(db.reserve(&first.id, MB + 1, MB + 1).is_err());
        assert_eq!(db.usage().unwrap().2, before + neighbor.size);
        db.reserve(&first.id, 200_000, 200_000).unwrap();
        assert!(db.clip(&oldest.id).unwrap().is_none());
        assert!(db.file(&neighbor).is_ok());
        assert!(db.file(&locked).is_ok());
        assert!(db.file(&recent).is_ok());
        assert_eq!(
            db.camera_usage().unwrap()[&first.id].1,
            locked.size + recent.size
        );
        db.committed(&first.id);
        assert_eq!(
            db.camera_usage().unwrap()[&first.id].1,
            locked.size + recent.size + 200_000
        );
        db.release(&first.id);
        db.save_camera(&first, &Endpoint::default(), Some(0))
            .unwrap();
        db.reserve(&first.id, 2 * MB, 2 * MB).unwrap();
        assert_eq!(db.camera_usage().unwrap()[&first.id].0, 0);
        assert!(db.file(&recent).is_ok());
    }

    #[test]
    fn recovered_clips_are_accounted_once_and_paused_cameras_rotate() {
        let (dir, db, c) = instance();
        let a = recording(&db, &c, 12, 550_000, true);
        let b = recording(&db, &c, 13, 560_000, false);
        db.save_camera(&c, &Endpoint::default(), Some(1)).unwrap();
        drop(db);
        for _ in 0..2 {
            let reopened = Store::open(dir.path()).unwrap();
            assert_eq!(
                reopened.camera_usage().unwrap()[&c.id],
                (MB, a.size + b.size)
            );
            assert!(reopened.file(&b).is_ok());
            assert!(!reopened.part(&b).unwrap().exists());
        }
        let reopened = Store::open(dir.path()).unwrap();
        reopened.maintain().unwrap();
        assert!(reopened.clip(&a.id).unwrap().is_none());
        assert_eq!(reopened.usage().unwrap().2, b.size);
        assert!(reopened.file(&b).is_ok());
    }

    #[test]
    fn camera_rotation_leaves_links_and_same_size_substitutions_alone() {
        let (_dir, db, c) = instance();
        let a = recording(&db, &c, 1, 350_000, true);
        let b = recording(&db, &c, 2, 350_000, true);
        let d = recording(&db, &c, 3, 350_000, true);
        let file = |clip: &Clip| db.archive.join(clip.file().unwrap());
        let target = db.archive.join("external");
        fs::rename(file(&a), &target).unwrap();
        symlink(&target, file(&a)).unwrap();
        fs::hard_link(file(&b), db.archive.join("copy")).unwrap();
        let foreign = vec![6; d.size as usize];
        fs::write(file(&d), &foreign).unwrap();
        db.save_camera(&c, &Endpoint::default(), Some(1)).unwrap();
        db.maintain_camera(&c.id).unwrap();
        assert!(db.reserve(&c.id, 1, 1).is_err());
        assert!(file(&a).is_symlink());
        assert!(target.exists());
        assert_eq!(file(&b).metadata().unwrap().nlink(), 2);
        assert_eq!(fs::read(file(&d)).unwrap(), foreign);
    }

    #[test]
    fn protected_overage_does_not_block_another_camera_or_consume_its_quota() {
        let (_dir, db, c) = instance();
        let other = camera(&db, &c, 2);
        let a = recording(&db, &c, 10, 1_100_000, true);
        protect(&db, &a);
        db.save_camera(&c, &Endpoint::default(), Some(1)).unwrap();
        db.maintain().unwrap();
        assert!(db.reserve(&c.id, 100, 100).is_err());
        db.reserve(&other.id, 5000, 5000).unwrap();
        db.committed(&other.id);
        db.conn()
            .execute(
                "UPDATE limits SET quota=?,reserve=0",
                [(a.size + 5000) as i64],
            )
            .unwrap();
        assert!(db.reserve(&other.id, 5001, 1).is_err());
        assert_eq!(db.usage().unwrap().2, a.size + 5000);
        db.release(&other.id);
        assert_eq!(db.usage().unwrap().2, a.size);
        assert!(db.file(&a).is_ok());
    }
}
