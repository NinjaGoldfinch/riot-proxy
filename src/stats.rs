//! The dashboard's documents (plan P7-06; v1 `stats/snapshot.ts`,
//! `stats/history.ts`): the `metrics.snapshot` sent on the `metrics` topic and
//! by `GET /v1/admin/metrics`, and the history points sampled every
//! `METRICS_HISTORY_INTERVAL_S` into `metrics_history`.
//!
//! The shape is v1's `MetricsSnapshot` (`v: 1`). Where v1 read Redis, BullMQ or
//! a separate worker process, v2 reads what replaced them (ADR-058): the
//! `jobs` table grouped into v1's six queue names, the in-process limiter, and
//! the workers running in this very process.
//!
//! The parts that scan tables (totals, queues, ladder, analytics, archive
//! bytes, disk) are sampled in the background (ADM-02, design/13): a fast set
//! every [`FAST_SAMPLE`], the disk with each history point, and the archive's
//! byte sums every `ARCHIVE_STATS_INTERVAL_S` (AVL-06). A snapshot reads
//! the samples and computes only what lives in memory, so a request or a
//! `metrics` tick costs no table scan. Before the first sample (a test app, or
//! the first instant after boot) the parts are read live.

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use metrics_exporter_prometheus::PrometheusHandle;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::archive::matches::{self, ArchiveError};
use crate::clock::Clock;
use crate::config::Config;
use crate::db::disk::{self, DiskGuard, Usage};
use crate::db::{Db, DbError};
use crate::fetcher::Fetcher;
use crate::http::quota::{QuotaUse, Quotas};
use crate::riot::limiter::Limiter;
use crate::riot::routing::{Platform, Region};
use crate::routes::admin::LadderCrawlSummary;
use crate::routes::players::{js_number, round4};
use crate::r#static::Mirror;
use crate::ws::Hub;

/// v1 `METRICS_HISTORY_MAX_POINTS`: 24 hours at 60 s.
pub const HISTORY_MAX_POINTS: i64 = 1440;

/// How often the fast set (totals, queues, ladder, analytics) is sampled. The
/// slow set (disk, L2 rows) is sampled with each history point.
pub const FAST_SAMPLE: Duration = Duration::from_secs(15);

/// v1's six BullMQ queues, which the dashboard draws; every v2 job kind
/// belongs to one.
pub const QUEUES: [&str; 6] = ["poll", "archive", "backfill", "ddragon", "ladder", "maintenance"];

/// The v1 queue a job kind ran on.
pub fn queue_of(kind: &str) -> &'static str {
    match kind.split(':').next().unwrap_or_default() {
        "poll" => "poll",
        "archive" => "archive",
        "backfill" => "backfill",
        "ddragon" => "ddragon",
        "ladder" => "ladder",
        // maintenance, aggregate:analytics, facts:reextract, names:backfill (v1).
        _ => "maintenance",
    }
}

/// What a snapshot is read from.
pub struct Stats {
    pub hub: Hub,
    pub db: Db,
    pub key_scope: String,
    pub limiter: Arc<Limiter>,
    pub metrics: PrometheusHandle,
    pub mirror: Arc<Mirror>,
    pub started: Instant,
    /// The background samples; empty until [`spawn_sampler`] or
    /// [`Stats::record_point`] first runs.
    pub samples: Samples,
    /// The cache and the single-flight behind it (ADM-04).
    pub fetcher: Fetcher,
    /// Per-consumer quota windows (ADM-04).
    pub quotas: Arc<Quotas>,
    /// The bulk gate's settings (ADM-04).
    pub config: Arc<Config>,
    /// Pauses bulk archiving while the disk is low; fed by [`Stats::sample_slow`]
    /// (DSK-10, ADR-226).
    pub disk_guard: DiskGuard,
}

/// The fast set: what the dashboard wants to see move (ADM-02).
#[derive(Debug, Clone)]
pub struct Fast {
    /// Unix ms the set was read.
    pub at: i64,
    pub totals: Totals,
    pub queues: BTreeMap<String, QueueCounts>,
    pub ladder: LadderSection,
    pub analytics: AnalyticsSection,
}

/// The slow set: what changes over minutes, read with each history point.
#[derive(Debug, Clone)]
pub struct Slow {
    /// Unix ms the set was read.
    pub at: i64,
    pub disk: Usage,
    /// Rows in the L2 `cache` table (ADM-04).
    pub l2_rows: i64,
}

/// The archive's counts and byte sums (`matches::stats`): a pass over every
/// stored body, so sampled every `ARCHIVE_STATS_INTERVAL_S` (an hour by
/// default) and reused in between (AVL-06, ADR-213). The pass is read in
/// key-range chunks, each its own short read (DSK-08), so it never pins a WAL
/// snapshot for the whole table.
#[derive(Debug, Clone)]
pub struct ArchiveSample {
    /// Unix ms the sample was read.
    pub at: i64,
    pub stats: matches::Stats,
}

