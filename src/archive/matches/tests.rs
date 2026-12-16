#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;

/// A real ranked solo match (tests/fixtures/replay, recorded in P3-06).
const MATCH: &[u8] = include_bytes!("../../../tests/fixtures/replay/cold-lookup/06-match.byId.body");
const MATCH_ID: &str = "KR_8393343196";
const SCOPE: &str = "abcd1234";

fn db() -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("riot-proxy.db"), 2).unwrap();
    (dir, db)
}

#[test]
fn extracts_patch_queue_and_end_from_a_real_match() {
    assert_eq!(
        extract(MATCH).unwrap(),
        MatchMeta {
            patch: "16.19".into(),
            queue_id: 420,
            game_end_ms: 1_790_247_623_902,
            game_duration_s: Some(1682),
        }
    );
}

#[test]
fn refuses_bodies_missing_an_indexed_column() {
    for body in [
        &b"not json"[..],
        br#"{"metadata":{}}"#,
        br#"{"info":{"queueId":420,"gameEndTimestamp":1}}"#,
        br#"{"info":{"gameVersion":"14","queueId":420,"gameEndTimestamp":1}}"#,
        br#"{"info":{"gameVersion":"14.18.1","gameEndTimestamp":1}}"#,
        br#"{"info":{"gameVersion":"14.18.1","queueId":420}}"#,
    ] {
        assert!(
            matches!(extract(body), Err(ArchiveError::NotAMatch(_))),
            "{}",
            String::from_utf8_lossy(body)
        );
    }
}

