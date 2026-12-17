//! The metric catalogue. Names, types, labels and histogram buckets are v1's
//! (`src/metrics.ts`) byte for byte, so `ops/grafana/riot-proxy-dashboard.json` and
//! `ops/prometheus-alerts.yml` work unchanged. `docs/design/metrics.md` documents
//! each entry; a test keeps the two in sync.

use metrics::{Unit, describe_counter, describe_gauge, describe_histogram};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Counter,
    Gauge,
    Histogram,
}

#[derive(Debug)]
pub struct MetricDef {
    pub name: &'static str,
    pub kind: Kind,
    pub labels: &'static [&'static str],
    pub help: &'static str,
    /// Histogram bucket upper bounds (seconds). Empty for counters and gauges.
    pub buckets: &'static [f64],
}

pub const REQUESTS_TOTAL: &str = "proxy_requests_total";
pub const UPSTREAM_REQUESTS_TOTAL: &str = "proxy_upstream_requests_total";
pub const UPSTREAM_LATENCY_SECONDS: &str = "proxy_upstream_latency_seconds";
pub const RL_WAIT_SECONDS: &str = "proxy_rl_wait_seconds";
pub const RL_429_TOTAL: &str = "proxy_rl_429_total";
pub const CACHE_READS_TOTAL: &str = "proxy_cache_reads_total";
/// `/status`'s request counts (STS-02, design/14 §Metrics).
pub const CONSUMER_REQUESTS_TOTAL: &str = "consumer_requests_total";
pub const WS_CONNECTIONS: &str = "proxy_ws_connections";
pub const JOBS_TOTAL: &str = "proxy_jobs_total";
pub const BACKFILLS_QUEUED_TOTAL: &str = "proxy_backfills_queued_total";
pub const REFRESH_CLAIMS_TOTAL: &str = "proxy_refresh_claims_total";
pub const LADDER_PAGES_TOTAL: &str = "proxy_ladder_pages_total";
pub const LADDER_ENTRIES_TOTAL: &str = "proxy_ladder_entries_total";
pub const LADDER_MATCH_IDS_TOTAL: &str = "proxy_ladder_match_ids_total";
pub const LADDER_MATCHES_QUEUED_TOTAL: &str = "proxy_ladder_matches_queued_total";
pub const LADDER_CRAWL_DURATION_SECONDS: &str = "proxy_ladder_crawl_duration_seconds";
pub const RANK_LOOKUPS_TOTAL: &str = "proxy_rank_lookups_total";
pub const AGGREGATE_RUNS_TOTAL: &str = "proxy_aggregate_runs_total";
pub const AGGREGATE_DURATION_SECONDS: &str = "proxy_aggregate_duration_seconds";
pub const AGGREGATE_ROWS: &str = "proxy_aggregate_rows";
pub const FACTS_REEXTRACT_PROGRESS: &str = "proxy_facts_reextract_progress";
pub const ARCHIVED_MATCHES_TOTAL: &str = "proxy_archived_matches_total";

// v2 additions: design/07 names, no `proxy_` prefix (ADR-014).
pub const LIMITER_INTERACTIVE_WAITERS: &str = "limiter_interactive_waiters";
pub const LIMITER_BULK_WAITERS: &str = "limiter_bulk_waiters";
pub const EVENTS_PUBLISHED_TOTAL: &str = "events_published_total";
pub const JOBS_PENDING: &str = "jobs_pending";
pub const SQLITE_READERS_FREE: &str = "sqlite_readers_free";
pub const TIMELINE_BACKFILL_FETCHED_TOTAL: &str = "timeline_backfill_fetched_total";
pub const TIMELINE_BACKFILL_NOT_FOUND_TOTAL: &str = "timeline_backfill_not_found_total";
pub const SQLITE_DB_BYTES: &str = "sqlite_db_bytes";
pub const SQLITE_WAL_BYTES: &str = "sqlite_wal_bytes";
pub const SQLITE_FREELIST_BYTES: &str = "sqlite_freelist_bytes";
pub const DATA_DIR_FREE_BYTES: &str = "data_dir_free_bytes";
pub const CACHE_L2_DROPPED_TOTAL: &str = "cache_l2_dropped_total";
pub const ARCHIVE_OFFLOAD_PENDING: &str = "archive_offload_pending";
pub const ARCHIVE_OFFLOAD_BYTES_TOTAL: &str = "archive_offload_bytes_total";
pub const ARCHIVE_PACKS: &str = "archive_packs";
pub const SQLITE_WRITE_SECONDS: &str = "sqlite_write_seconds";
pub const SQLITE_WRITE_WAIT_SECONDS: &str = "sqlite_write_wait_seconds";
pub const SQLITE_WRITE_QUEUE: &str = "sqlite_write_queue";
pub const SQLITE_DETACHED_WRITES: &str = "sqlite_detached_writes";
pub const SQLITE_DETACHED_WRITES_DROPPED_TOTAL: &str = "sqlite_detached_writes_dropped_total";
pub const AGGREGATE_DELTA_MATCHES_TOTAL: &str = "aggregate_delta_matches_total";
pub const AGGREGATE_DELTA_BATCH_SECONDS: &str = "aggregate_delta_batch_seconds";
pub const AGGREGATE_DELTA_BATCH_SIZE: &str = "aggregate_delta_batch_size";
pub const AGGREGATE_DELTA_PENDING: &str = "aggregate_delta_pending";
pub const STATUS_POLLS_TOTAL: &str = "status_polls_total";