/// The newest of each set. The locks are never held across an await.
#[derive(Debug, Default)]
pub struct Samples {
    fast: RwLock<Option<Arc<Fast>>>,
    slow: RwLock<Option<Arc<Slow>>>,
    archive: RwLock<Option<Arc<ArchiveSample>>>,
}

impl Samples {
    pub fn fast(&self) -> Option<Arc<Fast>> {
        self.fast.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn slow(&self) -> Option<Arc<Slow>> {
        self.slow.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn set_fast(&self, f: Arc<Fast>) {
        *self.fast.write().unwrap_or_else(PoisonError::into_inner) = Some(f);
    }

    fn set_slow(&self, s: Arc<Slow>) {
        *self.slow.write().unwrap_or_else(PoisonError::into_inner) = Some(s);
    }

    pub fn archive(&self) -> Option<Arc<ArchiveSample>> {
        self.archive
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_archive(&self, a: Arc<ArchiveSample>) {
        *self.archive.write().unwrap_or_else(PoisonError::into_inner) = Some(a);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SampleError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Archive(#[from] ArchiveError),
}

/// When a document's sampled parts were read, unix ms (ADM-02). A part read
/// live, because nothing was sampled yet, carries the time of the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct SampledAt {
    /// Totals, queues, the ladder and analytics, sampled every 15 s.
    pub fast: i64,
    /// The disk, sampled with each history point; on `GET /v1/admin/stats`, the
    /// older of that and the archive's byte sums (every `ARCHIVE_STATS_INTERVAL_S`).
    pub slow: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Totals {
    pub archived_matches: i64,
    pub tracked_players: i64,
    pub known_players: i64,
    /// Snapshot only (not in history points).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub active_consumers: Option<i64>,
}

/// One v1 queue's jobs by state (v1 `QueueCounts`).
#[derive(Debug, Clone, Default, Serialize, ToSchema)]
pub struct QueueCounts {
    pub active: i64,
    /// Pending and due.
    pub waiting: i64,
    /// Always 0: every v2 job has a priority, so `waiting` holds them all.
    pub prioritized: i64,
    /// Pending, waiting out a backoff.
    pub delayed: i64,
    /// Always 0: v2's ticks are timers, not parked jobs.
    pub scheduled: i64,
    /// Failed in the last 24 hours.
    pub failed: i64,
    /// Done in the last hour.
    pub completed: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WsCounts {
    pub connections: u64,
    pub subscriptions: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct CacheCounts {
    pub hit: u64,
    pub miss: u64,
    pub neg: u64,
    pub stale: u64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WindowUse {
    /// `limit:seconds`.
    pub window: String,
    pub used: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MethodUse {
    pub method: String,
    pub windows: Vec<WindowUse>,
}

/// One rate-limit scope's usage (v1's `limiter[]`).
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LimiterScope {
    pub scope: String,
    /// `platform`, `region` or `other`.
    pub kind: &'static str,
    pub label: String,
    pub frozen_ms: u64,
    pub windows: Vec<WindowUse>,
    pub methods: Vec<MethodUse>,
    /// Interactive requests queued on this scope; bulk yields while any wait (ADM-04).
    pub interactive_waiters: u64,
}

/// The job workers. They run in this process, so a snapshot that answers is
/// one taken while they are alive (v1 read a separate worker's heartbeat).
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Worker {
    pub alive: bool,
    pub last_seen_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Flows {
    /// `reason:status` → backfills queued (`proxy_backfills_queued_total`).
    pub backfills_queued: BTreeMap<String, u64>,
    /// `part:outcome` → refresh claims (`proxy_refresh_claims_total`).
    pub refresh_claims: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LadderSection {
    pub running: Vec<LadderCrawlSummary>,
    #[schema(required = true)]
    pub last_completed: Option<LadderCrawlSummary>,
    /// Ladder entries this key scope holds.
    pub entries: i64,
}

/// One ladder's last analytics recompute (v1 `AnalyticsRunSummary`).
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunSummary {
    pub platform: String,
    pub queue: String,
    /// `rebuild` or `delta` (THR-03): a ladder has the last of each.
    pub kind: String,
    /// Unix ms.
    pub at: i64,
    pub status: String,
    pub ms: i64,
    pub steps: BTreeMap<String, f64>,
    pub rows: BTreeMap<String, i64>,
    pub games: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TopChampion {
    pub champion_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub champion_name: Option<String>,
    pub games: i64,
    #[serde(serialize_with = "js_number")]
    pub win_rate: f64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsSection {
    pub last_runs: Vec<RunSummary>,
    /// The newest run's ladder, its latest patch, top five by games.
    pub top_champions: Vec<TopChampion>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProcessStats {
    pub uptime_seconds: f64,
    pub rss_bytes: u64,
}

/// v1 `MetricsSnapshot`, field for field and in v1's order.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// Bumped only when a field changes meaning.
    pub v: u8,
    pub key_scope: String,
    pub totals: Totals,
    pub queues: BTreeMap<String, QueueCounts>,
    pub ws: WsCounts,
    /// Frames published per event name since the process started.
    pub events: BTreeMap<String, u64>,
    pub cache: CacheCounts,
    pub limiter: Vec<LimiterScope>,
    pub worker: Worker,
    pub flows: Flows,
    pub ladder: LadderSection,
    pub analytics: AnalyticsSection,
    pub process: ProcessStats,
    /// When `totals`, `queues`, `ladder` and `analytics` (`fast`) and the archive
    /// and disk readings (`slow`) were read (ADM-02).
    pub sampled_at: SampledAt,
    /// The cache tiers' sizes (ADM-04).
    pub cache_store: CacheStore,
    /// The bulk gate (ADM-04).
    pub gates: Gates,
    /// Riot calls in flight, each shared by every request waiting on it (ADM-04).
    pub inflight: u64,
    /// Every consumer metered since the start, busiest first (ADM-04).
    pub quotas: Vec<QuotaUse>,
    pub sqlite: SqliteReaders,
    /// What the writer thread is doing (WR-02).
    pub sqlite_writer: SqliteWriter,
    /// From the slow sample (ADM-04).
    pub disk: DiskSection,
    /// `route|status|cache` → requests answered since the start
    /// (`proxy_requests_total`, ADM-05). `|` because routes hold `:`.
    pub requests: BTreeMap<String, u64>,
    /// `region|method|status` → Riot calls since the start
    /// (`proxy_upstream_requests_total`, ADM-05).
    pub upstream: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct HistoryQueues {
    pub active: i64,
    /// Waiting and delayed.
    pub pending: i64,
    pub failed: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HistoryAnalytics {
    /// Rows the last runs wrote, all ladders.
    pub rows: i64,
    /// Seconds since the newest run; null before any.
    pub age_seconds: Option<i64>,
}

/// v1 `MetricsHistoryPoint`, plus what the dashboard draws 24 h rates from
/// (ADM-04). Points stored before then lack the additions, which read null.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HistoryPoint {
    /// Unix ms.
    pub t: i64,
    pub totals: Totals,
    pub queues: HistoryQueues,
    pub analytics: HistoryAnalytics,
    pub cache: CacheCounts,
    #[serde(default)]
    pub disk: Option<DiskSection>,
    /// `proxy_requests_total` summed over its labels, since the process started.
    #[serde(default)]
    pub requests: Option<u64>,
    /// `proxy_upstream_requests_total` summed over its labels, since the process started.
    #[serde(default)]
    pub upstream: Option<u64>,
}

/// The cache tiers' sizes (ADM-04).
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CacheStore {
    pub l1_entries: u64,
    /// Keys, bodies and per-entry overhead, as L1 weighs them.
    pub l1_bytes: u64,
    /// `CACHE_L1_MAX_MB` in bytes.
    pub l1_max_bytes: u64,
    /// Rows in the L2 `cache` table, from the slow sample.
    pub l2_rows: i64,
    /// L2 writes dropped on a full queue since the start (`cache_l2_dropped_total`).
    pub l2_dropped: u64,
}

/// A scope where bulk work would wait right now.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlockedScope {
    pub scope: String,
    /// Milliseconds until it frees up.
    pub for_ms: u64,
}

/// A method where bulk work would wait right now, on one scope.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlockedMethod {
    pub scope: String,
    pub method: String,
    /// Milliseconds until it frees up.
    pub for_ms: u64,
}

/// The bulk gate (design/05 §Priorities): its settings and what it holds now.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Gates {
    /// `BULK_USAGE_CEILING`.
    pub bulk_usage_ceiling: f64,
    /// `BULK_IDLE_CEILING`.
    pub bulk_idle_ceiling: f64,
    /// `BULK_IDLE_AFTER_S`.
    pub bulk_idle_after_s: u32,
    /// `CLIENT_WAIT_BUDGET_MS`.
    pub client_wait_budget_ms: u64,
    pub blocked_scopes: Vec<BlockedScope>,
    pub blocked_methods: Vec<BlockedMethod>,
}

/// The SQLite read pool.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SqliteReaders {
    pub readers: u64,
    /// Idle right now (`sqlite_readers_free`).
    pub readers_free: u64,
}

/// The SQLite writer thread (`Db::writer_status`, WR-02). Times are Unix ms.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SqliteWriter {
    /// When the running write started; null while idle.
    pub busy_since: Option<u64>,
    /// How long it has run; 0 while idle.
    pub busy_ms: u64,
    /// When SQLite last made progress on a write; 0 for never.
    pub last_progress: u64,
    /// When the last write finished; 0 for never.
    pub last_finished: u64,
    /// Writes queued behind the running one (`sqlite_write_queue`).
    pub queued: u64,
}

impl From<crate::db::WriterStatus> for SqliteWriter {
    fn from(w: crate::db::WriterStatus) -> Self {
        Self {
            busy_since: w.busy_since,
            busy_ms: w
                .busy_for
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
            last_progress: w.last_progress,
            last_finished: w.last_finished,
            queued: u64::try_from(w.queued).unwrap_or(u64::MAX),
        }
    }
}

/// What the database takes on disk, and what is left (DSK-01's readings).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DiskSection {
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub freelist_bytes: u64,
    /// Free on the data directory's file system.
    pub free_bytes: u64,
    pub total_bytes: u64,
}

impl From<&Usage> for DiskSection {
    fn from(u: &Usage) -> Self {
        Self {
            db_bytes: u.db_bytes,
            wal_bytes: u.wal_bytes,
            freelist_bytes: u.freelist_bytes(),
            free_bytes: u.disk_free_bytes,
            total_bytes: u.disk_total_bytes,
        }
    }
}

/// The snapshot's job counts by state and kind: rows, pending and due, failed
/// in the last day, done in the last hour. Grouped in `jobs_state_kind`'s
/// order (V0022), so the 1 M-row table is never read, only its index.
pub(crate) const QUEUE_COUNTS_SQL: &str = "SELECT state, kind, count(*),
            coalesce(sum(run_after <= ?1), 0),
            coalesce(sum(finished_at > ?1 - 86400000), 0),
            coalesce(sum(finished_at > ?1 - 3600000), 0)
       FROM jobs GROUP BY state, kind";

/// The process's resident set, from `/proc/self/status` where there is one.
fn rss_bytes() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        })
        .map_or(0, |kb| kb * 1024)
}

fn kind_of(scope: &str) -> (&'static str, String) {
    if let Ok(p) = scope.parse::<Platform>() {
        ("platform", p.label().to_string())
    } else if let Ok(r) = scope.parse::<Region>() {
        ("region", r.label().to_string())
    } else {
        ("other", scope.to_string())
    }
}

impl Stats {
    fn counter(&self, name: &str, keys: &[&str]) -> BTreeMap<String, u64> {
        self.labelled(name, keys, ":")
    }

    /// A counter's values summed by the `keys` labels, joined with `sep`.
    fn labelled(&self, name: &str, keys: &[&str], sep: &str) -> BTreeMap<String, u64> {
        let mut out = BTreeMap::new();
        for (labels, value) in crate::telemetry::counter_values(&self.metrics, name) {
            let key = keys
                .iter()
                .map(|k| labels.get(*k).map_or("", String::as_str))
                .collect::<Vec<_>>()
                .join(sep);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                *out.entry(key).or_default() += value as u64;
            }
        }
        out
    }

    fn cache(&self) -> CacheCounts {
        let c = self.counter(crate::metrics::CACHE_READS_TOTAL, &["state"]);
        let get = |k: &str| c.get(k).copied().unwrap_or(0);
        CacheCounts {
            hit: get("hit"),
            miss: get("miss"),
            neg: get("neg"),
            stale: get("stale"),
        }
    }

    fn limiter(&self) -> Vec<LimiterScope> {
        let uses = |w: Vec<crate::riot::limiter::WindowUsage>| {
            w.into_iter()
                .map(|w| WindowUse {
                    window: w.window,
                    used: w.used,
                    limit: w.limit,
                })
                .collect()
        };
        // Every scope with limits learned from Riot, app or method (v1 listed
        // the scopes with a stored configuration of either kind).
        let mut by_scope = self.limiter.known_scope_methods();
        for scope in self.limiter.known_scopes() {
            by_scope.entry(scope).or_default();
        }
        by_scope
            .into_iter()
            .map(|(scope, methods)| {
                let (kind, label) = kind_of(&scope);
                let names: Vec<&str> = methods.iter().map(String::as_str).collect();
                LimiterScope {
                    kind,
                    label,
                    frozen_ms: self
                        .limiter
                        .frozen_for(&scope)
                        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
                    windows: uses(self.limiter.usage(&scope)),
                    interactive_waiters: u64::try_from(self.limiter.interactive_waiters(&scope))
                        .unwrap_or(u64::MAX),
                    methods: self
                        .limiter
                        .method_usage(&scope, &names)
                        .into_iter()
                        .map(|m| MethodUse {
                            method: m.method,
                            windows: uses(m.windows),
                        })
                        .collect(),
                    scope,
                }
            })
            .collect()
    }

    async fn totals(&self) -> Result<Totals, DbError> {
        let scope = self.key_scope.clone();
        self.db
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT (SELECT COUNT(*) FROM matches),
                            (SELECT COUNT(*) FROM players WHERE key_scope = ?1 AND tracked = 1),
                            (SELECT COUNT(*) FROM players WHERE key_scope = ?1),
                            (SELECT COUNT(*) FROM consumers WHERE revoked_at IS NULL)",
                    [scope],
                    |r| {
                        Ok(Totals {
                            archived_matches: r.get(0)?,
                            tracked_players: r.get(1)?,
                            known_players: r.get(2)?,
                            active_consumers: Some(r.get(3)?),
                        })
                    },
                )?)
            })
            .await
    }

