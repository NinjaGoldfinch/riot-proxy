//! Shared fixtures for integration tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use riot_proxy::app::{self, AppState};
use riot_proxy::config::{Config, Sources};
use riot_proxy::db::Db;
use riot_proxy::telemetry;
use tower::ServiceExt;

pub const TEST_KEY: &str = "RGAPI-test-key-not-real";

/// Held by a test that sends this process SIGTERM or runs `serve_with` on the
/// process's signals (no `ServeOptions::shutdown`, so its server stops on any
/// SIGTERM the process gets): under `cargo test` the tests share one process,
/// so one test's signal would stop another's server. nextest runs each test in
/// its own process, where the lock is uncontended.
pub static SIGNALS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn config(extra: &[(&str, &str)]) -> Config {
    let mut env = vec![("RIOT_API_KEY".to_string(), TEST_KEY.to_string())];
    env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    // Tests never read the real free space (DSK-10): the guard is off unless asked for.
    if !extra.iter().any(|(k, _)| *k == "DISK_MIN_FREE_MB") {
        env.push(("DISK_MIN_FREE_MB".to_string(), "0".to_string()));
    }
    Config::from_sources(Sources {
        env,
        ..Sources::default()
    })
    .expect("test config")
}

/// A full app over a fresh SQLite file. Keep the TempDir alive for the test.
pub fn app() -> (tempfile::TempDir, AppState, Router) {
    app_with(&[], "http://127.0.0.1:9")
}

/// A full app whose Riot client talks to `upstream` (a wiremock URI).
pub fn app_with(env: &[(&str, &str)], upstream: &str) -> (tempfile::TempDir, AppState, Router) {
    app_with_wait(env, upstream, riot_proxy::fetcher::FORCED_REFRESH_WAIT)
}

/// As [`app_with`], with the fetcher's forced wait (`FetcherParts::forced_wait`,
/// 20 s in production) set to `forced_wait`, so a test of the bound need not
/// wait 20 s.
pub fn app_with_wait(
    env: &[(&str, &str)],
    upstream: &str,
    forced_wait: std::time::Duration,
) -> (tempfile::TempDir, AppState, Router) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Db::open(&dir.path().join("riot-proxy.db"), 2).expect("db");
    let config = config(env);
    let cdn =
        riot_proxy::jobs::ddragon::Cdn::new(&config, riot_proxy::jobs::ddragon::CdnUrls::mock(upstream))
            .expect("cdn");
    let limiter = std::sync::Arc::new(riot_proxy::riot::limiter::Limiter::new(0.8));
    // As `serve` builds it: the archive queues what a stored match lacks (TL-01).
    let jobs = riot_proxy::jobs::Queue::new(db.clone()).with_kind_limits(config.job_kind_limits.clone());
    let archive = riot_proxy::archive::SqliteArchive::new(
        db.clone(),
        riot_proxy::cache::keys::KeyScope::for_config(&config),
    )
    .queue_missing_halves(jobs.clone(), config.archive_timelines);
    let fetcher = fetcher_with(
        &config,
        upstream,
        std::sync::Arc::clone(&limiter),
        Some(std::sync::Arc::new(archive)),
        forced_wait,
    );
    let auth = std::sync::Arc::new(riot_proxy::http::auth::Auth::new(&config, db.clone()));
    let hub = riot_proxy::ws::Hub::new();
    let mirror = std::sync::Arc::new(riot_proxy::r#static::Mirror::new(dir.path().join("ddragon"), cdn));
    let disk_guard = riot_proxy::db::disk::DiskGuard::new(config.disk_min_free_mb);
    let config = std::sync::Arc::new(config);
    let quotas = std::sync::Arc::new(riot_proxy::http::quota::Quotas::new());
    let stats = std::sync::Arc::new(riot_proxy::stats::Stats {
        hub: hub.clone(),
        db: db.clone(),
        key_scope: riot_proxy::cache::keys::KeyScope::for_config(&config)
            .as_str()
            .to_string(),
        limiter: std::sync::Arc::clone(&limiter),
        metrics: telemetry::metrics_handle().expect("metrics"),
        mirror: std::sync::Arc::clone(&mirror),
        started: std::time::Instant::now(),
        samples: riot_proxy::stats::Samples::default(),
        fetcher: fetcher.clone(),
        quotas: std::sync::Arc::clone(&quotas),
        config: std::sync::Arc::clone(&config),
        disk_guard,
    });
    let maintenance = std::sync::Arc::new(riot_proxy::jobs::maintenance::Maintenance::new(
        db.clone(),
        dir.path().join("backups"),
        config.backup_keep as usize,
        riot_proxy::cache::l2::Kept::none(),
    ));
    // As `serve` builds it (PERF-03).
    let analytics = std::sync::Arc::new(riot_proxy::routes::analytics::cache::Analytics::new(
        riot_proxy::routes::analytics::Reads::new(
            db.clone(),
            std::sync::Arc::clone(&mirror),
            fetcher.key_scope().as_str(),
            &config.ladder_queues,
        ),
        config.analytics_cache_entries,
        config.ladder_queues.clone(),
    ));
    let state = AppState {
        config,
        db: db.clone(),
        auth,
        quotas,
        limiter,
        fetcher,
        limiter_restored: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        refresh: std::sync::Arc::new(riot_proxy::routes::players::RefreshWindows::new()),
        jobs,
        activity: riot_proxy::jobs::activity::Activity::new(),
        hub,
        ddragon: mirror,
        stats,
        maintenance,
        analytics,
        status: std::sync::Arc::new(riot_proxy::status::Status::new(std::time::Instant::now())),
    };
    let router = app::router(state.clone(), telemetry::metrics_handle().expect("metrics"));
    (dir, state, router)
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).expect("json body")
    }
}