#[tokio::test]
async fn round_trip_is_byte_identical_and_compressed() {
    let (_dir, db) = db();
    assert_eq!(get(&db, MATCH_ID).await.unwrap(), None);
    put(&db, MATCH_ID, "asia", SCOPE, Bytes::from_static(MATCH), 1_000)
        .await
        .unwrap();
    assert_eq!(get(&db, MATCH_ID).await.unwrap().unwrap().as_ref(), MATCH);

    let (region, patch, queue, end, size, stored, at): (String, String, i64, i64, i64, i64, i64) = db
        .read(|c| {
            c.query_row(
                "SELECT region, patch, queue_id, game_end_ms, body_size, length(body_zstd), archived_at FROM matches",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .map_err(DbError::from)
        })
        .await
        .unwrap();
    assert_eq!(
        (region.as_str(), patch.as_str(), queue, end, at),
        ("asia", "16.19", 420, 1_790_247_623_902, 1_000)
    );
    assert_eq!(size, MATCH.len() as i64);
    assert!(
        stored * 4 < MATCH.len() as i64,
        "zstd shrinks a match well: {stored} of {}",
        MATCH.len()
    );
}

#[tokio::test]
async fn the_game_length_is_stored_in_seconds() {
    let (_dir, db) = db();
    put(&db, MATCH_ID, "asia", SCOPE, Bytes::from_static(MATCH), 1)
        .await
        .unwrap();
    let secs: Option<i64> = db
        .read(|c| {
            c.query_row("SELECT game_duration FROM matches", [], |r| r.get(0))
                .map_err(DbError::from)
        })
        .await
        .unwrap();
    assert_eq!(secs, Some(1682));
}

#[tokio::test]
async fn archiving_twice_is_idempotent() {
    let (_dir, db) = db();
    put(&db, MATCH_ID, "asia", SCOPE, Bytes::from_static(MATCH), 1_000)
        .await
        .unwrap();
    put(&db, MATCH_ID, "asia", SCOPE, Bytes::from_static(MATCH), 2_000)
        .await
        .unwrap();
    let (n, at): (i64, i64) = db
        .read(|c| {
            c.query_row("SELECT count(*), max(archived_at) FROM matches", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map_err(DbError::from)
        })
        .await
        .unwrap();
    assert_eq!((n, at), (1, 2_000));
    assert_eq!(get(&db, MATCH_ID).await.unwrap().unwrap().as_ref(), MATCH);
}

#[tokio::test]
async fn a_body_that_is_not_a_match_is_not_archived() {
    let (_dir, db) = db();
    assert!(
        put(&db, "EUW1_1", "europe", SCOPE, Bytes::from_static(b"{}"), 1)
            .await
            .is_err()
    );
    assert_eq!(get(&db, "EUW1_1").await.unwrap(), None);
}

#[tokio::test]
async fn filter_unarchived_keeps_order_and_spans_chunks() {
    let (_dir, db) = db();
    assert!(filter_unarchived(&db, &[]).await.unwrap().is_empty());
    put(&db, MATCH_ID, "asia", SCOPE, Bytes::from_static(MATCH), 1)
        .await
        .unwrap();

    let mut ids: Vec<String> = (0..1_200).map(|i| format!("KR_{i}")).collect();
    ids.insert(700, MATCH_ID.to_string());
    ids.insert(3, MATCH_ID.to_string());
    let left = filter_unarchived(&db, &ids).await.unwrap();
    let expected: Vec<String> = (0..1_200).map(|i| format!("KR_{i}")).collect();
    assert_eq!(left, expected);
}

/// TL-01: a timeline that arrives before its match is kept, and so is the
/// match after it; storing either again changes nothing.
#[tokio::test]
async fn a_timeline_is_stored_before_its_match() {
    let (_dir, db) = db();
    let timeline = Bytes::from_static(br#"{"info":{"frames":[]}}"#);
    put_timeline(&db, MATCH_ID, timeline.clone()).await.unwrap();
    assert_eq!(get_timeline(&db, MATCH_ID).await.unwrap(), Some(timeline.clone()));
    assert_eq!(get(&db, MATCH_ID).await.unwrap(), None, "no match yet");

    put(&db, MATCH_ID, "asia", SCOPE, Bytes::from_static(MATCH), 1)
        .await
        .unwrap();
    put_timeline(&db, MATCH_ID, timeline.clone()).await.unwrap();
    assert_eq!(get_timeline(&db, MATCH_ID).await.unwrap(), Some(timeline));
    assert_eq!(
        get(&db, MATCH_ID).await.unwrap().as_deref(),
        Some(MATCH),
        "the match is stored after its timeline"
    );
    assert_eq!(stats(&db).await.unwrap().timelines, 1, "idempotent");
}

async fn facts_rows(db: &Db) -> Vec<(String, String, i64)> {
    db.read(|c| {
        let mut s =
            c.prepare("SELECT key_scope, puuid, facts_version FROM match_facts ORDER BY match_id, puuid")?;
        let rows = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(DbError::from)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn archiving_writes_the_facts_once_per_participant() {
    let (_dir, db) = db();
    put(&db, MATCH_ID, "asia", SCOPE, Bytes::from_static(MATCH), 1)
        .await
        .unwrap();
    put(&db, MATCH_ID, "asia", SCOPE, Bytes::from_static(MATCH), 2)
        .await
        .unwrap();
    let rows = facts_rows(&db).await;
    let mut expected: Vec<_> = facts::extract(MATCH)
        .unwrap()
        .into_iter()
        .map(|f| (SCOPE.to_string(), f.puuid, facts::FACTS_VERSION))
        .collect();
    // Read in key order (the table is WITHOUT ROWID since V0021).
    expected.sort();
    assert_eq!(rows, expected);
}

#[tokio::test]
async fn a_match_whose_facts_cannot_be_read_is_still_archived() {
    let (_dir, db) = db();
    let body = br#"{"info":{"gameVersion":"14.1.1","queueId":420,"gameEndTimestamp":1,"participants":"x"}}"#;
    put(&db, "EUW1_1", "europe", SCOPE, Bytes::from_static(body), 1)
        .await
        .unwrap();
    assert_eq!(get(&db, "EUW1_1").await.unwrap().unwrap().as_ref(), body);
    assert!(facts_rows(&db).await.is_empty());
}

#[tokio::test]
async fn get_many_returns_only_the_archived_ones() {
    let (_dir, db) = db();
    assert!(get_many(&db, &[]).await.unwrap().is_empty());
    put(&db, MATCH_ID, "asia", SCOPE, Bytes::from_static(MATCH), 1)
        .await
        .unwrap();
    let found = get_many(&db, &[MATCH_ID.to_string(), "KR_1".to_string()])
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[MATCH_ID].as_ref(), MATCH);
}

#[tokio::test]
async fn stats_count_matches_timelines_and_bytes() {
    let (_dir, db) = db();
    assert_eq!(stats(&db).await.unwrap(), Stats::default());
    put(&db, MATCH_ID, "asia", SCOPE, Bytes::from_static(MATCH), 1)
        .await
        .unwrap();
    put_timeline(&db, MATCH_ID, Bytes::from_static(b"{}"))
        .await
        .unwrap();
    let s = stats(&db).await.unwrap();
    assert_eq!((s.matches, s.timelines, s.raw_bytes), (1, 1, MATCH.len() as i64));
    assert!(s.stored_bytes > 0 && s.stored_bytes < s.raw_bytes);
}

/// `n` matches with rowids 1..=n whose bodies are `body_len`-byte blobs: one
/// in four packed, one in four offloaded (body X''), the rest local.
fn seed_matches(n: i64, body_len: i64) -> String {
    format!(
        "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < {n})
         INSERT INTO matches (match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size, archived_at, packed_at, offloaded_at)
         SELECT 'M' || i, 'asia', '16.19', 420, i, CASE WHEN i % 4 = 2 THEN x'' ELSE zeroblob({body_len} + i % 50) END,
                {body_len} * 4 + i, i,
                CASE WHEN i % 4 IN (1, 2) THEN 1 END, CASE WHEN i % 4 = 2 THEN 1 END
         FROM s;"
    )
}

/// What `stats` summed before DSK-08: the three statements on one connection.
async fn single_statement_sums(db: &Db) -> (i64, i64, i64) {
    db.read(|c| {
        Ok::<_, ArchiveError>(c.query_row(
            "SELECT count(*), coalesce(sum(length(body_zstd)), 0), coalesce(sum(body_size), 0) FROM matches",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn the_chunked_stats_equal_the_single_statements() {
    // Fewer rows than a chunk, an exact multiple, none, and gaps in the rowids.
    for (n, gaps) in [
        (0, false),
        (7, false),
        (20, false),
        (40, false),
        (37, true),
        (60, true),
    ] {
        let (_dir, db) = db();
        db.write(move |c| {
            c.execute_batch(&seed_matches(n, 100))?;
            if gaps {
                c.execute_batch("DELETE FROM matches WHERE rowid % 7 = 0 OR rowid IN (1, 2)")?;
            }
            c.execute_batch(
                "INSERT INTO timelines (match_id, body_zstd, packed_at)
                   SELECT match_id, x'28b52ffd', CASE WHEN rowid % 2 = 0 THEN 1 END FROM matches WHERE rowid % 3 = 0;
                 INSERT INTO body_packs (pack_id, kind, bytes, bodies, live_bytes, sha256, created_at)
                   VALUES ('p1', 'match', 500, 3, 400, x'00', 1), ('p2', 'match', 70, 1, 0, x'00', 2);",
            )?;
            Ok::<_, DbError>(())
        })
        .await
        .unwrap();

        let (rows, stored, raw) = single_statement_sums(&db).await;
        let whole = stats(&db).await.unwrap();
        for chunk in [1, 3, 10, 20] {
            let s = stats_chunked(&db, chunk).await.unwrap();
            assert_eq!(s, whole, "n={n} gaps={gaps} chunk={chunk}");
            assert_eq!(
                (s.matches, s.stored_bytes, s.raw_bytes),
                (rows, stored, raw),
                "n={n} chunk={chunk}"
            );
        }
        assert_eq!(
            (whole.packs, whole.pack_bytes, whole.pack_live_bytes),
            (2, 570, 400)
        );
        let timelines: i64 = db
            .read(|c| Ok::<_, DbError>(c.query_row("SELECT count(*) FROM timelines", [], |r| r.get(0))?))
            .await
            .unwrap();
        assert_eq!(whole.timelines, timelines);
        let b = whole.match_bodies;
        assert_eq!(b.local + b.packed + b.offloaded, rows, "n={n}");
        if n >= 20 && !gaps {
            assert!(b.local > 0 && b.packed > 0 && b.offloaded > 0, "{b:?}");
        }
    }
}

#[tokio::test]
async fn the_stats_reads_use_the_indexes_that_keep_them_short() {
    let (_dir, db) = db();
    let plan = |sql: &'static str, binds: usize| {
        let db = db.clone();
        async move {
            db.read(move |c| {
                let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter([0, 10].into_iter().take(binds)), |r| {
                        r.get::<_, String>(3)
                    })?;
                Ok::<_, DbError>(rows.collect::<Result<Vec<_>, _>>()?.join(" | "))
            })
            .await
            .unwrap()
        }
    };
    // The timeline count stays on the primary-key index and never opens the table.
    let timelines = plan(TIMELINE_COUNT_SQL, 0).await;
    assert!(timelines.contains("COVERING INDEX"), "{timelines}");
    // A chunk seeks by rowid; it never scans the table from the start.
    let chunk = plan(MATCH_SUMS_SQL, 2).await;
    assert!(
        chunk.contains("SEARCH matches USING INTEGER PRIMARY KEY"),
        "{chunk}"
    );
}

/// DSK-08 timing: the longest single `Db::read` of the byte-sum pass, as one
/// statement and in chunks. `cargo test --lib archive::matches::tests::stats_read_timing -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "timing, seeds ~200 MB"]
async fn stats_read_timing() {
    const ROWS: i64 = 100_000;
    let (dir, db) = db();
    db.write(|c| Ok::<_, DbError>(c.execute_batch(&seed_matches(ROWS, 2_000))?))
        .await
        .unwrap();
    db.write(|c| Ok::<_, DbError>(c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?))
        .await
        .unwrap();

    let started = std::time::Instant::now();
    let single = single_statement_sums(&db).await;
    let before = started.elapsed();

    let (mut after, mut reads, mut last, mut sums) = (std::time::Duration::ZERO, 0, 0i64, (0, 0, 0));
    loop {
        let started = std::time::Instant::now();
        let (n, s, r, max) = db
            .read(move |c| {
                Ok::<_, DbError>(
                    c.query_row(MATCH_SUMS_SQL, rusqlite::params![last, STATS_CHUNK], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, Option<i64>>(3)?,
                        ))
                    })?,
                )
            })
            .await
            .unwrap();
        after = after.max(started.elapsed());
        reads += 1;
        sums = (sums.0 + n, sums.1 + s, sums.2 + r);
        match max {
            Some(m) if n >= STATS_CHUNK => last = m,
            _ => break,
        }
    }
    assert_eq!(sums, single);
    println!(
        "DSK-08 stats timing, {ROWS} matches, db {} MB: longest single read before {before:?}, after {after:?} ({reads} reads of {STATS_CHUNK} rows)",
        std::fs::metadata(dir.path().join("riot-proxy.db")).unwrap().len() / 1_000_000
    );
}
