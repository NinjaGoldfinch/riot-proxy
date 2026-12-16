#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use serde_json::json;

use super::*;

fn db() -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("riot-proxy.db"), 2).unwrap();
    (dir, db)
}

fn sched(db: &Db) -> Scheduler {
    Scheduler::new(db.clone(), Registry::new())
}

async fn state(db: &Db, id: &str) -> (String, u32, i64, Option<String>) {
    let id = id.to_string();
    db.read(move |c| {
        c.query_row(
            "SELECT state, attempts, run_after, error FROM jobs WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(DbError::from)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn enqueue_dedupes_while_pending_or_running_only() {
    let (_d, db) = db();
    let s = sched(&db);
    let job = || NewJob::new("archive:match", 100, json!({"matchId": "KR_1"})).dedupe("KR_1");
    let first = s.enqueue(job()).await.unwrap();
    let again = s.enqueue(job()).await.unwrap();
    assert!(first.created && !again.created);
    assert_eq!(
        (again.id.as_str(), again.status()),
        (first.id.as_str(), "already-queued")
    );

    // Running still dedupes.
    let claimed = s.claim(i64::MAX).await.unwrap().unwrap();
    assert_eq!(claimed.id, first.id);
    assert!(!s.enqueue(job()).await.unwrap().created);

    // Once done, the same work may be queued again (design/06).
    s.finish(&claimed, &Ok(()), 1).await.unwrap();
    let later = s.enqueue(job()).await.unwrap();
    assert!(later.created && later.id != first.id);

    // Another kind with the same key is different work; no key never dedupes.
    assert!(
        s.enqueue(NewJob::new("poll:live", 10_000, json!({})).dedupe("KR_1"))
            .await
            .unwrap()
            .created
    );
    assert!(
        s.enqueue(NewJob::new("maintenance", 30_000, json!({})))
            .await
            .unwrap()
            .created
    );
    assert!(
        s.enqueue(NewJob::new("maintenance", 30_000, json!({})))
            .await
            .unwrap()
            .created
    );
}

#[tokio::test]
async fn claims_follow_priority_then_age_and_skip_future_rows() {
    let (_d, db) = db();
    let s = sched(&db);
    for (priority, run_after, name) in [
        (30_000, 1, "aggregate"),
        (10_000, 1, "poll"),
        (10, 5, "interactive-late"),
        (10, 2, "interactive-early"),
        (100, 1, "depth"),
        (0, 50, "not-yet"),
    ] {
        let mut j = NewJob::new("k", priority, json!({"name": name}));
        j.run_after = Some(run_after);
        s.enqueue(j).await.unwrap();
    }
    let mut order = Vec::new();
    while let Some(job) = s.claim(10).await.unwrap() {
        assert_eq!(job.attempts, 1);
        order.push(
            job.payload::<serde_json::Value>().unwrap()["name"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    assert_eq!(
        order,
        [
            "interactive-early",
            "interactive-late",
            "depth",
            "poll",
            "aggregate"
        ]
    );
    assert_eq!(
        s.claim(100).await.unwrap().unwrap().payload,
        r#"{"name":"not-yet"}"#
    );
}

#[test]
fn backoff_doubles_from_thirty_seconds_with_twenty_percent_jitter() {
    let s = |attempts, jitter| backoff(attempts, jitter).as_secs_f64();
    assert_eq!((s(1, 1.0), s(2, 1.0), s(4, 1.0)), (60.0, 120.0, 480.0));
    assert_eq!((s(1, 0.8), s(1, 1.2)), (48.0, 72.0));
    assert_eq!(s(1, 5.0), 72.0, "jitter is clamped");
    for _ in 0..100 {
        let j = random_jitter();
        assert!((0.8..=1.2).contains(&j));
    }
}

#[tokio::test]
async fn outcomes_mark_done_retry_with_backoff_or_fail() {
    let (_d, db) = db();
    let s = sched(&db);
    let id = s.enqueue(NewJob::new("k", 1, json!({}))).await.unwrap().id;
    // After the enqueue's own clock, so the row is ready.
    let now = Clock::now().unix_ms + 1_000;

    let job = s.claim(now).await.unwrap().unwrap();
    s.finish(&job, &Err(JobError::Retry("riot down".into())), now)
        .await
        .unwrap();
    let (st, attempts, run_after, error) = state(&db, &id).await;
    assert_eq!(
        (st.as_str(), attempts, error.as_deref()),
        ("pending", 1, Some("riot down"))
    );
    assert!((now + 48_000..=now + 72_000).contains(&run_after), "{run_after}");
    assert!(s.claim(now).await.unwrap().is_none(), "backing off");

    // Attempts 2..=4 retry; the fifth failure is final.
    for n in 2..=MAX_ATTEMPTS {
        let job = s.claim(i64::MAX).await.unwrap().unwrap();
        assert_eq!(job.attempts, n);
        s.finish(&job, &Err(JobError::Retry(format!("try {n}"))), now)
            .await
            .unwrap();
    }
    let (st, attempts, _, error) = state(&db, &id).await;
    assert_eq!(
        (st.as_str(), attempts, error.as_deref()),
        ("failed", 5, Some("try 5"))
    );

    let bad = s.enqueue(NewJob::new("k", 1, json!({}))).await.unwrap().id;
    let job = s.claim(i64::MAX).await.unwrap().unwrap();
    s.finish(&job, &Err(JobError::Fail("bad payload".into())), now)
        .await
        .unwrap();
    assert_eq!(
        state(&db, &bad).await.0,
        "failed",
        "no retry for a permanent failure"
    );

    let good = s.enqueue(NewJob::new("k", 1, json!({}))).await.unwrap().id;
    let job = s.claim(i64::MAX).await.unwrap().unwrap();
    s.finish(&job, &Ok(()), now).await.unwrap();
    let (st, attempts, _, error) = state(&db, &good).await;
    assert_eq!((st.as_str(), attempts, error), ("done", 1, None));
}

#[tokio::test]
async fn fan_out_can_enqueue_inside_the_callers_transaction() {
    let (_d, db) = db();
    let made = db
        .write(|c| {
            let tx = c.transaction()?;
            let a = enqueue_on(
                &tx,
                &NewJob::new("ladder:walk", 20_000, json!({"tier": "MASTER"})).dedupe("c1:MASTER"),
                1,
            )?;
            let b = enqueue_on(
                &tx,
                &NewJob::new("ladder:walk", 20_000, json!({"tier": "MASTER"})).dedupe("c1:MASTER"),
                1,
            )?;
            tx.commit()?;
            Ok::<_, DbError>((a.created, b.created))
        })
        .await
        .unwrap();
    assert_eq!(made, (true, false));
}

#[tokio::test]
async fn recover_requeues_rows_a_dead_process_left_running() {
    let (_d, db) = db();
    let s = sched(&db);
    let id = s.enqueue(NewJob::new("k", 1, json!({}))).await.unwrap().id;
    s.claim(i64::MAX).await.unwrap().unwrap();
    assert_eq!(state(&db, &id).await.0, "running");
    assert_eq!(
        s.recover().await.unwrap(),
        Recovered {
            requeued: 1,
            failed: 0
        }
    );
    assert_eq!(state(&db, &id).await.0, "pending");
    let again = s.claim(i64::MAX).await.unwrap().unwrap();
    assert_eq!(again.attempts, 2, "the interrupted attempt still counts");
}

/// REV-04: a job that kills the process on every run must not crash-loop it.
/// Its interrupted fifth attempt is its last, as a fifth `Retry` would be.
#[tokio::test]
async fn recover_fails_a_row_interrupted_on_its_last_attempt() {
    let (_d, db) = db();
    let s = sched(&db);
    let poison = s.enqueue(NewJob::new("poison", 2, json!({}))).await.unwrap().id;
    let other = s.enqueue(NewJob::new("other", 1, json!({}))).await.unwrap().id;
    let last = i64::from(MAX_ATTEMPTS - 1);
    db.write(move |c| {
        c.execute("UPDATE jobs SET attempts = ?1 WHERE kind = 'poison'", [last])
            .map_err(DbError::from)
    })
    .await
    .unwrap();
    for _ in 0..2 {
        s.claim(i64::MAX).await.unwrap().unwrap();
    }
    assert_eq!(state(&db, &poison).await.1, MAX_ATTEMPTS);

    assert_eq!(
        s.recover().await.unwrap(),
        Recovered {
            requeued: 1,
            failed: 1
        }
    );
    let (st, attempts, _, error) = state(&db, &poison).await;
    assert_eq!((st.as_str(), attempts), ("failed", MAX_ATTEMPTS));
    assert_eq!(error.as_deref(), Some(INTERRUPTED));
    assert_eq!(
        state(&db, &other).await.0,
        "pending",
        "an earlier attempt resumes"
    );
    // Failed for good: nothing left to claim but the other job.
    assert_eq!(s.claim(i64::MAX).await.unwrap().unwrap().id, other);
    assert!(s.claim(i64::MAX).await.unwrap().is_none());
}

#[tokio::test]
async fn for_puuid_counts_a_players_jobs_by_kind_and_state_uncapped() {
    let (_d, db) = db();
    let s = sched(&db);
    let me = "PUUID_A";
    for i in 0..600 {
        let job = NewJob::new(
            "archive:match",
            100,
            json!({"matchId": format!("KR_{i}"), "puuid": me}),
        )
        .dedupe(format!("KR_{i}"));
        s.enqueue(job).await.unwrap();
    }
    s.enqueue(NewJob::new(
        "archive:match",
        100,
        json!({"matchId": "KR_x", "puuid": "PUUID_B"}),
    ))
    .await
    .unwrap();
    s.enqueue(NewJob::new("archive:match", 100, json!({"matchId": "KR_y"})))
        .await
        .unwrap();
    let walk = s
        .enqueue(NewJob::new(
            "backfill:player",
            20_000,
            json!({"puuid": me, "platform": "kr", "limit": 500}),
        ))
        .await
        .unwrap();
    s.enqueue(NewJob::new("names:backfill", 30_000, json!({"puuid": me})))
        .await
        .unwrap();
    db.write(|c| {
        c.execute(
            "UPDATE jobs SET state = 'failed', error = 'boom'
              WHERE id IN (SELECT id FROM jobs WHERE kind = 'archive:match' AND payload LIKE '%PUUID_A%' LIMIT 7)",
            [],
        )
        .map_err(DbError::from)
    })
    .await
    .unwrap();

    let (counts, latest) = s
        .queue()
        .for_puuid(me, &["archive:match", "backfill:player"])
        .await
        .unwrap();
    assert_eq!(
        counts,
        vec![
            ("archive:match".to_string(), "failed".to_string(), 7),
            ("archive:match".to_string(), "pending".to_string(), 593),
            ("backfill:player".to_string(), "pending".to_string(), 1),
        ]
    );
    assert_eq!(latest.len(), 2);
    assert_eq!(latest[1].id, walk.id);
    assert_eq!(latest[1].kind, "backfill:player");
}

#[tokio::test]
async fn purge_deletes_in_chunks_and_only_what_the_filter_names() {
    let (_dir, db) = db();
    let queue = Queue::new(db.clone());
    // More than two chunks of crawl rows, plus rows the filter must leave.
    let n = PURGE_CHUNK * 2 + 7;
    db.write(move |c| {
        let now = Clock::now().unix_ms;
        for i in 0..n {
            let job = NewJob::new("archive:match", 20_005, json!({"i": i})).dedupe(format!("KR_{i}"));
            enqueue_on(c, &job, now)?;
        }
        enqueue_on(
            c,
            &NewJob::new("archive:match", 100, json!({})).dedupe("lookup"),
            now,
        )?;
        enqueue_on(
            c,
            &NewJob::new("poll:live", 20_005, json!({})).dedupe("poll"),
            now,
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .unwrap();
    let running = sched(&db).claim(i64::MAX).await.unwrap().unwrap();
    assert_eq!(running.priority, 100);

    let purge = Purge {
        kind: "archive:match".into(),
        state: "pending".into(),
        min_priority: 20_000,
        dry_run: true,
    };
    assert_eq!(
        queue.purge(purge.clone()).await.unwrap(),
        Purged {
            matched: n as u64,
            deleted: 0
        }
    );
    let done = queue
        .purge(Purge {
            dry_run: false,
            ..purge
        })
        .await
        .unwrap();
    assert_eq!(
        done,
        Purged {
            matched: n as u64,
            deleted: n as u64
        }
    );
    let left: Vec<(String, String, i64)> = queue.stats().await.unwrap();
    assert_eq!(
        left,
        vec![
            ("archive:match".into(), "running".into(), 1),
            ("poll:live".into(), "pending".into(), 1),
        ]
    );
}

#[tokio::test]
async fn enqueue_or_promote_lifts_a_pending_duplicate_and_a_running_ones_priority() {
    let (_d, db) = db();
    let s = sched(&db);
    let q = s.queue().clone();
    let later = Clock::now().unix_ms + 3_600_000;
    s.enqueue(NewJob::new("ladder:walk", 20_000, json!({})).dedupe("w"))
        .await
        .unwrap();
    let mut queued = NewJob::new("aggregate:analytics", 30_000, json!({})).dedupe("kr:Q");
    queued.run_after = Some(later);
    let slow = s.enqueue(queued).await.unwrap();

    // The queued rebuild moves up and becomes ready now: no second row.
    let fast = q
        .enqueue_or_promote(NewJob::new("aggregate:analytics", 0, json!({})).dedupe("kr:Q"))
        .await
        .unwrap();
    assert!(!fast.created);
    assert_eq!(fast.id, slow.id);
    let claimed = s.claim(Clock::now().unix_ms).await.unwrap().unwrap();
    assert_eq!((claimed.id.as_str(), claimed.priority), (slow.id.as_str(), 0));

    // Running: no second row, and only its priority can change (AVL-12), so
    // what it does after this turn queues at the asked priority. Its state,
    // `run_after`, attempts and payload are the running turn's.
    let running_before = state(&db, &slow.id).await;
    assert!(
        !q.enqueue_or_promote(NewJob::new("aggregate:analytics", 0, json!({})).dedupe("kr:Q"))
            .await
            .unwrap()
            .created
    );
    assert_eq!(state(&db, &slow.id).await, running_before);
    // A looser request never lowers a row, pending or running.
    assert!(
        !q.enqueue_or_promote(NewJob::new("aggregate:analytics", 30_000, json!({})).dedupe("kr:Q"))
            .await
            .unwrap()
            .created
    );
    let walk = q
        .enqueue_or_promote(NewJob::new("ladder:walk", 30_000, json!({})).dedupe("w"))
        .await
        .unwrap();
    assert!(!walk.created);
    let rows = db
        .read(|c| {
            let mut st = c.prepare("SELECT kind, state, priority FROM jobs ORDER BY kind")?;
            let rows = st
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, DbError>(rows)
        })
        .await
        .unwrap();
    assert_eq!(
        rows,
        vec![
            ("aggregate:analytics".into(), "running".into(), 0),
            ("ladder:walk".into(), "pending".into(), 20_000),
        ]
    );

    // A running row asked for at a higher priority: the priority alone moves.
    let walking = s.claim(Clock::now().unix_ms).await.unwrap().unwrap();
    assert_eq!(
        (walking.id.as_str(), walking.priority),
        (walk.id.as_str(), 20_000)
    );
    let before = state(&db, &walk.id).await;
    let mut sooner = NewJob::new("ladder:walk", 100, json!({"other": true})).dedupe("w");
    sooner.run_after = Some(1);
    assert!(!q.enqueue_or_promote(sooner).await.unwrap().created);
    assert_eq!(
        state(&db, &walk.id).await,
        before,
        "state, attempts, run_after and error are the run's"
    );
    let id = walk.id.clone();
    let (priority, payload): (i64, String) = db
        .read(move |c| {
            c.query_row("SELECT priority, payload FROM jobs WHERE id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map_err(DbError::from)
        })
        .await
        .unwrap();
    assert_eq!((priority, payload.as_str()), (100, "{}"));
    // And it holds through a yield: the next claim is at the lifted priority.
    let yielded = Err(JobError::Yield {
        retry_at: Clock::now().unix_ms,
        payload: None,
    });
    s.finish(&walking, &yielded, Clock::now().unix_ms).await.unwrap();
    let again = s.claim(Clock::now().unix_ms).await.unwrap().unwrap();
    assert_eq!((again.id.as_str(), again.priority), (walk.id.as_str(), 100));

    // No duplicate: queued fresh.
    assert!(
        q.enqueue_or_promote(NewJob::new("aggregate:analytics", 0, json!({})).dedupe("na1:Q"))
            .await
            .unwrap()
            .created
    );
}

// ── AVL-12: a recompute moves a running rebuild up ──────────────────────────

/// The lift on a running row is its priority alone, and it is kept by
/// whatever puts the row back to `pending`: a backoff (`Retry`, its
/// `run_after` in the future) and a boot's `recover` (AVL-12; review of
/// #277).
#[tokio::test]
async fn a_lifted_running_row_keeps_its_priority_through_a_retry_and_a_recovery() {
    let (_d, db) = db();
    let s = sched(&db);
    let q = s.queue().clone();
    let priority_of = |id: String| {
        let db = db.clone();
        async move {
            db.read(move |c| {
                c.query_row("SELECT state, priority FROM jobs WHERE id = ?1", [id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .map_err(DbError::from)
            })
            .await
            .unwrap()
        }
    };
    let lift = |key: &'static str| {
        let q = q.clone();
        async move {
            assert!(
                !q.enqueue_or_promote(NewJob::new("aggregate:analytics", 0, json!({})).dedupe(key))
                    .await
                    .unwrap()
                    .created
            );
        }
    };

    // A backoff: pending again, not before its `run_after`, still at 0.
    s.enqueue(NewJob::new("aggregate:analytics", 30_000, json!({})).dedupe("kr:Q"))
        .await
        .unwrap();
    let retried = s.claim(Clock::now().unix_ms).await.unwrap().unwrap();
    assert_eq!(retried.priority, 30_000);
    lift("kr:Q").await;
    let now = Clock::now().unix_ms;
    s.finish(&retried, &Err(JobError::Retry("Riot down".into())), now)
        .await
        .unwrap();
    let (st, attempts, run_after, _) = state(&db, &retried.id).await;
    assert_eq!((st.as_str(), attempts), ("pending", 1));
    assert!(run_after > now, "backed off: {run_after} <= {now}");
    assert_eq!(priority_of(retried.id.clone()).await, ("pending".into(), 0));

    // A process that died mid-turn: `recover` puts it back at 0 too.
    s.enqueue(NewJob::new("aggregate:analytics", 30_000, json!({})).dedupe("na1:Q"))
        .await
        .unwrap();
    let interrupted = s.claim(Clock::now().unix_ms).await.unwrap().unwrap();
    assert_eq!(interrupted.priority, 30_000);
    lift("na1:Q").await;
    assert_eq!(s.recover().await.unwrap().requeued, 1);
    assert_eq!(priority_of(interrupted.id.clone()).await, ("pending".into(), 0));
    let again = s.claim(Clock::now().unix_ms).await.unwrap().unwrap();
    assert_eq!((again.id.as_str(), again.priority), (interrupted.id.as_str(), 0));
}

/// What each run of a job saw: its kind, priority and payload.
type Seen = Arc<std::sync::Mutex<Vec<(String, i64, serde_json::Value)>>>;

/// A rebuild in turns: its first turn waits to be released, then yields with
/// its progress in the payload, as `aggregate:analytics` does; its second
/// finishes.
struct InTurns {
    seen: Seen,
    in_turn: Arc<Notify>,
    release: Arc<Notify>,
}

impl Handler for InTurns {
    fn run<'a>(&'a self, job: &'a Job) -> futures_util::future::BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let payload: serde_json::Value = job.payload()?;
            let first = payload.get("rebuild").is_none();
            self.seen
                .lock()
                .unwrap()
                .push((job.kind.clone(), job.priority, payload.clone()));
            if !first {
                return Ok(());
            }
            self.in_turn.notify_one();
            self.release.notified().await;
            let mut next = payload;
            next["rebuild"] = json!({"patch": 1, "step": 2});
            Err(JobError::Yield {
                retry_at: Clock::now().unix_ms,
                payload: Some(next.to_string()),
            })
        })
    }
}

struct Records(Seen);

impl Handler for Records {
    fn run<'a>(&'a self, job: &'a Job) -> futures_util::future::BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .push((job.kind.clone(), job.priority, json!(null)));
            Ok(())
        })
    }
}

/// `POST /v1/admin/analytics/recompute` while the ladder's rebuild is in a
/// turn, which is nearly always: a production turn is one transaction of
/// seconds and the row is `pending` only between turns. The recompute lifts
/// the running row's priority, so its next turn is claimed at priority 0,
/// ahead of the work queued in front of it, with the progress its turn saved.
#[tokio::test]
async fn a_recompute_moves_a_running_rebuild_up_from_its_next_turn() {
    let (_d, db) = db();
    let seen = Seen::default();
    let (in_turn, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let rebuild = InTurns {
        seen: Arc::clone(&seen),
        in_turn: Arc::clone(&in_turn),
        release: Arc::clone(&release),
    };
    let s = Scheduler::new(
        db.clone(),
        Registry::new()
            .with("aggregate:analytics", rebuild)
            .with("ladder:walk", Records(Arc::clone(&seen))),
    );
    // The tick's rebuild, at its usual priority, and a crawl's work queued
    // ahead of it once the rebuild's first turn is under way.
    let queued = crate::jobs::analytics::enqueue_aggregate(s.queue(), "kr", "RANKED_SOLO_5x5")
        .await
        .unwrap();
    let workers = s.start(1);
    tokio::time::timeout(Duration::from_secs(10), in_turn.notified())
        .await
        .expect("the rebuild's first turn began");
    s.enqueue(NewJob::new("ladder:walk", 20_000, json!({})))
        .await
        .unwrap();

    let asked = crate::jobs::analytics::enqueue_aggregate_now(s.queue(), "kr", "RANKED_SOLO_5x5")
        .await
        .unwrap();
    assert_eq!((asked.id.as_str(), asked.created), (queued.id.as_str(), false));
    let (state_now, attempts, ..) = state(&db, &queued.id).await;
    assert_eq!((state_now.as_str(), attempts), ("running", 1), "the turn goes on");

    release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), async {
        while seen.lock().unwrap().len() < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the second turn and the walk ran");
    workers.shutdown(Duration::from_secs(1)).await;

    let ladder = json!({"platform": "kr", "queue": "RANKED_SOLO_5x5"});
    let mut resumed = ladder.clone();
    resumed["rebuild"] = json!({"patch": 1, "step": 2});
    assert_eq!(
        *seen.lock().unwrap(),
        [
            ("aggregate:analytics".to_string(), 30_000, ladder),
            // Ahead of the walk, at the recompute's priority, where it stopped.
            ("aggregate:analytics".to_string(), 0, resumed),
            ("ladder:walk".to_string(), 20_000, json!(null)),
        ]
    );
}

// ── SCH-01: rate-limit-aware claims ─────────────────────────────────────────

mod lanes {
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::json;

    use super::*;
    use crate::riot::limiter::Limiter;
    use crate::riot::limiter::headers::LimitWindow;

    fn limited(db: &Db) -> (Scheduler, Arc<Limiter>) {
        let limiter = Arc::new(Limiter::new(0.8));
        (sched(db).with_limiter(Arc::clone(&limiter)), limiter)
    }

    /// `scope`'s app limit used up for two minutes.
    async fn fill(limiter: &Limiter, scope: &str) {
        limiter.configure_app(
            scope,
            &[LimitWindow {
                limit: 1,
                seconds: 120,
            }],
        );
        limiter
            .acquire(
                scope,
                "x",
                crate::riot::limiter::Priority::Interactive,
                Duration::ZERO,
            )
            .await
            .unwrap();
    }

    fn walk(platform: &str, division: &str) -> NewJob {
        NewJob::new(
            "ladder:walk",
            20_002,
            json!({"crawlId": "c", "platform": platform, "queue": "RANKED_SOLO_5x5", "tier": "DIAMOND", "division": division}),
        )
    }

    fn apex(platform: &str) -> NewJob {
        NewJob::new(
            "ladder:apex",
            20_002,
            json!({"crawlId": "c", "platform": platform, "queue": "RANKED_SOLO_5x5", "tier": "MASTER"}),
        )
    }

    fn rank_poll(platform: &str) -> NewJob {
        NewJob::new("poll:rank", 10_000, json!({"puuid": "p", "platform": platform}))
    }

    fn lane_of(job: &Job) -> String {
        let payload: serde_json::Value = serde_json::from_str(&job.payload).unwrap();
        payload["platform"].as_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn only_our_own_limiter_running_out_yields() {
        use crate::fetcher::FetchError;
        use crate::http::ApiError;
        use crate::riot::limiter::RateLimited;

        let at = tokio::time::Instant::now() + Duration::from_secs(30);
        let ours = FetchError::from(RateLimited { retry_at: at });
        assert_eq!(ours.api.code, crate::http::ErrorCode::RateLimited);
        match JobError::from_fetch(&ours) {
            JobError::Yield { retry_at, payload } => {
                let expect = Clock::now().unix_ms + 30_000;
                assert!((retry_at - expect).abs() < 1_000, "{retry_at} vs {expect}");
                assert_eq!(payload, None);
            }
            other => panic!("{other:?}"),
        }
        // Riot's own 429 (a service limit with no type) is a real failure:
        // retried with backoff, and it counts.
        let riot = FetchError::from(ApiError::rate_limited(5));
        assert!(matches!(JobError::from_fetch(&riot), JobError::Retry(_)));
    }

    #[tokio::test]
    async fn enqueue_stamps_the_lane_and_method() {
        let (_d, db) = db();
        let s = sched(&db);
        let id = s.enqueue(walk("na1", "I")).await.unwrap().id;
        let none = s
            .enqueue(NewJob::new("maintenance", 30_000, json!({})))
            .await
            .unwrap()
            .id;
        let read = |id: String| {
            db.read(move |c| {
                c.query_row("SELECT lane, method FROM jobs WHERE id = ?1", [id], |r| {
                    Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?))
                })
                .map_err(DbError::from)
            })
        };
        assert_eq!(
            read(id).await.unwrap(),
            (Some("na1".into()), Some("league.entriesByTier".into()))
        );
        assert_eq!(read(none).await.unwrap(), (None, None));
    }

    #[tokio::test]
    async fn a_blocked_lane_is_skipped_for_a_free_one_even_if_older() {
        let (_d, db) = db();
        let (s, limiter) = limited(&db);
        s.enqueue(walk("na1", "I")).await.unwrap();
        s.enqueue(walk("na1", "II")).await.unwrap();
        s.enqueue(walk("euw1", "I")).await.unwrap();
        fill(&limiter, "na1").await;

        let job = s.claim(i64::MAX).await.unwrap().unwrap();
        assert_eq!(lane_of(&job), "euw1");
        assert!(
            s.claim(i64::MAX).await.unwrap().is_none(),
            "na1's rows wait for its limit"
        );
    }

    #[tokio::test]
    async fn a_capped_method_blocks_only_its_own_jobs_on_the_lane() {
        let (_d, db) = db();
        let (s, limiter) = limited(&db);
        let capped = s.enqueue(walk("na1", "I")).await.unwrap().id;
        let other = s.enqueue(apex("na1")).await.unwrap().id;
        let elsewhere = s.enqueue(walk("euw1", "I")).await.unwrap().id;
        limiter.configure_method(
            "na1",
            "league.entriesByTier",
            &[LimitWindow {
                limit: 1,
                seconds: 120,
            }],
        );
        limiter
            .acquire(
                "na1",
                "league.entriesByTier",
                crate::riot::limiter::Priority::Interactive,
                Duration::ZERO,
            )
            .await
            .unwrap();

        // na1's app limit is free: its apex (another method) runs first,
        // though the capped walk is older and euw1 is just as idle.
        assert_eq!(s.claim(i64::MAX).await.unwrap().unwrap().id, other);
        assert_eq!(s.claim(i64::MAX).await.unwrap().unwrap().id, elsewhere);
        assert!(s.claim(i64::MAX).await.unwrap().is_none());
        assert_eq!(state(&db, &capped).await.0, "pending");
    }

    #[tokio::test]
    async fn a_free_lower_band_beats_a_blocked_higher_one_and_bands_still_rank() {
        let (_d, db) = db();
        let (s, limiter) = limited(&db);
        s.enqueue(rank_poll("kr")).await.unwrap();
        let walk_na1 = s.enqueue(walk("na1", "I")).await.unwrap().id;
        let poll_na1 = s.enqueue(rank_poll("na1")).await.unwrap().id;
        fill(&limiter, "kr").await;

        // The free 10 000 beats the free 20 000.
        assert_eq!(s.claim(i64::MAX).await.unwrap().unwrap().id, poll_na1);
        // Then the free 20 000 beats the blocked 10 000: a worker never idles
        // while there is work it can do.
        assert_eq!(s.claim(i64::MAX).await.unwrap().unwrap().id, walk_na1);
        assert!(s.claim(i64::MAX).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn the_first_claims_of_three_crawls_cover_all_three_platforms() {
        let (_d, db) = db();
        let s = sched(&db);
        let q = s.queue().clone();
        for platform in ["na1", "euw1", "kr"] {
            let req = crate::jobs::ladder::CrawlRequest {
                platform: platform.into(),
                queue: "RANKED_SOLO_5x5".into(),
                tier_floor: Some("DIAMOND".into()),
            };
            crate::jobs::ladder::start_crawl(&q, "s", "MASTER", &req)
                .await
                .unwrap();
        }
        let mut first: Vec<String> = Vec::new();
        for _ in 0..3 {
            first.push(lane_of(&s.claim(i64::MAX).await.unwrap().unwrap()));
        }
        first.sort();
        assert_eq!(first, ["euw1", "kr", "na1"], "na1's 7 legs were queued first");
        // Then each lane's second job, before any third.
        let mut next: Vec<String> = Vec::new();
        for _ in 0..3 {
            next.push(lane_of(&s.claim(i64::MAX).await.unwrap().unwrap()));
        }
        next.sort();
        assert_eq!(next, ["euw1", "kr", "na1"]);
    }

    #[tokio::test]
    async fn a_yield_returns_the_attempt_keeps_the_error_and_can_resume() {
        let (_d, db) = db();
        let s = sched(&db);
        let id = s.enqueue(walk("na1", "I")).await.unwrap().id;
        let job = s.claim(i64::MAX).await.unwrap().unwrap();
        s.finish(&job, &Err(JobError::Retry("boom".into())), 1)
            .await
            .unwrap();
        let job = s.claim(i64::MAX).await.unwrap().unwrap();
        assert_eq!(job.attempts, 2);

        let yielded = Err(JobError::Yield {
            retry_at: 5_000,
            payload: Some(r#"{"resume":true}"#.into()),
        });
        s.finish(&job, &yielded, 2).await.unwrap();
        assert_eq!(
            state(&db, &id).await,
            ("pending".into(), 1, 5_000, Some("boom".into()))
        );
        assert!(s.claim(4_999).await.unwrap().is_none(), "not before retry_at");
        let again = s.claim(5_000).await.unwrap().unwrap();
        assert_eq!(
            (again.attempts, again.payload.as_str()),
            (2, r#"{"resume":true}"#)
        );

        // Without a payload the job keeps its own; yields never use up attempts.
        for _ in 0..(MAX_ATTEMPTS * 2) {
            let yielded = Err(JobError::Yield {
                retry_at: 5_000,
                payload: None,
            });
            s.finish(&again, &yielded, 5_000).await.unwrap();
            s.claim(5_000).await.unwrap().unwrap();
        }
        assert_eq!(state(&db, &id).await.1, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_worker_sleeps_until_a_lane_frees_or_a_delayed_row_is_due() {
        let (_d, db) = db();
        let (s, limiter) = limited(&db);
        assert_eq!(s.idle_for().await, IDLE_POLL, "nothing to wait for");

        fill(&limiter, "na1").await;
        let blocked = s.idle_for().await;
        assert!(
            blocked > Duration::from_secs(119) && blocked <= Duration::from_secs(120),
            "{blocked:?}"
        );

        let mut soon = rank_poll("euw1");
        soon.run_after = Some(Clock::now().unix_ms + 2_000);
        s.enqueue(soon).await.unwrap();
        let due = s.idle_for().await;
        assert!(
            due > Duration::from_millis(1_000) && due <= Duration::from_millis(2_000),
            "{due:?}"
        );
    }

    #[tokio::test]
    async fn rows_queued_before_lanes_get_theirs_at_boot() {
        let (_d, db) = db();
        let s = sched(&db);
        let walk_id = s.enqueue(walk("kr", "I")).await.unwrap().id;
        let done_id = s.enqueue(apex("kr")).await.unwrap().id;
        s.enqueue(NewJob::new("maintenance", 30_000, json!({})))
            .await
            .unwrap();
        let ids = (walk_id.clone(), done_id.clone());
        db.write(move |c| {
            c.execute("UPDATE jobs SET lane = NULL, method = NULL", [])?;
            c.execute("UPDATE jobs SET state = 'done' WHERE id = ?1", [ids.1])?;
            Ok::<_, DbError>(())
        })
        .await
        .unwrap();
        assert_eq!(s.assign_lanes().await.unwrap(), 1, "pending riot work only");
        assert_eq!(s.assign_lanes().await.unwrap(), 0, "idempotent");
        let lane: Option<String> = db
            .read(move |c| {
                c.query_row("SELECT lane FROM jobs WHERE id = ?1", [walk_id], |r| r.get(0))
                    .map_err(DbError::from)
            })
            .await
            .unwrap();
        assert_eq!(lane.as_deref(), Some("kr"));
    }
}

#[test]
fn a_trace_says_how_each_run_ended() {
    let job = |attempts| Job {
        id: "J".into(),
        kind: "archive:match".into(),
        dedupe_key: None,
        priority: 100,
        payload: "{}".into(),
        attempts,
        run_after: 0,
    };
    assert_eq!(outcome_text(&job(1), &Ok(())), "done");
    let retry = Err(JobError::Retry("503".into()));
    assert_eq!(outcome_text(&job(1), &retry), "retry later: 503");
    assert_eq!(outcome_text(&job(MAX_ATTEMPTS), &retry), "failed: 503");
    let yielded = Err(JobError::Yield {
        retry_at: 1_760_000_000_000,
        payload: None,
    });
    assert_eq!(
        outcome_text(&job(1), &yielded),
        "yielded: no rate-limit room until 2025-10-09T08:53:20.000Z"
    );
}

/// `JOB_KIND_LIMITS` (OPS-06).
mod kind_limits {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    fn capped(db: &Db, limit: u32) -> Scheduler {
        let queue = Queue::new(db.clone())
            .with_kind_limits(BTreeMap::from([("aggregate:analytics".to_string(), limit)]));
        Scheduler::with_queue(queue, Registry::new())
    }

    /// As `POST /v1/admin/analytics/recompute` queues them: ahead of everything.
    fn rebuild(platform: &str) -> NewJob {
        let mut job = crate::jobs::analytics::aggregate_job(platform, "RANKED_SOLO_5x5");
        job.priority = 0;
        job
    }

    fn platform_of(job: &Job) -> String {
        job.payload::<serde_json::Value>().unwrap()["platform"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn a_capped_kind_waits_its_turn_and_other_kinds_run_meanwhile() {
        let (_d, db) = db();
        let s = capped(&db, 1);
        for p in ["oc1", "euw1", "na1", "kr"] {
            s.enqueue(rebuild(p)).await.unwrap();
        }
        s.enqueue(NewJob::new("names:backfill", 30_000, json!({})))
            .await
            .unwrap();
        s.enqueue(NewJob::new("archive:match", 100, json!({"matchId": "OC1_1"})))
            .await
            .unwrap();

        let first = s.claim(i64::MAX).await.unwrap().unwrap();
        assert_eq!(
            (first.kind.as_str(), platform_of(&first).as_str()),
            ("aggregate:analytics", "oc1")
        );
        // The other rebuilds outrank both, but one is running: the rest wait.
        let kinds: Vec<String> = [
            s.claim(i64::MAX).await.unwrap().unwrap(),
            s.claim(i64::MAX).await.unwrap().unwrap(),
        ]
        .into_iter()
        .map(|j| j.kind)
        .collect();
        assert_eq!(kinds, ["archive:match", "names:backfill"]);
        assert!(s.claim(i64::MAX).await.unwrap().is_none());

        // Each one done lets the next in, in the order they were queued.
        let mut order = vec![platform_of(&first)];
        let mut running = first;
        loop {
            s.finish(&running, &Ok(()), 1).await.unwrap();
            let Some(next) = s.claim(i64::MAX).await.unwrap() else {
                break;
            };
            assert!(s.claim(i64::MAX).await.unwrap().is_none(), "one at a time");
            order.push(platform_of(&next));
            running = next;
        }
        assert_eq!(order, ["oc1", "euw1", "na1", "kr"]);
    }

    #[tokio::test]
    async fn without_a_limit_a_kind_fills_every_claim_and_a_limit_of_two_allows_two() {
        let (_d, db) = db();
        let open = sched(&db);
        for p in ["oc1", "euw1", "na1"] {
            open.enqueue(rebuild(p)).await.unwrap();
        }
        for _ in 0..3 {
            assert!(open.claim(i64::MAX).await.unwrap().is_some());
        }

        let (_d, db) = super::db();
        let two = capped(&db, 2);
        for p in ["oc1", "euw1", "na1"] {
            two.enqueue(rebuild(p)).await.unwrap();
        }
        assert!(two.claim(i64::MAX).await.unwrap().is_some());
        assert!(two.claim(i64::MAX).await.unwrap().is_some());
        assert!(two.claim(i64::MAX).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn claims_racing_for_the_last_slot_take_it_once() {
        let (_d, db) = db();
        let s = capped(&db, 1);
        for p in ["oc1", "euw1", "na1", "kr"] {
            s.enqueue(rebuild(p)).await.unwrap();
        }
        let claims = futures_util::future::join_all((0..4).map(|_| s.claim(i64::MAX))).await;
        assert_eq!(claims.into_iter().filter(|c| matches!(c, Ok(Some(_)))).count(), 1);
    }

    #[tokio::test]
    async fn the_queue_view_names_the_kinds_waiting_for_a_slot() {
        let (_d, db) = db();
        let s = capped(&db, 1);
        for p in ["oc1", "euw1", "na1", "kr"] {
            s.enqueue(rebuild(p)).await.unwrap();
        }
        s.enqueue(NewJob::new("names:backfill", 30_000, json!({})))
            .await
            .unwrap();
        let now = Clock::now().unix_ms + 1_000;

        let v = s.queue().view(now, 10).await.unwrap();
        assert_eq!(
            (v.held_kinds.len(), v.held, v.ready),
            (0, 0, 5),
            "nothing runs yet"
        );

        s.claim(now).await.unwrap().unwrap();
        let v = s.queue().view(now, 10).await.unwrap();
        assert_eq!(v.running.len(), 1);
        assert_eq!(v.held_kinds, ["aggregate:analytics"]);
        assert_eq!((v.held, v.ready), (3, 4));
        assert_eq!(
            v.next.iter().filter(|r| r.kind == "aggregate:analytics").count(),
            3,
            "still listed, as pending"
        );
    }

    /// One rebuild running, a slow one, with four workers free.
    struct Slow {
        on: Arc<AtomicUsize>,
        most: Arc<AtomicUsize>,
        done: Arc<AtomicUsize>,
    }

    impl Handler for Slow {
        fn run<'a>(&'a self, _job: &'a Job) -> futures_util::future::BoxFuture<'a, Result<(), JobError>> {
            Box::pin(async move {
                let on = self.on.fetch_add(1, Ordering::SeqCst) + 1;
                self.most.fetch_max(on, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(30)).await;
                self.on.fetch_sub(1, Ordering::SeqCst);
                self.done.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn four_workers_run_four_rebuilds_one_after_another() {
        let (_d, db) = db();
        let (on, most, done) = (
            Arc::default(),
            Arc::<AtomicUsize>::default(),
            Arc::<AtomicUsize>::default(),
        );
        let slow = Slow {
            on,
            most: Arc::clone(&most),
            done: Arc::clone(&done),
        };
        let queue =
            Queue::new(db.clone()).with_kind_limits(BTreeMap::from([("aggregate:analytics".to_string(), 1)]));
        let s = Scheduler::with_queue(queue, Registry::new().with("aggregate:analytics", slow));
        for p in ["oc1", "euw1", "na1", "kr"] {
            s.enqueue(rebuild(p)).await.unwrap();
        }
        let workers = s.start(4);
        tokio::time::timeout(Duration::from_secs(10), async {
            while done.load(Ordering::SeqCst) < 4 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("all four rebuilds finish");
        workers.shutdown(Duration::from_secs(1)).await;
        assert_eq!(most.load(Ordering::SeqCst), 1);
    }
}

// ── AVL-10: a claim queued behind the job write shutdown interrupts ─────────

/// Holds the writer in a job write that runs for hours unless interrupted.
struct HoldsWriter(Db);

impl Handler for HoldsWriter {
    fn run<'a>(&'a self, _job: &'a Job) -> futures_util::future::BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            self.0
                .write(|c| {
                    c.query_row(
                        "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 100000000000)
                         SELECT count(*) FROM r",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                    .map_err(DbError::from)
                })
                .await
                .map(drop)
                .map_err(|e| JobError::Retry(e.to_string()))
        })
    }
}

struct Never;

impl Handler for Never {
    fn run<'a>(&'a self, job: &'a Job) -> futures_util::future::BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move { Err(JobError::Fail(format!("{} must not run", job.id))) })
    }
}

/// Until `ok` holds for the writer's status, 10 s at most.
async fn writer_reaches(db: &Db, what: &str, ok: impl Fn(&crate::db::WriterStatus) -> bool) {
    for _ in 0..1_000 {
        if ok(&db.writer_status()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the writer never reached: {what}");
}

/// A stop during a long job write: the other workers are parked in claims
/// queued behind it. Those claims are dropped with the interrupt, so the
/// jobs they would have taken stay `pending` with no attempt counted,
/// instead of `running` for a worker that is gone.
#[tokio::test]
async fn a_claim_queued_behind_an_interrupted_job_write_claims_nothing() {
    let (_d, db) = db();
    let s = Scheduler::new(
        db.clone(),
        Registry::new()
            .with("hold", HoldsWriter(db.clone()))
            .with("other", Never),
    );
    // Queued without the wake `Scheduler::enqueue` leaves behind: with it the
    // idle worker claims again at once and waits out A's write parked in a
    // claim stamped before B is due.
    let due = Clock::now().unix_ms + 1_000;
    let (a, b) = db
        .write(move |c| {
            let now = Clock::now().unix_ms;
            let a = enqueue_on(c, &NewJob::new("hold", 1, json!({})), now)?.id;
            // Due in a second, so the second worker claims it only once A
            // holds the writer.
            let mut later = NewJob::new("other", 1, json!({}));
            later.run_after = Some(due);
            let b = enqueue_on(c, &later, now)?.id;
            Ok::<_, DbError>((a, b))
        })
        .await
        .unwrap();

    let workers = s.start(2);
    writer_reaches(&db, "A's write executing", |w| w.busy() && w.progress_from_sqlite).await;
    // Only once B is due can a queued write be the second worker's claim of it.
    while Clock::now().unix_ms <= due {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    writer_reaches(&db, "the second worker's claim queued behind A's write", |w| {
        w.busy() && w.queued >= 1
    })
    .await;
    workers.shutdown(Duration::from_millis(200)).await;
    // Whatever was still queued has run or been dropped by now.
    db.write(|_| Ok::<_, DbError>(())).await.unwrap();

    let (state_a, attempts_a, ..) = state(&db, &a).await;
    assert_eq!(
        (state_a.as_str(), attempts_a),
        ("running", 1),
        "A was interrupted mid-run"
    );
    let (state_b, attempts_b, ..) = state(&db, &b).await;
    assert_eq!((state_b.as_str(), attempts_b), ("pending", 0), "B was never run");
}

/// The claim that was running, not queued, when its worker went: whatever it
/// claimed is put back as it was, the attempt not counted.
#[tokio::test]
async fn a_claim_whose_worker_is_gone_is_put_back() {
    let (_d, db) = db();
    let s = sched(&db);
    let id = s.enqueue(NewJob::new("other", 1, json!({}))).await.unwrap().id;
    // Two attempts behind it, as after two retries.
    let job = id.clone();
    db.write(move |c| {
        c.execute(
            "UPDATE jobs SET attempts = 2, error = 'earlier failure' WHERE id = ?1",
            [job],
        )
        .map_err(DbError::from)
    })
    .await
    .unwrap();
    let claimed = s.claim(i64::MAX).await.unwrap().unwrap();
    assert_eq!((claimed.id.as_str(), claimed.attempts), (id.as_str(), 3));
    let job = id.clone();
    let was_running = db
        .write(move |c| crate::db::store::unclaim(c, &job))
        .await
        .unwrap();
    assert!(was_running);
    let (state_now, attempts, run_after, error) = state(&db, &id).await;
    assert_eq!((state_now.as_str(), attempts), ("pending", 2));
    assert!(run_after <= Clock::now().unix_ms, "still due");
    assert_eq!(error.as_deref(), Some("earlier failure"), "its history is kept");
    let claimed_at: Option<i64> = db
        .read({
            let id = id.clone();
            move |c| {
                c.query_row("SELECT claimed_at FROM jobs WHERE id = ?1", [id], |r| r.get(0))
                    .map_err(DbError::from)
            }
        })
        .await
        .unwrap();
    assert_eq!(claimed_at, None);
    // Only a `running` row is touched: a second undo, or one for a row that
    // has moved on, changes nothing.
    let job = id.clone();
    assert!(
        !db.write(move |c| crate::db::store::unclaim(c, &job))
            .await
            .unwrap()
    );
    assert_eq!(s.claim(i64::MAX).await.unwrap().unwrap().attempts, 3);
}

/// A worker aborted while its claim waits behind a write that is not a job's
/// (so no interrupt drops it): the claim finds its worker gone and claims
/// nothing.
#[tokio::test]
async fn a_claim_whose_worker_left_while_it_queued_claims_nothing() {
    let (_d, db) = db();
    let s = sched(&db);
    let id = s.enqueue(NewJob::new("other", 1, json!({}))).await.unwrap().id;
    let (release, held) = std::sync::mpsc::channel::<()>();
    let holder = tokio::spawn({
        let db = db.clone();
        async move {
            db.write(move |_| {
                let _ = held.recv();
                Ok::<_, DbError>(())
            })
            .await
        }
    });
    writer_reaches(&db, "the holder running", crate::db::WriterStatus::busy).await;
    let claim = tokio::spawn({
        let s = s.clone();
        async move { s.claim(i64::MAX).await }
    });
    writer_reaches(&db, "the claim queued", |w| w.queued >= 1).await;
    claim.abort();
    assert!(claim.await.unwrap_err().is_cancelled());
    release.send(()).unwrap();
    holder.await.unwrap().unwrap();
    db.write(|_| Ok::<_, DbError>(())).await.unwrap();
    let (state_now, attempts, ..) = state(&db, &id).await;
    assert_eq!((state_now.as_str(), attempts), ("pending", 0));
}

// ── DSK-10: bulk work waits while the disk is low ───────────────────────────

mod disk_guard {
    use std::collections::BTreeSet;

    use super::*;
    use crate::db::disk::{DiskGuard, RESUME_MARGIN};
    use crate::jobs::ladder::order;
    use crate::jobs::{kinds, priority};

    const MIB: u64 = 1024 * 1024;

    fn guarded(db: &Db, guard: &DiskGuard) -> Scheduler {
        sched(db).with_disk_guard(guard.clone())
    }

    /// One row per kind at its producers' priority, plus `archive:match` at
    /// every priority it is queued at. Returns `(label, id)` pairs.
    async fn seed(s: &Scheduler) -> Vec<(String, String)> {
        let p = json!({"puuid": "p", "platform": "na1"});
        let m = |n: u32| json!({"matchId": format!("NA1_{n}")});
        let mut rows: Vec<(String, NewJob)> = Vec::new();
        for kind in kinds::ALL {
            let (priority, payload) = match *kind {
                kinds::POLL_LIVE | kinds::POLL_RANK | kinds::POLL_MATCHES => (priority::POLL, p.clone()),
                kinds::ARCHIVE_MATCH => (priority::INTERACTIVE, m(1)),
                kinds::BACKFILL_PLAYER => (priority::BACKFILL, p.clone()),
                kinds::LADDER_CRAWL => (order::CRAWL, json!({})),
                kinds::LADDER_APEX => (order::APEX, json!({"platform": "na1", "tier": "MASTER"})),
                kinds::LADDER_WALK => (order::WALK, json!({"platform": "na1", "tier": "DIAMOND"})),
                kinds::LADDER_COLLECT => (order::COLLECT, p.clone()),
                kinds::LADDER_ARCHIVE => (order::ARCHIVE, json!({})),
                kinds::RANKS_LOOKUP => (order::RANKS, p.clone()),
                kinds::NAMES_BACKFILL => (priority::BACKFILL, json!({})),
                kinds::TIMELINES_BACKFILL => (priority::TIMELINE_BACKFILL, json!({"region": "americas"})),
                // Lane-less kinds: they run only because they have no lane, so the
                // cut-off cannot reach them. If a kind gains a lane, give it a laned
                // payload here and classify it in the expected sets below.
                _ => (priority::MAINTENANCE, json!({})),
            };
            rows.push((kind.to_string(), NewJob::new(kind, priority, payload)));
        }
        for (label, prio, n) in [
            ("archive:match depth", priority::ARCHIVE_DEPTH + 3, 2),
            ("archive:match crawl", order::MATCH, 3),
            ("archive:match catch-up", priority::CATCH_UP, 4),
        ] {
            rows.push((label.into(), NewJob::new(kinds::ARCHIVE_MATCH, prio, m(n))));
        }
        let mut ids = Vec::new();
        for (label, job) in rows {
            ids.push((label, s.enqueue(job).await.unwrap().id));
        }
        ids
    }

    async fn claim_all(s: &Scheduler) -> BTreeSet<String> {
        let mut got = BTreeSet::new();
        while let Some(job) = s.claim(i64::MAX).await.unwrap() {
            got.insert(job.id);
        }
        got
    }

    /// Where a new kind gets classified: anything not named here keeps running.
    const PAUSED: &[&str] = &[
        kinds::LADDER_COLLECT,
        kinds::LADDER_ARCHIVE,
        kinds::RANKS_LOOKUP,
        kinds::TIMELINES_BACKFILL,
        "archive:match crawl",
        "archive:match catch-up",
    ];

    #[tokio::test]
    async fn a_low_disk_pauses_bulk_kinds_and_leaves_the_rest_running() {
        let (_d, db) = db();
        let guard = DiskGuard::new(10_240);
        let s = guarded(&db, &guard);
        let rows = seed(&s).await;
        guard.observe(MIB);
        assert!(guard.is_low());

        let claimed = claim_all(&s).await;
        for (label, id) in &rows {
            let (st, attempts, ..) = state(&db, id).await;
            if PAUSED.contains(&label.as_str()) {
                assert!(!claimed.contains(id), "{label} must wait");
                assert_eq!((st.as_str(), attempts), ("pending", 0), "{label}");
            } else {
                assert!(claimed.contains(id), "{label} must keep running");
            }
        }
        // Every kind is in the table: running or paused, none forgotten.
        for kind in kinds::ALL {
            assert!(rows.iter().any(|(l, _)| l == kind), "{kind} not seeded");
        }
        assert_eq!(claimed.len() + PAUSED.len(), rows.len());

        // The paused rows are claimed once the guard clears.
        guard.observe(10 * 1024 * MIB + RESUME_MARGIN + 1);
        assert!(!guard.is_low());
        assert_eq!(claim_all(&s).await.len(), PAUSED.len());
    }

    #[tokio::test]
    async fn the_band_between_the_threshold_and_the_margin_changes_nothing() {
        let (_d, db) = db();
        let guard = DiskGuard::new(10_240);
        let s = guarded(&db, &guard);
        let rows = seed(&s).await;
        guard.observe(MIB);
        let threshold = 10_240 * MIB;
        // Inside the band it stays low and the bulk rows stay unclaimed.
        guard.observe(threshold + RESUME_MARGIN / 2);
        assert!(guard.is_low());
        assert_eq!(claim_all(&s).await.len(), rows.len() - PAUSED.len());
        guard.observe(threshold + RESUME_MARGIN);
        assert!(guard.is_low());
        assert!(claim_all(&s).await.is_empty());
        // Above it, bulk resumes.
        guard.observe(threshold + RESUME_MARGIN + 1);
        assert_eq!(claim_all(&s).await.len(), PAUSED.len());
    }

    #[tokio::test]
    async fn a_promoted_archive_row_is_claimed_while_low() {
        let (_d, db) = db();
        let guard = DiskGuard::new(10_240);
        let s = guarded(&db, &guard);
        let bulk =
            || NewJob::new(kinds::ARCHIVE_MATCH, order::MATCH, json!({"matchId": "NA1_9"})).dedupe("NA1_9");
        let id = s.enqueue(bulk()).await.unwrap().id;
        guard.observe(MIB);
        assert!(s.claim(i64::MAX).await.unwrap().is_none());

        let mut asked = bulk();
        asked.priority = priority::INTERACTIVE;
        let promoted = s.queue().enqueue_or_promote(asked).await.unwrap();
        assert_eq!(promoted.id, id);
        assert_eq!(s.claim(i64::MAX).await.unwrap().unwrap().id, id);
    }

    #[tokio::test]
    async fn an_off_guard_never_pauses() {
        let (_d, db) = db();
        let guard = DiskGuard::new(0);
        let s = guarded(&db, &guard);
        let rows = seed(&s).await;
        guard.observe(0);
        assert!(!guard.is_low());
        assert_eq!(claim_all(&s).await.len(), rows.len());
    }

    #[tokio::test]
    async fn a_low_disk_caps_the_idle_sleep_at_the_poll_interval() {
        let (_d, db) = db();
        let guard = DiskGuard::new(10_240);
        let s = guarded(&db, &guard);
        let mut later = NewJob::new(kinds::MAINTENANCE, priority::MAINTENANCE, json!({}));
        later.run_after = Some(Clock::now().unix_ms + 3_600_000);
        s.enqueue(later).await.unwrap();
        assert!(
            s.idle_for().await > IDLE_POLL,
            "not low: sleeps until the row is due"
        );
        guard.observe(MIB);
        assert!(s.idle_for().await <= IDLE_POLL);
    }
}