pub async fn send(router: Router, req: Request<Body>) -> Reply {
    let res = router.oneshot(req).await.expect("response");
    let status = res.status();
    let headers = res.headers().clone();
    let body = to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec();
    Reply {
        status,
        headers,
        body,
    }
}

pub async fn get(router: Router, path: &str) -> Reply {
    send(router, Request::get(path).body(Body::empty()).unwrap()).await
}

/// A fetcher pointed at `upstream` (a wiremock URI), with an optional test archive.
pub fn fetcher(
    config: &Config,
    upstream: &str,
    limiter: std::sync::Arc<riot_proxy::riot::limiter::Limiter>,
    archive: Option<std::sync::Arc<dyn riot_proxy::fetcher::Archive>>,
) -> riot_proxy::fetcher::Fetcher {
    fetcher_with(
        config,
        upstream,
        limiter,
        archive,
        riot_proxy::fetcher::FORCED_REFRESH_WAIT,
    )
}

/// As [`fetcher`], with `FetcherParts::forced_wait` set to `forced_wait`.
pub fn fetcher_with(
    config: &Config,
    upstream: &str,
    limiter: std::sync::Arc<riot_proxy::riot::limiter::Limiter>,
    archive: Option<std::sync::Arc<dyn riot_proxy::fetcher::Archive>>,
    forced_wait: std::time::Duration,
) -> riot_proxy::fetcher::Fetcher {
    use riot_proxy::fetcher::{Fetcher, FetcherParts, NoArchive};
    Fetcher::new(FetcherParts {
        client: riot_proxy::riot::client::RiotClient::with_base_url(config, upstream).expect("client"),
        limiter,
        cache: std::sync::Arc::new(riot_proxy::cache::ResponseCache::new(
            riot_proxy::cache::l1::L1::new(16 * 1024 * 1024),
            None,
        )),
        archive: archive.unwrap_or_else(|| std::sync::Arc::new(NoArchive)),
        scope: riot_proxy::cache::keys::KeyScope::for_config(config),
        policy: riot_proxy::riot::endpoints::TtlPolicy::from_config(config),
        interactive_budget: std::time::Duration::from_millis(config.client_wait_budget_ms),
        job_budget: std::time::Duration::from_millis(config.job_yield_budget_ms),
        swr: config.stale_while_revalidate,
        forced_wait,
    })
}