    async fn queues(&self, now: i64) -> Result<BTreeMap<String, QueueCounts>, DbError> {
        let rows: Vec<(String, String, [i64; 4])> = self
            .db
            .read(move |c| {
                let mut stmt = c.prepare(QUEUE_COUNTS_SQL)?;
                let rows = stmt
                    .query_map([now], |r| {
                        Ok((r.get(0)?, r.get(1)?, [r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?]))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, DbError>(rows)
            })
            .await?;
        let mut out: BTreeMap<String, QueueCounts> = QUEUES
            .iter()
            .map(|q| ((*q).to_string(), QueueCounts::default()))
            .collect();
        for (state, kind, [n, due, failed_day, done_hour]) in rows {
            let q = out.entry(queue_of(&kind).to_string()).or_default();
            match state.as_str() {
                "running" => q.active += n,
                "pending" => {
                    q.waiting += due;
                    q.delayed += n - due;
                }
                "failed" => q.failed += failed_day,
                "done" => q.completed += done_hour,
                _ => {}
            }
        }
        Ok(out)
    }

    async fn ladder(&self) -> Result<LadderSection, DbError> {
        let scope = self.key_scope.clone();
        let (running, last, entries) = self
            .db
            .read(move |c| {
                let crawls = |sql: &str| -> Result<Vec<String>, DbError> {
                    let mut stmt = c.prepare(sql)?;
                    let ids = stmt
                        .query_map([&scope], |r| r.get(0))?
                        .collect::<Result<Vec<String>, _>>()?;
                    Ok(ids)
                };
                let running = crawls(
                    "SELECT id FROM ladder_crawls WHERE key_scope = ?1 AND status = 'running' ORDER BY started_at DESC",
                )?;
                let last = crawls(
                    "SELECT id FROM ladder_crawls WHERE key_scope = ?1 AND finished_at IS NOT NULL
                      ORDER BY finished_at DESC LIMIT 1",
                )?;
                let entries: i64 = c.query_row(
                    "SELECT COUNT(*) FROM ladder_entries WHERE key_scope = ?1",
                    [&scope],
                    |r| r.get(0),
                )?;
                Ok::<_, DbError>((running, last, entries))
            })
            .await?;
        let mut summaries = Vec::new();
        for id in running {
            summaries.push(self.crawl_summary(&id).await?);
        }
        let last_completed = match last.first() {
            Some(id) => Some(self.crawl_summary(id).await?),
            None => None,
        };
        Ok(LadderSection {
            running: summaries.into_iter().flatten().collect(),
            last_completed: last_completed.flatten(),
            entries,
        })
    }

    async fn crawl_summary(&self, id: &str) -> Result<Option<LadderCrawlSummary>, DbError> {
        let Some(crawl) = crate::jobs::ladder::store::get(&self.db, &self.key_scope, id).await? else {
            return Ok(None);
        };
        let crawl_id = crawl.id.clone();
        let pending = if crawl.status == "running" {
            self.db
                .read(move |c| crate::jobs::ladder::store::pending_legs(c, &crawl_id))
                .await?
        } else {
            0
        };
        Ok(Some(LadderCrawlSummary::new(crawl, pending)))
    }

    async fn analytics(&self) -> Result<AnalyticsSection, DbError> {
        let runs = crate::jobs::analytics::runs(&self.db, &self.key_scope).await?;
        let last_runs: Vec<RunSummary> = runs
            .into_iter()
            .map(|(l, r)| RunSummary {
                platform: l.platform,
                queue: l.queue,
                kind: r.kind,
                at: r.at,
                status: r.status,
                ms: r.ms,
                steps: r.steps,
                rows: r.rows,
                games: r.games,
            })
            .collect();
        let Some(newest) = last_runs.first() else {
            return Ok(AnalyticsSection {
                last_runs,
                top_champions: vec![],
            });
        };
        let (platform, queue) = (newest.platform.clone(), newest.queue.clone());
        let patch =
            crate::archive::analytics::latest_patch(&self.db, &self.key_scope, Some(&platform), &queue)
                .await?;
        let top = match patch {
            Some(p) => {
                let read = crate::archive::analytics::Read {
                    key_scope: self.key_scope.clone(),
                    platform: Some(platform),
                    queue,
                    patch: Some(p),
                    tier: crate::archive::analytics::TierFilter::Any,
                    side: None,
                    role: None,
                    champion_id: None,
                    min_games: 0,
                    limit: 5_000,
                    remakes: false,
                    opponent_id: None,
                };
                // Summed over tiers: the five most played on the ladder.
                let mut by_champion: BTreeMap<i64, (i64, i64)> = BTreeMap::new();
                for r in crate::archive::analytics::stats(&self.db, read).await? {
                    let e = by_champion.entry(r.champion_id).or_default();
                    e.0 += r.games;
                    e.1 += r.wins;
                }
                let mut top: Vec<(i64, (i64, i64))> = by_champion.into_iter().collect();
                top.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(&b.0)));
                top.truncate(5);
                top
            }
            None => vec![],
        };
        let ids: Vec<i64> = top.iter().map(|(id, _)| *id).collect();
        let names = self.mirror.champion_names(&ids).await;
        #[allow(clippy::cast_precision_loss)]
        let top_champions = top
            .into_iter()
            .map(|(id, (games, wins))| TopChampion {
                champion_id: id,
                champion_name: names.get(&id).cloned(),
                games,
                win_rate: if games > 0 {
                    round4(wins as f64 / games as f64)
                } else {
                    0.0
                },
            })
            .collect();
        Ok(AnalyticsSection {
            last_runs,
            top_champions,
        })
    }

