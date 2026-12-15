//! Rotation is serialized across writers. Always lock pending before SQLite.
//! A camera limit is an upper bound, not a reservation of the shared pool.
use super::{Clip, Connection, MetadataExt, Result, Store, ensure, media, now, params};
use rustix::fs::{AtFlags, statat, unlinkat};
use std::{collections::HashMap, sync::atomic::Ordering};

#[derive(Clone, Copy)]
pub(super) struct Pending {
    total: u64,
    writing: u64,
}

impl Pending {
    fn written(self) -> u64 {
        self.total - self.writing
    }
}

fn bytes(row: &rusqlite::Row, index: usize) -> rusqlite::Result<u64> {
    let n: i64 = row.get(index)?;
    n.try_into()
        .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, n))
}

fn totals(db: &Connection) -> Result<(u64, u64, u64)> {
    Ok(db.query_row(
        "SELECT quota,reserve,(SELECT coalesce(sum(used),0) FROM cameras) FROM limits",
        [],
        |r| Ok((bytes(r, 0)?, bytes(r, 1)?, bytes(r, 2)?)),
    )?)
}

impl Store {
    pub fn set_camera_quota(&self, cam: &str, quota_mb: i64) -> Result<()> {
        ensure!((0..=1_000_000_000).contains(&quota_mb));
        ensure!(
            self.conn().execute(
                "UPDATE cameras SET quota=? WHERE id=?",
                params![quota_mb * super::MB as i64, cam],
            )? == 1
        );
        Ok(())
    }

    pub fn camera_usage(&self) -> Result<HashMap<String, (u64, u64)>> {
        let pending = self.pending.lock().unwrap();
        let db = self.conn();
        let mut stmt = db.prepare("SELECT id,quota,used FROM cameras")?;
        Ok(stmt
            .query_map([], |r| {
                let id: String = r.get(0)?;
                let used = bytes(r, 2)?;
                let written = pending.get(&id).map_or(0, |p| p.written());
                Ok((id, (bytes(r, 1)?, used + written)))
            })?
            .collect::<Result<_, _>>()?)
    }

    pub fn usage(&self) -> Result<(u64, u64, u64)> {
        let pending = self.pending.lock().unwrap();
        let (quota, reserve, used) = totals(&self.conn())?;
        Ok((
            quota,
            reserve,
            used + pending.values().map(|p| p.written()).sum::<u64>(),
        ))
    }

    /// Check the local cap first. If protected clips or an oversized segment
    /// make the write impossible, do not evict other cameras to try to fit it.
    pub fn reserve(&self, cam: &str, total: u64, additional: u64) -> Result<u64> {
        let mut pending = self.pending.lock().unwrap();
        let db = self.conn();
        ensure!(additional <= total);
        let (quota, reserve, _) = totals(&db)?;
        let mut all = total;
        let mut writing = additional;
        for (_, p) in pending.iter().filter(|(id, _)| id.as_str() != cam) {
            all = all.saturating_add(p.total);
            writing = writing.saturating_add(p.writing);
        }
        ensure!(all <= quota);
        let cap = self.prune_camera(&db, cam, total)?;
        let (_, _, used) = totals(&db)?;
        let free = self.free()?;
        if used > quota - all || free < reserve.saturating_add(writing) {
            self.prune_global(&db, all, writing)?;
        }
        pending.insert(
            cam.to_owned(),
            Pending {
                total,
                writing: additional,
            },
        );
        Ok(if cap == 0 { quota } else { cap.min(quota) })
    }

    pub fn committed(&self, cam: &str) {
        if let Some(p) = self.pending.lock().unwrap().get_mut(cam) {
            p.writing = 0;
        }
    }

    pub fn release(&self, cam: &str) {
        self.pending.lock().unwrap().remove(cam);
    }

    pub fn maintain_camera(&self, cam: &str) -> Result<()> {
        let _pending = self.pending.lock().unwrap();
        self.prune_camera(&self.conn(), cam, 0)?;
        Ok(())
    }

