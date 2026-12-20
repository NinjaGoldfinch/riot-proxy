//! What the database takes on disk and what the disk has left (DSK-01,
//! ADR-135): the file and WAL sizes, SQLite's page geometry, the free list,
//! and the free space of the file system the data directory is on. Sampled
//! with the metrics history and shown on `GET /v1/admin/stats`, so growth and
//! the space a maintenance step frees are both visible.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;

use super::{Db, DbError};

/// One reading. Byte counts are from the file system; pages from SQLite.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    /// The main database file.
    pub db_bytes: u64,
    /// `riot-proxy.db-wal`; 0 when there is none (checkpointed and truncated).
    pub wal_bytes: u64,
    pub page_size: u64,
    pub page_count: u64,
    /// Pages freed by deletes and not yet reused. They stay in the file until
    /// a `VACUUM` (design/07 §Reclaiming space).
    pub freelist_pages: u64,
    /// Bytes an unprivileged writer can still put on the data directory's file system.
    pub disk_free_bytes: u64,
    pub disk_total_bytes: u64,
}

impl Usage {
    /// What the free list holds, in bytes.
    pub fn freelist_bytes(&self) -> u64 {
        self.freelist_pages.saturating_mul(self.page_size)
    }
}

/// Take a reading: the pragmas on a reader connection, then the files and the
/// file system. A missing WAL reads 0.
pub async fn usage(db: &Db) -> Result<Usage, DbError> {
    let (page_size, page_count, freelist_pages) = db
        .read(|c| {
            let read = |pragma: &str| c.query_row(&format!("PRAGMA {pragma}"), [], |r| r.get::<_, i64>(0));
            Ok::<_, DbError>((
                read("page_size")?.max(0) as u64,
                read("page_count")?.max(0) as u64,
                read("freelist_count")?.max(0) as u64,
            ))
        })
        .await?;
    let path = db.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let (disk_free_bytes, disk_total_bytes) = disk_space(&dir_of(&path))?;
        Ok(Usage {
            db_bytes: file_bytes(&path),
            wal_bytes: file_bytes(&wal_path(&path)),
            page_size,
            page_count,
            freelist_pages,
            disk_free_bytes,
            disk_total_bytes,
        })
    })
    .await?
}

/// Set the gauges from a reading (`docs/design/metrics.md`).
pub fn record(u: &Usage) {
    use crate::metrics::{DATA_DIR_FREE_BYTES, SQLITE_DB_BYTES, SQLITE_FREELIST_BYTES, SQLITE_WAL_BYTES};
    metrics::gauge!(SQLITE_DB_BYTES).set(u.db_bytes as f64);
    metrics::gauge!(SQLITE_WAL_BYTES).set(u.wal_bytes as f64);
    metrics::gauge!(SQLITE_FREELIST_BYTES).set(u.freelist_bytes() as f64);
    metrics::gauge!(DATA_DIR_FREE_BYTES).set(u.disk_free_bytes as f64);
}

/// `riot-proxy.db` → `riot-proxy.db-wal`, SQLite's own naming.
pub fn wal_path(db: &Path) -> std::path::PathBuf {
    let mut s = db.as_os_str().to_os_string();
    s.push("-wal");
    s.into()
}

pub fn dir_of(db: &Path) -> std::path::PathBuf {
    match db.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => Path::new(".").to_path_buf(),
    }
}