    async fn read_fast(&self, now: i64) -> Result<Fast, DbError> {
        let (totals, queues, ladder, analytics) =
            tokio::try_join!(self.totals(), self.queues(now), self.ladder(), self.analytics())?;
        Ok(Fast {
            at: now,
            totals,
            queues,
            ladder,
            analytics,
        })
    }

    async fn l2_rows(&self) -> Result<i64, DbError> {
        self.db
            .read(|c| Ok::<_, DbError>(c.query_row("SELECT COUNT(*) FROM cache", [], |r| r.get(0))?))
            .await
    }

    fn total(&self, name: &str) -> u64 {
        self.counter(name, &[]).values().sum()
    }

    fn gates(&self) -> Gates {
        let blocked = self.limiter.bulk_blocked();
        let now = tokio::time::Instant::now();
        let ms = |at: tokio::time::Instant| {
            u64::try_from(at.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX)
        };
        Gates {
            bulk_usage_ceiling: self.config.bulk_usage_ceiling,
            bulk_idle_ceiling: self.config.bulk_idle_ceiling,
            bulk_idle_after_s: self.config.bulk_idle_after_s,
            client_wait_budget_ms: u64::try_from(self.fetcher.interactive_budget().as_millis())
                .unwrap_or(u64::MAX),
            blocked_scopes: blocked
                .scopes
                .into_iter()
                .map(|(scope, at)| BlockedScope {
                    scope,
                    for_ms: ms(at),
                })
                .collect(),
            blocked_methods: blocked
                .methods
                .into_iter()
                .map(|(scope, method, at)| BlockedMethod {
                    scope,
                    method,
                    for_ms: ms(at),
                })
                .collect(),
        }
    }

