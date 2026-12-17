//! SQLite access: one writer thread fed by a channel of closures, plus a pool of
//! read-only connections used through `spawn_blocking` (docs/design/04 §SQLite
//! configuration). Async code never touches a `Connection` directly.

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use rusqlite::{Connection, OpenFlags};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

use crate::archive::objects::Objects;

pub mod behind;
pub mod disk;
pub mod store;
mod writer;

pub use writer::WriterStatus;
use writer::{JobWrites, Stamps, WriteJob};

tokio::task_local! {
    /// Set while a job's handler runs ([`job_writes`]).
    static JOB_WRITES: ();
}

/// Run `fut` as a job (the scheduler wraps each handler in this, and each
/// worker's claim: AVL-10): every [`Db::write`] it makes on its own task is
/// a *job write*, which [`Db::interrupt`] cancels at shutdown (AVL-04,
/// ADR-211). Writes from a task it spawns are not, nor are the request
/// path's. The exception is an archive write at the write-behind's bound
/// (AVL-11): the job polls it on its own task, so it is a job write, dropped
/// at shutdown like the rest and outside [`Db::flush_detached`]; the job
/// runs again after `recover` (ADR-210).
pub async fn job_writes<F: std::future::Future>(fut: F) -> F::Output {
    JOB_WRITES.scope((), fut).await
}

/// What [`Db::interrupt_job_writes`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobWriteStop {
    /// No job write was running.
    Idle,
    /// A job write was running and has returned, interrupted.
    Interrupted,
    /// A job write still runs after the wait: its closure went on past the
    /// interrupted statement, or one step of it does not check for an interrupt.
    StillRunning,
}

mod embedded {
    refinery::embed_migrations!("src/db/migrations");
}

/// Pragmas every connection gets (design 04). `journal_mode` and
/// `wal_autocheckpoint` are database-wide and set by the writer only.
/// `journal_size_limit` (DSK-08) is a per-connection pager setting, not a
/// database-wide one, and only the writer sets it: it is the connection that
/// commits frames and resets the WAL, and the one every checkpoint, the
/// maintenance TRUNCATE included, runs on. The readers and the `VACUUM INTO`
/// connection are read-only, so they never commit or reset and their value
/// would never be consulted.
const CONNECTION_PRAGMAS: &[(&str, &str)] = &[
    ("busy_timeout", "5000"),
    ("foreign_keys", "ON"),
    ("cache_size", "-65536"),
    ("mmap_size", "268435456"),
    ("temp_store", "MEMORY"),
];
const WRITER_PRAGMAS: &[(&str, &str)] = &[
    ("journal_mode", "WAL"),
    ("synchronous", "NORMAL"),
    ("wal_autocheckpoint", "1000"),
];

/// The default `WAL_SIZE_LIMIT_MB` (256) in bytes.
pub const DEFAULT_WAL_SIZE_LIMIT: u64 = 256 * 1024 * 1024;

/// The writer's `busy_timeout` (design 04), also what it is restored to.
pub const WRITER_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// How [`Db::open_with`] sets the database up.
#[derive(Debug, Clone, Copy)]
pub struct DbOptions {
    /// `PRAGMA journal_size_limit` on the writer, in bytes; `None` is no limit.
    pub wal_size_limit: Option<u64>,
}

impl Default for DbOptions {
    fn default() -> Self {
        Self {
            wal_size_limit: Some(DEFAULT_WAL_SIZE_LIMIT),
        }
    }
}

/// Queued writes before `write()` callers start waiting for the writer.
const WRITE_QUEUE: usize = 1024;