    pub fn maintain(&self) -> Result<()> {
        let over = {
            let db = self.conn();
            db.prepare("SELECT id FROM cameras WHERE quota>0 AND used>quota")?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        for cam in over {
            self.maintain_camera(&cam)?;
        }
        let pending = self.pending.lock().unwrap();
        self.prune_global(
            &self.conn(),
            pending.values().map(|p| p.total).sum(),
            pending.values().map(|p| p.writing).sum(),
        )
    }

    fn prune_camera(&self, db: &Connection, cam: &str, requested: u64) -> Result<u64> {
        let (cap, used): (u64, u64) =
            db.query_row("SELECT quota,used FROM cameras WHERE id=?", [cam], |r| {
                Ok((bytes(r, 0)?, bytes(r, 1)?))
            })?;
        if cap == 0 {
            return Ok(0);
        }
        ensure!(requested <= cap);
        let mut need = used.saturating_sub(cap - requested);
        if need == 0 {
            return Ok(cap);
        }
        if requested > 0 {
            let protected: u64 = db.query_row(
                "SELECT coalesce(sum(size),0) FROM clips WHERE camera=? AND protected=1",
                [cam],
                |r| bytes(r, 0),
            )?;
            ensure!(protected <= cap - requested);
        }
        // Keep each pass bounded even when a large archive's limit is reduced.
        let items = db
            .prepare(
                "SELECT id,camera,start,end,size,protected FROM clips
                WHERE camera=? AND protected=0 ORDER BY start,end LIMIT 512",
            )?
            .query_map([cam], Clip::row)?
            .collect::<Result<Vec<_>, _>>()?;
        for clip in items {
            if need == 0 {
                break;
            }
            if self.remove_owned(db, &clip)? {
                need = need.saturating_sub(clip.size);
            }
        }
        // A protected archive can legitimately remain over its new quota.
        // Only a writer for that camera has to wait for capacity.
        ensure!(requested == 0 || need == 0);
        Ok(cap)
    }

    fn prune_global(&self, db: &Connection, total: u64, additional: u64) -> Result<()> {
        let (quota, reserve, used) = totals(db)?;
        let required = reserve.saturating_add(additional);
        let mut need = used
            .saturating_add(total)
            .saturating_sub(quota)
            .max(required.saturating_sub(self.free()?));
        if need == 0 && !self.clock_ok.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut stmt = db.prepare(
            "SELECT c.id,c.camera,c.start,c.end,c.size,c.protected,
                    (? AND a.days>0 AND c.end<?-a.days*86400000) AS expired
                FROM clips c JOIN cameras a ON a.id=c.camera
                WHERE c.protected=0 ORDER BY expired DESC,a.priority ASC,c.end ASC LIMIT 512",
        )?;
        let items = stmt
            .query_map(params![self.clock_ok.load(Ordering::Relaxed), now()], |r| {
                Ok((Clip::row(r)?, r.get::<_, bool>(6)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (c, expired) in items {
            if need == 0 && !expired {
                break;
            }
            if self.remove_owned(db, &c)? {
                need = need.saturating_sub(c.size);
            }
        }
        ensure!(totals(db)?.2.saturating_add(total) <= quota && self.free()? >= required);
        Ok(())
    }

    fn remove_owned(&self, db: &Connection, c: &Clip) -> Result<bool> {
        // The DB guard prevents a concurrent protect request during removal.
        // Require a private regular file, matching size, and a valid OpenNVR
        // header. Unindexed names are never considered, even if they look valid.
        let Ok(mut file) = self.file(c) else {
            return Ok(false);
        };
        if media::verify_header(&mut file).is_err() {
            return Ok(false);
        }
        let name = c.file()?;
        let held = file.metadata()?;
        let entry = statat(&self.dir, &name, AtFlags::SYMLINK_NOFOLLOW)?;
        ensure!(
            held.nlink() == 1
                && held.ino() == entry.st_ino
                && held.dev() == self.dir.metadata()?.dev()
        );
        unlinkat(&self.dir, &name, AtFlags::empty())?;
        self.dir.sync_all()?;
        db.execute("DELETE FROM clips WHERE id=? AND protected=0", [&c.id])?;
        Ok(true)
    }
}