    /// Read the archive's counts and byte sums and keep them: a pass over
    /// every stored body, so the sampler does it every
    /// `ARCHIVE_STATS_INTERVAL_S`, not with each history point. It reads
    /// `matches` in key-range chunks of `STATS_CHUNK` rows, each its own
    /// `Db::read` (DSK-08), so no read lasts the whole table.
    pub async fn sample_archive(&self) -> Result<Arc<ArchiveSample>, ArchiveError> {
        let at = Clock::now().unix_ms;
        let archive = Arc::new(ArchiveSample {
            at,
            stats: matches::stats(&self.db).await?,
        });
        self.samples.set_archive(Arc::clone(&archive));
        Ok(archive)
    }

    /// Read the fast set and keep it.
    pub async fn sample_fast(&self) -> Result<Arc<Fast>, DbError> {
        let fast = Arc::new(self.read_fast(Clock::now().unix_ms).await?);
        self.samples.set_fast(Arc::clone(&fast));
        Ok(fast)
    }

    /// Read the slow set and keep it; the disk gauges (DSK-01) move with it.
    pub async fn sample_slow(&self) -> Result<Arc<Slow>, SampleError> {
        let at = Clock::now().unix_ms;
        let (disk, l2_rows) = tokio::join!(
            async { disk::usage(&self.db).await.map_err(SampleError::from) },
            async { self.l2_rows().await.map_err(SampleError::from) },
        );
        // The guard sees the reading even when `l2_rows` failed; with no
        // reading it keeps its last state.
        let disk = disk?;
        self.disk_guard.observe(disk.disk_free_bytes);
        disk::record(&disk);
        let l2_rows = l2_rows?;
        let slow = Arc::new(Slow { at, disk, l2_rows });
        self.samples.set_slow(Arc::clone(&slow));
        Ok(slow)
    }