/// How often [`Db::interrupt_job_writes`] repeats the interrupt.
const INTERRUPT_EVERY: std::time::Duration = std::time::Duration::from_millis(20);

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("migration failed: {0}")]
    Migration(#[from] refinery::Error),
    #[error("could not create {path}: {source}")]
    CreateDir { path: PathBuf, source: std::io::Error },
    #[error("could not stat {path}: {source}")]
    Stat { path: PathBuf, source: std::io::Error },
    #[error("the SQLite writer thread has stopped or the write panicked")]
    WriterGone,
    #[error("a SQLite read closure panicked")]
    ReaderPanicked,
    #[error("no SQLite reader connection available")]
    PoolEmpty,
    #[error("a SQLite reader task failed: {0}")]
    ReaderJoin(#[from] tokio::task::JoinError),
    #[error("could not start the SQLite writer thread: {0}")]
    Spawn(std::io::Error),
    /// The `postgres` feature's store is a stub (ADR-062).
    #[cfg(feature = "postgres")]
    #[error("the Postgres store is not implemented yet")]
    PostgresUnimplemented,
}

/// Cheap to clone; every clone shares the writer and the reader pool. The writer
/// thread exits once the last clone is dropped and its queue has drained.
#[derive(Clone)]
pub struct Db {
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    writer: mpsc::Sender<WriteJob>,
    /// Idle read connections. A permit from `permits` entitles its holder to one.
    readers: Mutex<Vec<Connection>>,
    permits: Arc<Semaphore>,
    reader_count: usize,
    /// The bucket this database's offloaded bodies are in (OBJ-02). Set once,
    /// at boot; unset, an offloaded body reads as missing.
    objects: OnceLock<Objects>,
    /// Calls to [`Db::read`] since open: what a cached analytics hit must not
    /// add to (PERF-03).
    reads: AtomicU64,
    /// What the writer thread is doing (WR-02).
    stamps: Arc<Stamps>,
    /// Job writes and the shutdown interrupt (AVL-04).
    jobs: Arc<JobWrites>,
    /// Writes run behind the request that fetched their data (AVL-02).
    detached: behind::Detached,
}

impl Inner {
    fn idle_readers(&self) -> std::sync::MutexGuard<'_, Vec<Connection>> {
        self.readers.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A reader connection on loan with the permit that pays for it. Dropping the loan
/// puts the connection back and only then releases the permit, wherever that
/// happens: at the end of the blocking closure, or with the closure if it never
/// runs. So a cancelled [`Db::read`] cannot leave a permit without a connection
/// (INC-01, ADR-113).
struct ReaderLoan {
    inner: Arc<Inner>,
    conn: Option<Connection>,
    _permit: OwnedSemaphorePermit,
}

impl Drop for ReaderLoan {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            let mut idle = self.inner.idle_readers();
            idle.push(conn);
            set_readers_free(idle.len());
        }
        // `_permit` is released after this, once the connection is back.
    }
}

/// Room for one detached write, taken from the bound ([`Db::reserve_behind`]);
/// dropping it gives the room back.
pub struct Reserved {
    inner: Arc<Inner>,
    bytes: usize,
}

impl Drop for Reserved {
    fn drop(&mut self) {
        self.inner.detached.release(self.bytes);
    }
}

impl std::fmt::Debug for Reserved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reserved").field("bytes", &self.bytes).finish()
    }
}

impl Reserved {
    /// Run `work` on its own task in this room; the room is given back when
    /// the task ends or is dropped. `what` names it in the logs.
    pub fn spawn<Fut>(self, what: &'static str, work: Fut)
    where
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            work.await;
            let took = started.elapsed();
            if took >= behind::SLOW {
                tracing::warn!(
                    what,
                    waited_ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
                    "detached SQLite write waited for the writer"
                );
            }
            // Released here, or when the task is dropped part-way.
            drop(self);
        });
    }
}

fn set_readers_free(free: usize) {
    metrics::gauge!(crate::metrics::SQLITE_READERS_FREE).set(free as f64);
}

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Db")
            .field("path", &self.inner.path)
            .finish_non_exhaustive()
    }
}