/// A file's size, or 0 when it does not exist.
pub fn file_bytes(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// `(free, total)` bytes of the file system holding `dir`, as an unprivileged
/// writer sees them (`statvfs`'s `f_bavail`, what `df` calls "Avail").
pub fn disk_space(dir: &Path) -> Result<(u64, u64), DbError> {
    use std::os::unix::ffi::OsStrExt;
    let c_dir = std::ffi::CString::new(dir.as_os_str().as_bytes()).map_err(|_| DbError::Stat {
        path: dir.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "path holds a NUL byte"),
    })?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_dir` is a valid NUL-terminated string and `st` is a writable
    // `statvfs` the call fills; nothing is aliased.
    let rc = unsafe { libc::statvfs(c_dir.as_ptr(), &raw mut st) };
    if rc != 0 {
        return Err(DbError::Stat {
            path: dir.to_path_buf(),
            source: std::io::Error::last_os_error(),
        });
    }
    #[allow(clippy::unnecessary_cast)] // the field types differ by platform
    let frsize = st.f_frsize as u64;
    #[allow(clippy::unnecessary_cast)]
    let (avail, blocks) = (st.f_bavail as u64, st.f_blocks as u64);
    Ok((avail.saturating_mul(frsize), blocks.saturating_mul(frsize)))
}

/// Free bytes on `dir`'s file system; what the backup guard asks (DSK-02).
pub fn free_bytes(dir: &Path) -> Result<u64, DbError> {
    disk_space(dir).map(|(free, _)| free)
}

/// How far above `DISK_MIN_FREE_MB` free space must climb before bulk
/// archiving resumes (DSK-10, ADR-226): 2 GiB, so a reading that hovers
/// around the threshold does not flap.
pub const RESUME_MARGIN: u64 = 2 * 1024 * 1024 * 1024;

/// A change of the guard's state, as `observe` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    /// Free space fell under the threshold; bulk work is now paused.
    Paused,
    /// Free space rose above threshold + `RESUME_MARGIN`; bulk work resumes.
    Resumed,
}

#[derive(Debug)]
struct GuardInner {
    min_free: u64,
    resume_above: u64,
    low: AtomicBool,
}

/// Whether free space on the data directory is low enough that the scheduler
/// should not claim bulk work (DSK-10, ADR-226). In memory only: seeded at boot
/// and fed by the slow stats sample. Cheap to clone and share.
#[derive(Debug, Clone)]
pub struct DiskGuard(Arc<GuardInner>);

impl DiskGuard {
    /// `min_free_mb` is `DISK_MIN_FREE_MB`; 0 turns the guard off.
    pub fn new(min_free_mb: u32) -> Self {
        let min_free = u64::from(min_free_mb) * 1024 * 1024;
        Self(Arc::new(GuardInner {
            min_free,
            resume_above: min_free.saturating_add(RESUME_MARGIN),
            low: AtomicBool::new(false),
        }))
    }

    /// A guard that never pauses.
    pub fn off() -> Self {
        Self::new(0)
    }

    pub fn is_low(&self) -> bool {
        self.0.low.load(Ordering::Acquire)
    }

    /// Feed one free-space reading. Logs once per transition: a warning on
    /// entering, an info line on leaving. Between the threshold and the
    /// resume level nothing changes.
    pub fn observe(&self, free_bytes: u64) -> Option<Transition> {
        let g = &*self.0;
        if g.min_free == 0 {
            return None;
        }
        if free_bytes < g.min_free {
            if g.low
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                tracing::warn!(
                    free_bytes,
                    threshold_bytes = g.min_free,
                    resume_above_bytes = g.resume_above,
                    "disk low: bulk archiving paused"
                );
                return Some(Transition::Paused);
            }
        } else if free_bytes > g.resume_above
            && g.low
                .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            tracing::info!(
                free_bytes,
                threshold_bytes = g.min_free,
                resume_above_bytes = g.resume_above,
                "disk free again: bulk archiving resumed"
            );
            return Some(Transition::Resumed);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("riot-proxy.db"), 1).expect("open");
        (dir, db)
    }

    #[tokio::test]
    async fn a_fresh_database_has_design_04s_page_size_and_a_file_of_whole_pages() {
        let (dir, db) = open();
        // Until a checkpoint the migrations' pages sit in the WAL, not the file.
        db.write(|c| {
            c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
            Ok::<_, DbError>(())
        })
        .await
        .expect("checkpoint");
        let u = usage(&db).await.expect("usage");
        assert_eq!(u.page_size, 4096);
        assert!(u.page_count > 0, "{u:?}");
        // A migration that drops a table (V0019's `match_tiers`) leaves its
        // pages on the free list; they are never the whole file.
        assert!(u.freelist_pages < u.page_count, "{u:?}");
        assert_eq!(u.db_bytes, u.page_count * u.page_size, "{u:?}");
        assert_eq!(u.wal_bytes, 0, "{u:?}");
        assert!(u.disk_total_bytes >= u.disk_free_bytes, "{u:?}");
        assert!(u.disk_free_bytes > 0, "{u:?}");
        assert_eq!(wal_path(db.path()), dir.path().join("riot-proxy.db-wal"));
    }

    #[tokio::test]
    async fn deleted_rows_show_up_as_free_pages_and_the_wal_empties_on_checkpoint() {
        let (_dir, db) = open();
        db.write(|c| {
            c.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, body BLOB)")?;
            let mut stmt = c.prepare("INSERT INTO t (body) VALUES (zeroblob(4000))")?;
            for _ in 0..200 {
                stmt.execute([])?;
            }
            Ok::<_, DbError>(())
        })
        .await
        .expect("fill");
        let filled = usage(&db).await.expect("usage");
        assert!(filled.wal_bytes > 0, "{filled:?}");
        assert_eq!(filled.freelist_pages, 0, "{filled:?}");

        db.write(|c| {
            c.execute("DELETE FROM t", [])?;
            c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
            Ok::<_, DbError>(())
        })
        .await
        .expect("delete");
        let emptied = usage(&db).await.expect("usage");
        assert!(emptied.freelist_pages >= 200, "{emptied:?}");
        assert_eq!(emptied.freelist_bytes(), emptied.freelist_pages * 4096);
        assert_eq!(emptied.wal_bytes, 0, "{emptied:?}");
        // The file does not shrink: the pages wait on the free list.
        assert_eq!(emptied.page_count, filled.page_count, "{emptied:?} vs {filled:?}");
    }

    #[test]
    fn a_missing_file_reads_zero_and_a_missing_directory_is_an_error() {
        assert_eq!(file_bytes(Path::new("/nonexistent/riot-proxy.db")), 0);
        assert!(matches!(
            disk_space(Path::new("/nonexistent/dir")),
            Err(DbError::Stat { .. })
        ));
        assert!(free_bytes(Path::new(".")).expect("cwd") > 0);
    }

    #[derive(Clone, Default)]
    struct Buf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn logged(f: impl FnOnce()) -> String {
        let buf = Buf::default();
        let writer = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let bytes = buf.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn the_guard_has_hysteresis_and_logs_once_per_transition() {
        let g = DiskGuard::new(10_240); // 10 GiB, resumes above 12 GiB
        let (high, mid, low) = (20 * GIB, 11 * GIB, GIB);
        let log = logged(|| {
            for free in [high, low, low, low, mid, mid, high, high, low] {
                g.observe(free);
            }
        });
        assert!(g.is_low());
        let warns: Vec<_> = log.lines().filter(|l| l.contains("WARN")).collect();
        let infos: Vec<_> = log.lines().filter(|l| l.contains("INFO")).collect();
        assert_eq!(warns.len(), 2, "{log}");
        assert_eq!(infos.len(), 1, "{log}");
        for l in warns.iter().chain(infos.iter()) {
            assert!(
                l.contains("free_bytes=") && l.contains("threshold_bytes=10737418240"),
                "{l}"
            );
        }
        assert!(warns[0].contains("free_bytes=1073741824"), "{log}");
    }

    #[test]
    fn the_guard_changes_only_outside_the_band() {
        let g = DiskGuard::new(10_240);
        assert_eq!(g.observe(10 * GIB), None, "exactly the threshold is not low");
        assert!(!g.is_low());
        assert_eq!(g.observe(10 * GIB - 1), Some(Transition::Paused));
        assert_eq!(g.observe(12 * GIB), None, "exactly threshold + margin stays low");
        assert!(g.is_low());
        assert_eq!(g.observe(12 * GIB + 1), Some(Transition::Resumed));
        assert!(!g.is_low());
        assert_eq!(g.observe(11 * GIB), None, "the band does not pause from above");
        assert!(!g.is_low());
    }

    #[test]
    fn an_off_guard_never_pauses_and_never_logs() {
        for g in [DiskGuard::off(), DiskGuard::new(0)] {
            let log = logged(|| {
                assert_eq!(g.observe(0), None);
                assert_eq!(g.observe(u64::MAX), None);
            });
            assert!(!g.is_low());
            assert!(log.is_empty(), "{log}");
        }
    }
}