    /// Archive and player counts read now, for `GET /v1/admin/stats`: index
    /// counts, cheap enough per request, and callers poll them for progress.
    pub async fn live_totals(&self) -> Result<Totals, DbError> {
        self.totals().await
    }

    /// The fast set: the sample, or a live read before the first one.
    pub async fn fast(&self) -> Result<Arc<Fast>, DbError> {
        match self.samples.fast() {
            Some(f) => Ok(f),
            None => Ok(Arc::new(self.read_fast(Clock::now().unix_ms).await?)),
        }
    }

    /// Archive bytes and disk usage for `GET /v1/admin/stats`: the archive
    /// sample and the slow sample, each read live before its first one. The
    /// third value is when the older of the two was read.
    pub async fn archive_and_disk(&self) -> Result<(matches::Stats, Usage, i64), SampleError> {
        let (archive, archive_at) = match self.samples.archive() {
            Some(a) => (a.stats, a.at),
            None => (matches::stats(&self.db).await?, Clock::now().unix_ms),
        };
        let (disk, disk_at) = match self.samples.slow() {
            Some(s) => (s.disk, s.at),
            None => (disk::usage(&self.db).await?, Clock::now().unix_ms),
        };
        Ok((archive, disk, archive_at.min(disk_at)))
    }

    /// v1 `buildMetricsSnapshot`: the samples plus what lives in memory.
    pub async fn snapshot(&self) -> Result<Snapshot, DbError> {
        let fast = self.fast().await?;
        let (slow_at, disk, l2_rows) = match self.samples.slow() {
            Some(s) => (s.at, DiskSection::from(&s.disk), s.l2_rows),
            None => {
                let (u, rows) = tokio::try_join!(disk::usage(&self.db), self.l2_rows())?;
                (Clock::now().unix_ms, DiskSection::from(&u), rows)
            }
        };
        let cache = self.fetcher.cache();
        // moka counts lazily; settle pending inserts and evictions first.
        cache.l1.sync().await;
        let as_u64 = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        Ok(Snapshot {
            v: 1,
            key_scope: self.key_scope.clone(),
            totals: fast.totals.clone(),
            queues: fast.queues.clone(),
            ws: WsCounts {
                connections: u64::try_from(self.hub.connections()).unwrap_or(u64::MAX),
                subscriptions: self.hub.subscriptions(),
            },
            events: self.hub.event_counts().into_iter().collect(),
            cache: self.cache(),
            limiter: self.limiter(),
            worker: Worker {
                alive: true,
                last_seen_ms: Some(0),
            },
            flows: Flows {
                backfills_queued: self.counter(crate::metrics::BACKFILLS_QUEUED_TOTAL, &["reason", "status"]),
                refresh_claims: self.counter(crate::metrics::REFRESH_CLAIMS_TOTAL, &["part", "outcome"]),
            },
            ladder: fast.ladder.clone(),
            analytics: fast.analytics.clone(),
            process: ProcessStats {
                uptime_seconds: self.started.elapsed().as_secs_f64(),
                rss_bytes: rss_bytes(),
            },
            sampled_at: SampledAt {
                fast: fast.at,
                slow: slow_at,
            },
            cache_store: CacheStore {
                l1_entries: cache.l1.entry_count(),
                l1_bytes: cache.l1.weighted_size(),
                l1_max_bytes: cache.l1.max_bytes(),
                l2_rows,
                l2_dropped: cache.l2_dropped(),
            },
            gates: self.gates(),
            inflight: as_u64(self.fetcher.inflight_count()),
            quotas: self.quotas.usage(),
            sqlite: SqliteReaders {
                readers: as_u64(self.db.readers()),
                readers_free: as_u64(self.db.readers_free()),
            },
            sqlite_writer: self.db.writer_status().into(),
            disk,
            requests: self.labelled(crate::metrics::REQUESTS_TOTAL, &["route", "status", "cache"], "|"),
            upstream: self.labelled(
                crate::metrics::UPSTREAM_REQUESTS_TOTAL,
                &["region", "method", "status"],
                "|",
            ),
        })
    }