impl Db {
    /// Open (creating if needed) the database at `path`, apply pragmas, run the
    /// embedded migrations, start the writer thread and open `readers` read-only
    /// connections. Blocking — call from `spawn_blocking` or before the runtime starts,
    /// or use [`Db::open_async`].
    pub fn open(path: &Path, readers: usize) -> Result<Self, DbError> {
        Self::open_with(path, readers, DbOptions::default())
    }

    /// [`Db::open`] with `options`.
    pub fn open_with(path: &Path, readers: usize, options: DbOptions) -> Result<Self, DbError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|source| DbError::CreateDir {
                path: parent.to_path_buf(),
                source,
            })?;
        }

        let mut writer = Connection::open(path)?;
        apply_pragmas(&writer, WRITER_PRAGMAS)?;
        apply_pragmas(&writer, CONNECTION_PRAGMAS)?;
        set_journal_size_limit(&writer, options.wal_size_limit)?;
        migrate(&mut writer)?;
        optimize(&writer)?;
        let stamps = Arc::new(Stamps::new());
        writer::install_progress(&writer, &stamps)?;
        let jobs = Arc::new(JobWrites::new(writer.get_interrupt_handle()));

        let readers = readers.max(1);
        let pool = (0..readers)
            .map(|_| open_reader(path))
            .collect::<Result<Vec<_>, _>>()?;

        let (tx, rx) = mpsc::channel(WRITE_QUEUE);
        let writer_stamps = Arc::clone(&stamps);
        let writer_jobs = Arc::clone(&jobs);
        // The thread records its CPU clock first, so it is there before any job.
        let (registered, wait_registered) = std::sync::mpsc::sync_channel::<()>(1);
        std::thread::Builder::new()
            .name("sqlite-writer".into())
            .spawn(move || {
                writer::register_thread(&writer_stamps);
                let _ = registered.send(());
                writer_loop(writer, rx, &writer_stamps, &writer_jobs);
            })
            .map_err(DbError::Spawn)?;
        let _ = wait_registered.recv();

        set_readers_free(readers);
        Ok(Self {
            inner: Arc::new(Inner {
                path: path.to_path_buf(),
                writer: tx,
                readers: Mutex::new(pool),
                permits: Arc::new(Semaphore::new(readers)),
                reader_count: readers,
                objects: OnceLock::new(),
                reads: AtomicU64::new(0),
                stamps,
                jobs,
                detached: behind::Detached::new(),
            }),
        })
    }

    /// [`Db::open`] on the blocking pool.
    pub async fn open_async(path: PathBuf, readers: usize) -> Result<Self, DbError> {
        tokio::task::spawn_blocking(move || Self::open(&path, readers)).await?
    }

    /// [`Db::open_with`] on the blocking pool.
    pub async fn open_async_with(path: PathBuf, readers: usize, options: DbOptions) -> Result<Self, DbError> {
        tokio::task::spawn_blocking(move || Self::open_with(&path, readers, options)).await?
    }

    /// Give this database the bucket its offloaded bodies live in (design/12).
    /// Only the first call takes effect; later ones return `false`.
    pub fn attach_objects(&self, objects: Objects) -> bool {
        self.inner.objects.set(objects).is_ok()
    }

    /// The bucket set by [`Db::attach_objects`], if any.
    pub fn objects(&self) -> Option<&Objects> {
        self.inner.objects.get()
    }

    /// Reader count used by `serve`: one per core (design 04).
    pub fn default_readers() -> usize {
        std::thread::available_parallelism().map_or(4, |n| n.get())
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Read connections in the pool, idle or not.
    pub fn readers(&self) -> usize {
        self.inner.reader_count
    }

    /// Calls to [`Db::read`] since the database was opened.
    pub fn reads(&self) -> u64 {
        self.inner.reads.load(Ordering::Relaxed)
    }

    /// Read connections idle right now (`/readyz`, `sqlite_readers_free`).
    pub fn readers_free(&self) -> usize {
        self.inner.idle_readers().len()
    }

    /// What the writer thread is doing now: read from atomics, never queued behind
    /// it (`/readyz`, WR-02).
    pub fn writer_status(&self) -> WriterStatus {
        self.inner.stamps.status(self.write_queued())
    }

    /// Writes waiting behind the running one.
    fn write_queued(&self) -> usize {
        WRITE_QUEUE.saturating_sub(self.inner.writer.capacity())
    }

    /// Test hook: how long a busy writer may go without progress before `/readyz`
    /// counts it as stalled. `None` until set; `/readyz` then uses its default.
    #[doc(hidden)]
    pub fn set_writer_stall(&self, stall: std::time::Duration) {
        self.inner.stamps.set_stall(stall);
    }

    #[doc(hidden)]
    pub fn writer_stall(&self) -> Option<std::time::Duration> {
        self.inner.stamps.stall()
    }

    /// CPU time the writer thread has used (Linux; `None` elsewhere). Two readings
    /// apart tell a write that computes without SQLite stamping progress, such as a
    /// large sort, from one that waits (WR-02).
    pub fn writer_cpu_time(&self) -> Option<std::time::Duration> {
        self.inner.stamps.cpu_time()
    }

    /// Run `f` on the writer thread. Writes are serialised by construction, so
    /// they never see `SQLITE_BUSY` from each other. A panic inside `f` is
    /// contained: this call returns [`DbError::WriterGone`] and the writer lives on.
    pub async fn write<T, E, F>(&self, f: F) -> Result<T, E>
    where
        F: FnOnce(&mut Connection) -> Result<T, E> + Send + 'static,
        T: Send + 'static,
        E: From<DbError> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        self.submit(
            Box::new(move |conn| {
                let _ = tx.send(f(conn));
            }),
            rx,
        )
        .await
    }

    /// [`Db::write`] for a write only its caller can use (a job claim: the
    /// claimed row is of use to the worker that asked, and to nobody once
    /// that worker is gone). When the caller has gone before the write's
    /// turn comes, `f` does not run. When it goes while `f` runs, so that
    /// the result reaches nobody, `undo` runs with that result on the same
    /// connection before the next write. A caller that goes after the result
    /// was handed over is not seen (AVL-10, ADR-211 as amended).
    pub async fn write_for_caller<T, E, F, U>(&self, f: F, undo: U) -> Result<T, E>
    where
        F: FnOnce(&mut Connection) -> Result<T, E> + Send + 'static,
        U: FnOnce(&mut Connection, Result<T, E>) + Send + 'static,
        T: Send + 'static,
        E: From<DbError> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        self.submit(
            Box::new(move |conn| {
                if tx.is_closed() {
                    return;
                }
                if let Err(unsent) = tx.send(f(conn)) {
                    undo(conn, unsent);
                }
            }),
            rx,
        )
        .await
    }

    /// Queue `run` for the writer thread and wait for the answer it sends.
    async fn submit<T, E>(&self, run: writer::WriteFn, rx: oneshot::Receiver<Result<T, E>>) -> Result<T, E>
    where
        E: From<DbError>,
    {
        let job_epoch = JOB_WRITES
            .try_with(|()| ())
            .is_ok()
            .then(|| self.inner.jobs.epoch());
        let job = WriteJob {
            queued_at: std::time::Instant::now(),
            run,
            job_epoch,
        };
        self.inner
            .writer
            .send(job)
            .await
            .map_err(|_| DbError::WriterGone)?;
        writer::set_queue_gauge(self.write_queued());
        rx.await.map_err(|_| DbError::WriterGone)?
    }

    /// Run `work`, a write that stores what a request fetched, on its own task,
    /// so the caller does not wait for the writer (AVL-02, ADR-210). `work`
    /// writes through [`Db::write`] as usual, so it keeps its place in the
    /// writer's queue; it is the task that waits behind a busy writer. `bytes`
    /// is what it holds in memory (a body), counted against
    /// [`behind::MAX_BYTES`]. Returns `false`, with the write dropped, logged
    /// and counted, when the bound is full. `what` names it in the logs.
    pub fn write_behind<Fut>(&self, what: &'static str, bytes: usize, work: Fut) -> bool
    where
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        match self.reserve_behind(bytes) {
            Some(room) => {
                room.spawn(what, work);
                true
            }
            None => {
                self.behind_dropped(what, bytes);
                false
            }
        }
    }

    /// Room for one detached write holding `bytes`, or `None` when the bound
    /// is full. Nothing is logged or counted for a `None`: the caller drops
    /// the write and says so with [`Db::behind_dropped`], or makes it without
    /// detaching (the archive, for a write a job waits for: AVL-11).
    pub fn reserve_behind(&self, bytes: usize) -> Option<Reserved> {
        self.inner.detached.admit(bytes).then(|| Reserved {
            inner: Arc::clone(&self.inner),
            bytes,
        })
    }

    /// Log and count a detached write dropped because the bound was full.
    pub fn behind_dropped(&self, what: &'static str, bytes: usize) {
        self.inner.detached.count_dropped();
        tracing::warn!(
            what,
            bytes,
            in_flight = self.detached_writes(),
            "detached SQLite writes at their bound; write dropped"
        );
    }

    /// Detached writes ([`Db::write_behind`]) not yet finished.
    pub fn detached_writes(&self) -> usize {
        self.inner.detached.in_flight()
    }

    /// Detached writes dropped at the bound since open.
    pub fn detached_dropped(&self) -> u64 {
        self.inner.detached.dropped()
    }

    /// Wait for every detached write to finish, those started meanwhile
    /// included: at shutdown, and in tests before reading what a request stored.
    pub async fn flush_detached(&self) {
        self.inner.detached.settle().await;
    }

    /// Test hook: the detached writes' bound ([`behind::MAX_WRITES`],
    /// [`behind::MAX_BYTES`]).
    #[doc(hidden)]
    pub fn set_detached_limits(&self, writes: usize, bytes: usize) {
        self.inner.detached.set_limits(writes, bytes);
    }

    /// Run `f` on a read-only pooled connection via `spawn_blocking`. Writes
    /// attempted here fail with `SQLITE_READONLY`; a panic inside `f` returns
    /// [`DbError::ReaderPanicked`] and the connection goes back to the pool.
    /// Dropping the returned future (a sibling failing in `try_join!`, a client
    /// going away) lets `f` finish, and the connection still goes back.
    pub async fn read<T, E, F>(&self, f: F) -> Result<T, E>
    where
        F: FnOnce(&Connection) -> Result<T, E> + Send + 'static,
        T: Send + 'static,
        E: From<DbError> + Send + 'static,
    {
        self.inner.reads.fetch_add(1, Ordering::Relaxed);
        // The semaphore is never closed, so acquire cannot fail in practice.
        let permit = Arc::clone(&self.inner.permits)
            .acquire_owned()
            .await
            .map_err(|_| DbError::PoolEmpty)?;
        let conn = {
            let mut idle = self.inner.idle_readers();
            let conn = idle.pop();
            set_readers_free(idle.len());
            conn
        };
        // Every permit holder finds a connection, so this cannot fail in practice.
        let conn = conn.ok_or(DbError::PoolEmpty)?;
        let loan = ReaderLoan {
            inner: Arc::clone(&self.inner),
            conn: Some(conn),
            _permit: permit,
        };
        tokio::task::spawn_blocking(move || {
            let conn = loan.conn.as_ref().ok_or(DbError::PoolEmpty)?;
            // Catch here so a panic is reported as an error, not a JoinError.
            let result = std::panic::catch_unwind(AssertUnwindSafe(|| f(conn)));
            drop(loan);
            result.unwrap_or_else(|_| Err(DbError::ReaderPanicked.into()))
        })
        .await
        .map_err(DbError::from)?
    }

    /// Stop job writes at shutdown (AVL-04, ADR-211): the job write running on
    /// the writer thread, if any, is interrupted (`sqlite3_interrupt` through
    /// rusqlite's interrupt handle: its statement fails with `SQLITE_INTERRUPT`
    /// and its transaction rolls back), and the job writes already queued are
    /// dropped unrun. Writes made outside [`job_writes`] are never interrupted,
    /// and job writes queued after this call run as usual. Returns whether a
    /// job write was running.
    pub fn interrupt(&self) -> bool {
        self.inner.jobs.stop()
    }

    /// [`Db::interrupt`], then interrupt again every 20 ms while that job write
    /// runs on (an interrupt cancels only the statement running at the time,
    /// and the closure may start another), for up to `wait`.
    pub async fn interrupt_job_writes(&self, wait: std::time::Duration) -> JobWriteStop {
        if !self.interrupt() {
            return JobWriteStop::Idle;
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            tokio::time::sleep(INTERRUPT_EVERY).await;
            if !self.inner.jobs.cancel() {
                return JobWriteStop::Interrupted;
            }
            if tokio::time::Instant::now() >= deadline {
                return JobWriteStop::StillRunning;
            }
        }
    }

    /// [`optimize`] on the writer.
    pub async fn optimize(&self) -> Result<(), DbError> {
        self.write(|c| optimize(c)).await
    }
}