const UPSTREAM_LATENCY_BUCKETS: &[f64] = &[0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0];
const RL_WAIT_BUCKETS: &[f64] = &[0.001, 0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0];
const LADDER_CRAWL_BUCKETS: &[f64] = &[
    10.0, 60.0, 300.0, 900.0, 1800.0, 3600.0, 7200.0, 14_400.0, 28_800.0,
];
const SQLITE_WRITE_BUCKETS: &[f64] = &[0.001, 0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0];
const AGGREGATE_BUCKETS: &[f64] = &[1.0, 5.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1200.0];
const DELTA_BATCH_BUCKETS: &[f64] = &[0.01, 0.025, 0.05, 0.1, 0.15, 0.25, 0.5, 1.0, 2.0, 5.0];

const fn def(
    name: &'static str,
    kind: Kind,
    labels: &'static [&'static str],
    help: &'static str,
    buckets: &'static [f64],
) -> MetricDef {
    MetricDef {
        name,
        kind,
        labels,
        help,
        buckets,
    }
}

/// Every v1 metric, in v1's declaration order. v2 additions (design/07 §Observability)
/// are appended by the tasks that implement them.
pub const CATALOGUE: &[MetricDef] = &[
    def(
        REQUESTS_TOTAL,
        Kind::Counter,
        &["route", "status", "cache"],
        "Downstream requests served by the proxy",
        &[],
    ),
    def(
        UPSTREAM_REQUESTS_TOTAL,
        Kind::Counter,
        &["region", "method", "status"],
        "Requests dispatched to the Riot API",
        &[],
    ),
    def(
        UPSTREAM_LATENCY_SECONDS,
        Kind::Histogram,
        &["region", "method"],
        "Riot API round-trip latency",
        UPSTREAM_LATENCY_BUCKETS,
    ),
    def(
        RL_WAIT_SECONDS,
        Kind::Histogram,
        &["region", "priority"],
        "Time spent waiting on the rate limiter before dispatch",
        RL_WAIT_BUCKETS,
    ),
    def(
        RL_429_TOTAL,
        Kind::Counter,
        &["region", "type"],
        "Upstream 429s received, by rate limit type",
        &[],
    ),
    def(
        CACHE_READS_TOTAL,
        Kind::Counter,
        &["state"],
        "Cacheable reads served, by cache outcome",
        &[],
    ),
    def(
        WS_CONNECTIONS,
        Kind::Gauge,
        &[],
        "Currently open WebSocket connections on this instance",
        &[],
    ),
    def(
        JOBS_TOTAL,
        Kind::Counter,
        &["job", "status"],
        "Background jobs processed",
        &[],
    ),
    def(
        BACKFILLS_QUEUED_TOTAL,
        Kind::Counter,
        &["reason", "status"],
        "Player backfills requested, by what asked for one and what came of it",
        &[],
    ),
    def(
        REFRESH_CLAIMS_TOTAL,
        Kind::Counter,
        &["part", "outcome"],
        "Explicit ?refresh=true claims, by route part and whether the window was won",
        &[],
    ),
    def(
        LADDER_PAGES_TOTAL,
        Kind::Counter,
        &["platform", "queue"],
        "Ladder pages fetched, including the apex leagues (one page each)",
        &[],
    ),
    def(
        LADDER_ENTRIES_TOTAL,
        Kind::Counter,
        &["platform", "queue"],
        "League entries upserted by a crawl",
        &[],
    ),
    def(
        LADDER_MATCH_IDS_TOTAL,
        Kind::Counter,
        &["platform", "queue"],
        "Distinct match ids gathered by a crawl, after de-duplication",
        &[],
    ),
    def(
        LADDER_MATCHES_QUEUED_TOTAL,
        Kind::Counter,
        &["platform", "queue"],
        "Matches a crawl handed to the archive queue, having found them unarchived",
        &[],
    ),
    def(
        RANK_LOOKUPS_TOTAL,
        Kind::Counter,
        &["platform", "queue"],
        "Ranks looked up by ranks:lookup for archived players no ladder or earlier lookup placed",
        &[],
    ),
    def(
        LADDER_CRAWL_DURATION_SECONDS,
        Kind::Histogram,
        &["platform", "queue", "status"],
        "Wall-clock time of a completed ladder crawl",
        LADDER_CRAWL_BUCKETS,
    ),
    def(
        AGGREGATE_RUNS_TOTAL,
        Kind::Counter,
        &["platform", "queue", "status", "kind"],
        "Analytics recomputes, by outcome and kind (rebuild, delta)",
        &[],
    ),
    def(
        AGGREGATE_DURATION_SECONDS,
        Kind::Histogram,
        &["platform", "queue", "step"],
        "Wall-clock time of one step of an analytics recompute",
        AGGREGATE_BUCKETS,
    ),
    def(
        AGGREGATE_ROWS,
        Kind::Gauge,
        &["platform", "queue", "table"],
        "Rows written by the last analytics recompute, by table",
        &[],
    ),
    def(
        FACTS_REEXTRACT_PROGRESS,
        Kind::Gauge,
        &[],
        "Fraction of the archive the fact re-extraction has swept, 0–1",
        &[],
    ),
    // v1's help says "Postgres archive"; v2 archives to SQLite by default.
    def(
        ARCHIVED_MATCHES_TOTAL,
        Kind::Counter,
        &[],
        "Matches upserted into the archive",
        &[],
    ),
    // v2 additions (design/07 §Observability; ADR-014 naming).
    def(
        LIMITER_INTERACTIVE_WAITERS,
        Kind::Gauge,
        &[],
        "Interactive acquires currently waiting for a rate-limit token",
        &[],
    ),
    def(
        LIMITER_BULK_WAITERS,
        Kind::Gauge,
        &[],
        "Bulk acquires currently waiting (held back by the ceiling or by interactive traffic)",
        &[],
    ),
    def(
        EVENTS_PUBLISHED_TOTAL,
        Kind::Counter,
        &["name"],
        "Realtime events handed to the WebSocket hub, by event name",
        &[],
    ),
    def(
        JOBS_PENDING,
        Kind::Gauge,
        &["kind"],
        "Jobs waiting to run, by kind (sampled every 15 s)",
        &[],
    ),
    def(
        SQLITE_READERS_FREE,
        Kind::Gauge,
        &[],
        "SQLite read connections idle in the pool",
        &[],
    ),
    def(
        TIMELINE_BACKFILL_FETCHED_TOTAL,
        Kind::Counter,
        &["region"],
        "Timelines timelines:backfill fetched and archived, by match-v5 region",
        &[],
    ),
    def(
        TIMELINE_BACKFILL_NOT_FOUND_TOTAL,
        Kind::Counter,
        &["region"],
        "Timelines timelines:backfill found gone from Riot (404) and marked, by match-v5 region",
        &[],
    ),
    // Disk (DSK-01, ADR-135): sampled with the metrics history, every 60 s by default.
    def(
        SQLITE_DB_BYTES,
        Kind::Gauge,
        &[],
        "Size of the SQLite database file",
        &[],
    ),
    def(
        SQLITE_WAL_BYTES,
        Kind::Gauge,
        &[],
        "Size of the SQLite write-ahead log; 0 after a truncating checkpoint",
        &[],
    ),
    def(
        SQLITE_FREELIST_BYTES,
        Kind::Gauge,
        &[],
        "Pages freed by deletes and not yet reused, in bytes; a VACUUM returns them to the OS",
        &[],
    ),
    def(
        DATA_DIR_FREE_BYTES,
        Kind::Gauge,
        &[],
        "Free space on the data directory's file system, as an unprivileged writer sees it",
        &[],
    ),
    // `/status` (STS-02, ADR-203): every answered request by consumer name,
    // route group and status class.
    def(
        CONSUMER_REQUESTS_TOTAL,
        Kind::Counter,
        &["consumer", "group", "class"],
        "Requests answered, by consumer name (anonymous without a key), route group and status class",
        &[],
    ),
    def(
        CACHE_L2_DROPPED_TOTAL,
        Kind::Counter,
        &[],
        "L2 cache writes dropped because the write-behind queue was full",
        &[],
    ),
    // Object storage (OBJ-03, design/12): set at the end of each archive:offload run.
    def(
        ARCHIVE_OFFLOAD_PENDING,
        Kind::Gauge,
        &["kind", "step"],
        "Bodies left to pack (step=pack) and packed bodies past the local window still held (step=free)",
        &[],
    ),
    def(
        ARCHIVE_OFFLOAD_BYTES_TOTAL,
        Kind::Counter,
        &["kind"],
        "Bytes of packs uploaded to the bucket",
        &[],
    ),
    def(
        ARCHIVE_PACKS,
        Kind::Gauge,
        &[],
        "Pack objects recorded in body_packs",
        &[],
    ),
    // The writer thread (WR-02, ADR-180): recorded by it for every job.
    def(
        SQLITE_WRITE_SECONDS,
        Kind::Histogram,
        &[],
        "Time each SQLite write took on the writer thread, queue wait excluded",
        SQLITE_WRITE_BUCKETS,
    ),
    def(
        SQLITE_WRITE_WAIT_SECONDS,
        Kind::Histogram,
        &[],
        "Time each SQLite write waited in the writer's queue before it ran",
        SQLITE_WRITE_BUCKETS,
    ),
    def(
        SQLITE_WRITE_QUEUE,
        Kind::Gauge,
        &[],
        "SQLite writes queued behind the running one",
        &[],
    ),
    // Request-path write-behind (AVL-02, ADR-210).
    def(
        SQLITE_DETACHED_WRITES,
        Kind::Gauge,
        &[],
        "SQLite writes running behind the request that fetched their data, queued or running",
        &[],
    ),
    def(
        SQLITE_DETACHED_WRITES_DROPPED_TOTAL,
        Kind::Counter,
        &[],
        "Detached SQLite writes dropped because 4096 writes or 256 MiB were already in flight",
        &[],
    ),
    // aggregate:delta (THR-03, ADR-182).
    def(
        AGGREGATE_DELTA_MATCHES_TOTAL,
        Kind::Counter,
        &["platform", "queue", "kind"],
        "Matches aggregate:delta counted (added) or took a count back for first (retracted)",
        &[],
    ),
    def(
        AGGREGATE_DELTA_BATCH_SECONDS,
        Kind::Histogram,
        &["platform", "queue", "part"],
        "One aggregate:delta batch's write transaction: its statements (sql) and its COMMIT (commit)",
        DELTA_BATCH_BUCKETS,
    ),
    def(
        AGGREGATE_DELTA_BATCH_SIZE,
        Kind::Gauge,
        &[],
        "Matches in the last aggregate:delta batch, sized to AGGREGATE_DELTA_TARGET_MS",
        &[],
    ),
    def(
        AGGREGATE_DELTA_PENDING,
        Kind::Gauge,
        &[],
        "Matches no rebuild or delta has fully counted, at the start of the last aggregate:delta",
        &[],
    ),
    // The status poller (SITE-13, ADR-219): one per platform per round.
    def(
        STATUS_POLLS_TOTAL,
        Kind::Counter,
        &["platform", "result"],
        "Status poller reads of lol-status-v4 platform-data: ok (a 200 stored), failed, or skipped (no limiter room within 30 s)",
        &[],
    ),
];