    /// v1 `buildHistoryPoint`, from the two sets.
    fn history_point(&self, now: i64, fast: &Fast, slow: &Slow) -> HistoryPoint {
        let mut totals = fast.totals.clone();
        totals.active_consumers = None;
        let q = fast.queues.values().fold(HistoryQueues::default(), |mut acc, c| {
            acc.active += c.active;
            acc.pending += c.waiting + c.delayed;
            acc.failed += c.failed;
            acc
        });
        let runs = &fast.analytics.last_runs;
        HistoryPoint {
            t: now,
            totals,
            queues: q,
            analytics: HistoryAnalytics {
                rows: runs.iter().map(|r| r.rows.values().sum::<i64>()).sum(),
                age_seconds: runs.first().map(|r| ((now - r.at + 500) / 1000).max(0)),
            },
            cache: self.cache(),
            disk: Some(DiskSection::from(&slow.disk)),
            requests: Some(self.total(crate::metrics::REQUESTS_TOTAL)),
            upstream: Some(self.total(crate::metrics::UPSTREAM_REQUESTS_TOTAL)),
        }
    }

    /// Sample both sets, then store a point built from them and keep the
    /// newest [`HISTORY_MAX_POINTS`] (v1 LTRIM).
    pub async fn record_point(&self, now: i64) -> Result<(), SampleError> {
        let (fast, slow) = tokio::try_join!(
            async { self.sample_fast().await.map_err(SampleError::from) },
            self.sample_slow(),
        )?;
        let point = self.history_point(now, &fast, &slow);
        let json = serde_json::to_string(&point).unwrap_or_default();
        self.db
            .write(move |c| {
                c.execute(
                    "INSERT OR REPLACE INTO metrics_history (at, point) VALUES (?1, ?2)",
                    params![point.t, json],
                )?;
                c.execute(
                    "DELETE FROM metrics_history WHERE at NOT IN
                       (SELECT at FROM metrics_history ORDER BY at DESC LIMIT ?1)",
                    [HISTORY_MAX_POINTS],
                )?;
                Ok::<_, DbError>(())
            })
            .await?;
        Ok(())
    }