/// Bring the query planner's statistics up to date (ADR-102): `ANALYZE` each
/// table that was never analysed or has grown about tenfold since, within the
/// time limit SQLite sets itself. Run on the writer at open, before each
/// analytics rebuild and by the daily `maintenance`. Readers load the new
/// statistics on their next read.
pub fn optimize(conn: &Connection) -> Result<(), DbError> {
    conn.execute_batch("PRAGMA optimize = 0x10002")?;
    Ok(())
}

/// Set the writer's `journal_size_limit` and check it reads back. `None` is
/// -1: SQLite's 0 means "cut the WAL to nothing after each reset", never
/// "no limit".
fn set_journal_size_limit(conn: &Connection, limit: Option<u64>) -> Result<(), DbError> {
    let want = match limit {
        Some(bytes) => i64::try_from(bytes).unwrap_or(i64::MAX),
        None => -1,
    };
    let got: i64 = conn.pragma_update_and_check(None, "journal_size_limit", want, |r| r.get(0))?;
    if got != want {
        return Err(DbError::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE),
            Some(format!("journal_size_limit is {got}, not the {want} set")),
        )));
    }
    Ok(())
}

fn open_reader(path: &Path) -> Result<Connection, DbError> {
    let flags =
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI;
    let conn = Connection::open_with_flags(path, flags)?;
    apply_pragmas(&conn, CONNECTION_PRAGMAS)?;
    Ok(conn)
}

fn apply_pragmas(conn: &Connection, pragmas: &[(&str, &str)]) -> Result<(), DbError> {
    for (name, value) in pragmas {
        // journal_mode returns a row; pragma_update_and_check tolerates both kinds.
        conn.pragma_update_and_check(None, name, value, |_| Ok(()))
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(()),
                e => Err(e),
            })?;
    }
    Ok(())
}

/// Apply embedded migrations in one transaction. Already-applied versions are
/// skipped, so this is safe on every boot.
pub fn migrate(conn: &mut Connection) -> Result<refinery::Report, DbError> {
    Ok(embedded::migrations::runner().set_grouped(true).run(conn)?)
}

fn writer_loop(mut conn: Connection, mut rx: mpsc::Receiver<WriteJob>, stamps: &Stamps, jobs: &JobWrites) {
    let mut after_idle = true;
    while let Some(job) = rx.blocking_recv() {
        after_idle = writer::run_job(&mut conn, job, stamps, jobs, &rx, after_idle);
    }
    tracing::debug!("SQLite writer stopped");
}

#[cfg(test)]
mod tests;