/// Attach help text to every catalogue metric, and register the label-less ones at
/// zero. prom-client exported those from boot, so dashboards never saw them missing.
/// Metrics with labels appear once a series is first recorded, as they did in v1.
pub fn describe_all() {
    for m in CATALOGUE {
        let unit = if m.name.ends_with("_seconds") {
            Some(Unit::Seconds)
        } else {
            None
        };
        match (m.kind, unit) {
            (Kind::Counter, _) => describe_counter!(m.name, m.help),
            (Kind::Gauge, _) => describe_gauge!(m.name, m.help),
            (Kind::Histogram, Some(unit)) => describe_histogram!(m.name, unit, m.help),
            (Kind::Histogram, None) => describe_histogram!(m.name, m.help),
        }
        if m.labels.is_empty() {
            match m.kind {
                Kind::Counter => {
                    metrics::counter!(m.name).absolute(0);
                }
                Kind::Gauge => metrics::gauge!(m.name).set(0.0),
                Kind::Histogram => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// v1 `src/metrics.ts`, `grep -o "name: 'proxy_[a-z_]*'"`, at commit c86e631.
    const V1_NAMES: &[&str] = &[
        "proxy_requests_total",
        "proxy_upstream_requests_total",
        "proxy_upstream_latency_seconds",
        "proxy_rl_wait_seconds",
        "proxy_rl_429_total",
        "proxy_cache_reads_total",
        "proxy_ws_connections",
        "proxy_jobs_total",
        "proxy_backfills_queued_total",
        "proxy_refresh_claims_total",
        "proxy_ladder_pages_total",
        "proxy_ladder_entries_total",
        "proxy_ladder_match_ids_total",
        "proxy_ladder_matches_queued_total",
        "proxy_ladder_crawl_duration_seconds",
        "proxy_aggregate_runs_total",
        "proxy_aggregate_duration_seconds",
        "proxy_aggregate_rows",
        "proxy_facts_reextract_progress",
        "proxy_archived_matches_total",
    ];

    #[test]
    fn catalogue_covers_every_v1_metric() {
        for name in V1_NAMES {
            assert!(
                CATALOGUE.iter().any(|m| m.name == *name),
                "{name} missing from CATALOGUE"
            );
        }
    }

    #[test]
    fn histograms_have_buckets_and_nothing_else_does() {
        for m in CATALOGUE {
            assert_eq!(m.kind == Kind::Histogram, !m.buckets.is_empty(), "{}", m.name);
            assert!(
                m.buckets.windows(2).all(|w| w[0] < w[1]),
                "{} buckets not ascending",
                m.name
            );
        }
    }

    #[test]
    fn metrics_md_documents_every_metric() {
        let doc = include_str!("../docs/design/metrics.md");
        for m in CATALOGUE {
            let kind = format!("{:?}", m.kind).to_lowercase();
            let labels = if m.labels.is_empty() {
                "—".to_string()
            } else {
                m.labels.join(", ")
            };
            let row = format!("| `{}` | {} | {} |", m.name, kind, labels);
            assert!(doc.contains(&row), "metrics.md is missing the row:\n{row}");
        }
    }

    /// DSK-10: the alert file parses, every rule has what Prometheus needs,
    /// and the disk rules read gauges the catalogue has.
    #[test]
    fn the_alert_rules_parse_and_include_the_disk_rules() {
        let doc: yaml_serde::Value =
            yaml_serde::from_str(include_str!("../ops/prometheus-alerts.yml")).expect("valid YAML");
        let mut found = Vec::new();
        for group in doc["groups"].as_sequence().expect("groups") {
            for rule in group["rules"].as_sequence().expect("rules") {
                let name = rule["alert"].as_str().expect("alert name");
                assert!(
                    rule["expr"].as_str().is_some_and(|e| !e.is_empty()),
                    "{name}: expr"
                );
                assert!(rule["for"].as_str().is_some(), "{name}: for");
                assert!(rule["labels"]["severity"].as_str().is_some(), "{name}: severity");
                found.push((name.to_string(), rule.clone()));
            }
        }
        for (name, gauge, hold) in [
            ("DataDirFreeLow", DATA_DIR_FREE_BYTES, "10m"),
            ("WalLarge", SQLITE_WAL_BYTES, "30m"),
        ] {
            let (_, rule) = found
                .iter()
                .find(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("{name}"));
            assert!(rule["expr"].as_str().unwrap().contains(gauge), "{name}");
            assert!(CATALOGUE.iter().any(|m| m.name == gauge), "{gauge}");
            assert_eq!(rule["for"].as_str(), Some(hold), "{name}");
            assert_eq!(rule["labels"]["severity"].as_str(), Some("warning"), "{name}");
            let runbook = rule["annotations"]["runbook"].as_str().expect("runbook");
            assert!(runbook.contains("runbook.md"), "{name}: {runbook}");
        }
    }
}