    /// Every stored point, oldest first; unreadable ones are skipped (v1).
    pub async fn history(&self) -> Result<Vec<HistoryPoint>, DbError> {
        let raw: Vec<String> = self
            .db
            .read(|c| {
                let mut stmt = c.prepare("SELECT point FROM metrics_history ORDER BY at")?;
                let rows = stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<String>, _>>()?;
                Ok::<_, DbError>(rows)
            })
            .await?;
        Ok(raw.iter().filter_map(|p| serde_json::from_str(p).ok()).collect())
    }
}

/// The sampler (ADM-02): both sets once at the start, so the disk gauges
/// never read 0 on a running process; then the fast set every `fast` and,
/// every `slow`, both sets and a history point, whether or not anyone
/// watches (v1 `MetricsHistoryRecorder`). The first point comes after one
/// `slow` interval.
///
/// The archive's byte sums ([`Stats::sample_archive`], a pass over every
/// body) run beside them on their own cadence, `ARCHIVE_STATS_INTERVAL_S`
/// from the stats' config: once at the start and then every interval
/// (AVL-06, ADR-213), never holding up the fast set. The sampler starts after
/// the boot catch-up, so that first pass doesn't compete with it.
pub fn spawn_sampler(stats: Arc<Stats>, fast: Duration, slow: Duration) -> tokio::task::JoinHandle<()> {
    let archive = Duration::from_secs(u64::from(stats.config.archive_stats_interval_s).max(1));
    tokio::spawn(async move {
        let sets = async {
            if let Err(e) = stats.sample_fast().await {
                tracing::warn!(error = %e, "stats sample failed");
            }
            if let Err(e) = stats.sample_slow().await {
                tracing::warn!(error = %e, "stats sample failed");
            }
            let start = tokio::time::Instant::now();
            let mut fast_every = tokio::time::interval_at(start + fast, fast);
            fast_every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut slow_every = tokio::time::interval_at(start + slow, slow);
            slow_every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    _ = slow_every.tick() => {
                        if let Err(e) = stats.record_point(Clock::now().unix_ms).await {
                            tracing::warn!(error = %e, "metrics history point failed");
                        }
                        // The point sampled the fast set too.
                        fast_every.reset();
                    }
                    _ = fast_every.tick() => {
                        if let Err(e) = stats.sample_fast().await {
                            tracing::warn!(error = %e, "stats sample failed");
                        }
                    }
                }
            }
        };
        let archive_sums = async {
            let mut every = tokio::time::interval(archive);
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                every.tick().await;
                if let Err(e) = stats.sample_archive().await {
                    tracing::warn!(error = %e, "archive stats sample failed");
                }
            }
        };
        tokio::join!(sets, archive_sums);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_job_kind_lands_in_one_of_v1s_queues() {
        for (kind, queue) in [
            ("poll:live", "poll"),
            ("poll:matches", "poll"),
            ("archive:match", "archive"),
            ("backfill:player", "backfill"),
            ("ddragon:sync", "ddragon"),
            ("ladder:walk", "ladder"),
            ("ladder:archive", "ladder"),
            ("maintenance", "maintenance"),
            ("aggregate:analytics", "maintenance"),
            ("facts:reextract", "maintenance"),
            ("builds:extract", "maintenance"),
            ("tiers:backfill", "maintenance"),
            ("names:backfill", "maintenance"),
        ] {
            assert_eq!(queue_of(kind), queue, "{kind}");
            assert!(QUEUES.contains(&queue));
        }
    }

    #[test]
    fn rate_limit_scopes_are_labelled_by_kind() {
        assert_eq!(kind_of("kr"), ("platform", "Korea".to_string()));
        assert_eq!(kind_of("europe"), ("region", "Europe".to_string()));
        assert_eq!(kind_of("odd"), ("other", "odd".to_string()));
    }
}
