use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rusqlite::types::Value;
use rusqlite::{OptionalExtension, params};

use super::*;
use crate::archive::facts::{self, Fact};
use crate::archive::matches::{self, ZSTD_LEVEL};

fn open_temp(readers: usize) -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Db::open(&dir.path().join("nested/riot-proxy.db"), readers).expect("open");
    (dir, db)
}

fn pragma(conn: &Connection, name: &str) -> rusqlite::Result<String> {
    conn.query_row(&format!("PRAGMA {name}"), [], |r| {
        r.get::<_, rusqlite::types::Value>(0).map(|v| match v {
            rusqlite::types::Value::Integer(i) => i.to_string(),
            rusqlite::types::Value::Text(t) => t,
            other => format!("{other:?}"),
        })
    })
}

#[tokio::test]
async fn writer_has_every_design_04_pragma() {
    let (_dir, db) = open_temp(1);
    let got: Vec<(String, String)> = db
        .write(|c| {
            [
                "journal_mode",
                "synchronous",
                "busy_timeout",
                "foreign_keys",
                "cache_size",
                "mmap_size",
                "temp_store",
                "wal_autocheckpoint",
                "journal_size_limit",
            ]
            .iter()
            .map(|p| Ok((p.to_string(), pragma(c, p)?)))
            .collect::<Result<_, DbError>>()
        })
        .await
        .expect("pragmas");
    let expected = [
        ("journal_mode", "wal"),
        ("synchronous", "1"), // NORMAL
        ("busy_timeout", "5000"),
        ("foreign_keys", "1"),
        ("cache_size", "-65536"),
        ("mmap_size", "268435456"),
        ("temp_store", "2"), // MEMORY
        ("wal_autocheckpoint", "1000"),
        ("journal_size_limit", "268435456"), // WAL_SIZE_LIMIT_MB's 256 (DSK-08)
    ];
    let expected: Vec<(String, String)> = expected
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    assert_eq!(got, expected);
}

fn open_limited(limit: Option<u64>) -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Db::open_with(
        &dir.path().join("riot-proxy.db"),
        1,
        DbOptions {
            wal_size_limit: limit,
        },
    )
    .expect("open");
    (dir, db)
}

/// DSK-08: the writer's `journal_size_limit` is the configured bytes, and no
/// limit is -1: SQLite's 0 would cut the WAL to nothing after every reset.
#[tokio::test]
async fn the_writers_journal_size_limit_is_the_configured_bytes_and_none_is_minus_one() {
    for (limit, want) in [
        (Some(1_048_576), "1048576"),
        (Some(65_536 * 1_048_576), "68719476736"),
        (None, "-1"),
    ] {
        let (_dir, db) = open_limited(limit);
        let got = db
            .write(|c| Ok::<_, DbError>(pragma(c, "journal_size_limit")?))
            .await
            .unwrap();
        assert_eq!(got, want, "{limit:?}");
    }
}

/// Write `mib` MiB of blobs in one transaction.
fn burst(c: &Connection, mib: usize) -> Result<(), DbError> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS burst (b BLOB)")?;
    let tx = c.unchecked_transaction()?;
    for _ in 0..mib {
        tx.execute("INSERT INTO burst VALUES (zeroblob(1048576))", [])?;
    }
    tx.commit()?;
    Ok(())
}

/// The size of the `-wal` file after a burst of 16 MiB, a RESTART checkpoint
/// with no reader open, and one small commit (the commit after a reset is
/// what applies the limit; TRUNCATE would zero the file whatever the limit).
async fn wal_after_burst_and_restart(limit: Option<u64>) -> u64 {
    let (dir, db) = open_limited(limit);
    let path = dir.path().join("riot-proxy.db");
    db.write(|c| {
        // Only the explicit checkpoint folds the log, so the burst is whole.
        c.pragma_update(None, "wal_autocheckpoint", 0)?;
        burst(c, 16)?;
        Ok::<_, DbError>(())
    })
    .await
    .unwrap();
    let big = std::fs::metadata(disk::wal_path(&path)).unwrap().len();
    assert!(big > 16 * 1_048_576, "{big}");
    db.write(|c| {
        let busy: i64 = c.query_row("PRAGMA wal_checkpoint(RESTART)", [], |r| r.get(0))?;
        assert_eq!(busy, 0, "no reader is open");
        c.execute("INSERT INTO burst VALUES (x'00')", [])?;
        Ok::<_, DbError>(())
    })
    .await
    .unwrap();
    std::fs::metadata(disk::wal_path(&path)).unwrap().len()
}

#[tokio::test]
async fn a_burst_over_the_limit_is_cut_back_after_the_next_reset() {
    const LIMIT: u64 = 1_048_576;
    let capped = wal_after_burst_and_restart(Some(LIMIT)).await;
    assert!(capped <= LIMIT, "-wal is {capped} bytes, over the {LIMIT} limit");
    // The control: the same sequence with no limit leaves the file at its peak.
    let free = wal_after_burst_and_restart(None).await;
    assert!(free > 16 * 1_048_576, "-wal is {free} bytes");
}

#[tokio::test]
async fn readers_have_connection_pragmas_and_see_wal() {
    let (_dir, db) = open_temp(2);
    let got = db
        .read(|c| {
            Ok::<_, DbError>((
                pragma(c, "journal_mode")?,
                pragma(c, "busy_timeout")?,
                pragma(c, "cache_size")?,
                pragma(c, "mmap_size")?,
                pragma(c, "temp_store")?,
            ))
        })
        .await
        .expect("pragmas");
    assert_eq!(
        got,
        (
            "wal".into(),
            "5000".into(),
            "-65536".into(),
            "268435456".into(),
            "2".into()
        )
    );
}

#[tokio::test]
/// Design/04's tables, with the ladder (V0004, ADR-054) and analytics (V0005,
/// ADR-056) in v1's shape.
async fn migrations_create_exactly_the_design_04_tables() {
    let (_dir, db) = open_temp(1);
    let tables: Vec<String> = db
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )?;
            let rows = stmt.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
            Ok::<_, DbError>(rows)
        })
        .await
        .expect("tables");
    assert_eq!(
        tables,
        [
            "analytics_counted",
            "analytics_floor_totals",
            "analytics_match_totals",
            "analytics_retract",
            "analytics_runs",
            "analytics_slices",
            "analytics_stamped",
            "analytics_unsplit",
            "body_locations",
            "body_packs",
            "cache",
            "champion_ban_floor_totals",
            "champion_ban_totals",
            "champion_bans",
            "champion_build_parts",
            "champion_builds",
            "champion_items",
            "champion_matchup_build_parts",
            "champion_matchup_builds",
            "champion_matchups",
            "champion_runes",
            "champion_spells",
            "champion_stats",
            "champion_stats_totals",
            "consumers",
            "crawl_legs",
            "crawl_match_ids",
            "jobs",
            "ladder_crawls",
            "ladder_entries",
            "limiter_state",
            "match_bans",
            "match_builds",
            "match_facts",
            "matches",
            "metrics_history",
            "platform_status",
            "player_ranks",
            "players",
            "rank_lookup_queue",
            "rank_lookups",
            "refinery_schema_history",
            "tiers_sweep",
            "timeline_gaps",
            "timelines",
        ]
    );
}

async fn names(db: &Db, kind: &'static str) -> Vec<String> {
    db.read(move |c| {
        let mut stmt = c.prepare(
            "SELECT name FROM sqlite_master WHERE type = ?1 AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )?;
        let rows = stmt
            .query_map([kind], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok::<_, DbError>(rows)
    })
    .await
    .expect("names")
}

/// P5-01: design 04's indexes, including the partial ones.
#[tokio::test]
async fn archive_indexes_exist() {
    let (_dir, db) = open_temp(1);
    let indexes = names(&db, "index").await;
    for ix in [
        "players_tracked",
        "matches_patch_queue",
        "matches_end",
        "facts_player",
        "cache_hard",
        "jobs_dedupe",
        "jobs_claim",
        "jobs_state_kind",
        "body_locations_pack",
        "matches_to_pack",
        "matches_to_free",
        "timelines_to_pack",
        "timelines_to_free",
        "matches_archived",
    ] {
        assert!(indexes.contains(&ix.to_string()), "{ix} missing from {indexes:?}");
    }
}

/// A database created at V0001 (P0–P4) upgrades in place and keeps every row of
/// every V0001 table. Columns a later migration added (V0007, V0009) are NULL:
/// boot fills the job lanes, not `Db::open`.
#[tokio::test]
async fn a_v1_database_upgrades_to_v2_and_keeps_its_data() {
    const KEPT: [(&str, usize); 5] = [
        (
            "SELECT id, name, key_sha256, scopes, quota_per_min, created_at, revoked_at FROM consumers ORDER BY id",
            2,
        ),
        (
            "SELECT key, body, status, content_at, soft_expires, hard_expires FROM cache ORDER BY key",
            4,
        ),
        (
            "SELECT scope, windows, frozen_until, updated_at FROM limiter_state ORDER BY scope",
            2,
        ),
        (
            "SELECT id, kind, dedupe_key, priority, payload, state, attempts, run_after, claimed_at, finished_at,
                    error FROM jobs ORDER BY id",
            6,
        ),
        ("SELECT at, point FROM metrics_history ORDER BY at", 2),
    ];
    let cached: [(&str, &[u8]); 4] = [
        ("k1:account:oc1:a", br#"{"gameName":"Made Up","tagLine":"OC"}"#),
        ("k1:league:oc1:a", br#"[{"tier":"GOLD","rank":"II"}]"#),
        ("k1:summoner:oc1:a", br#"{"summonerLevel":321}"#),
        ("k1:summoner:oc1:gone", br#"{"status":{"status_code":404}}"#),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    let before = {
        let mut conn = Connection::open(&path).expect("open");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(1))
            .run(&mut conn)
            .expect("V0001 only");
        conn.execute_batch(
            r#"INSERT INTO consumers (id, name, key_sha256, scopes, quota_per_min, created_at, revoked_at) VALUES
                 ('c1', 'site', x'01', '["read","admin"]', 1200, 1700000000000, NULL),
                 ('c2', 'old-bot', x'02', '["read"]', 600, 1690000000000, 1695000000000);
               INSERT INTO limiter_state (scope, windows, frozen_until, updated_at) VALUES
                 ('app:oc1', '[{"limit":20,"seconds":1,"count":3,"reset_at":1700000001000}]', NULL, 1700000000000),
                 ('method:sea:match.byId', '[{"limit":2000,"seconds":10,"count":2000,"reset_at":1700000010000}]',
                  1700000010000, 1700000000500);
               INSERT INTO jobs (id, kind, dedupe_key, priority, payload, state, attempts, run_after, claimed_at,
                                 finished_at, error) VALUES
                 ('j1', 'archive:match', 'OC1_900000001', 200, '{"matchId":"OC1_900000001","fetchTimeline":true}',
                  'pending', 0, 1700000000000, NULL, NULL, NULL),
                 ('j2', 'poll:matches', 'made-up-a', 10, '{"platform":"oc1","puuid":"made-up-a"}',
                  'running', 1, 1700000000000, 1700000000100, NULL, NULL),
                 ('j3', 'ladder:walk', 'walk-1', 100,
                  '{"crawlId":"c","platform":"oc1","queue":"RANKED_SOLO_5x5","tier":"DIAMOND","division":"I"}',
                  'done', 1, 1700000000000, 1700000000100, 1700000000900, NULL),
                 ('j4', 'ladder:collect', 'collect-1', 100,
                  '{"crawlId":"c","platform":"oc1","queue":"RANKED_SOLO_5x5","puuids":["made-up-a"],"offset":0}',
                  'failed', 5, 1700000000000, 1700000000100, 1700000000900, 'upstream 503'),
                 ('j5', 'backfill:player', 'made-up-b', 50, '{"platform":"oc1","puuid":"made-up-b"}',
                  'pending', 2, 1700000009000, NULL, NULL, 'rate limited'),
                 ('j6', 'archive:match', 'OC1_900000002', 30000, '{"matchId":"OC1_900000002"}',
                  'done', 1, 1700000000000, 1700000000100, 1700000000200, NULL);
               INSERT INTO metrics_history (at, point) VALUES
                 (1700000000000, '{"requests":10}'), (1700000060000, '{"requests":25}');"#,
        )
        .expect("seed");
        for (i, (key, body)) in cached.iter().enumerate() {
            let status = if key.ends_with("gone") { 404 } else { 200 };
            let at = 1_700_000_000_000_i64 + i as i64;
            conn.execute(
                "INSERT INTO cache (key, body, status, content_at, soft_expires, hard_expires)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    key,
                    zstd::encode_all(*body, ZSTD_LEVEL).expect("zstd"),
                    status,
                    at,
                    at + 60_000,
                    at + 3_600_000
                ],
            )
            .expect("cache row");
        }
        assert!(
            rows(&conn, "SELECT 1 FROM sqlite_master WHERE name = 'matches'").is_empty(),
            "V0001 has no archive yet"
        );
        snapshot(&conn, &KEPT)
    };
    let db = Db::open(&path, 1).expect("upgrade");
    assert!(names(&db, "table").await.contains(&"matches".to_string()));
    let (after, bodies, added, versions) = db
        .read(|c| {
            Ok::<_, DbError>((
                snapshot(c, &KEPT),
                rows(c, "SELECT body FROM cache ORDER BY key"),
                rows(
                    c,
                    "SELECT fetched_at FROM cache UNION ALL SELECT lane FROM jobs UNION ALL SELECT method FROM jobs",
                ),
                c.query_row("SELECT COUNT(*) FROM refinery_schema_history", [], |r| {
                    r.get::<_, i64>(0)
                })?,
            ))
        })
        .await
        .expect("read");
    assert_eq!(after, before);
    let bodies: Vec<Vec<u8>> = bodies
        .iter()
        .map(|r| match &r[0] {
            Value::Blob(b) => zstd::decode_all(b.as_slice()).expect("zstd"),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(bodies, cached.map(|(_, body)| body.to_vec()));
    assert_eq!(added, vec![vec![Value::Null]; 4 + 6 + 6]);
    assert_eq!(versions, embedded_count());
}

/// V0015 (SITE-08, ADR-123) backfills the slices aggregated before it, as the
/// rebuild would count them: a match once, whatever tiers its players are in;
/// a ban once per match; only matches archived by the slice's recompute, and
/// only slices that exist.
#[tokio::test]
async fn v0015_backfills_the_totals_of_every_aggregated_slice() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    {
        let mut conn = Connection::open(&path).expect("open");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(14))
            .run(&mut conn)
            .expect("to V0014");
        conn.execute_batch(
            "INSERT INTO ladder_entries (key_scope, platform, queue, puuid, tier, division, league_points, wins,
               losses, first_seen_crawl_id, last_seen_crawl_id, updated_at) VALUES
               ('s', 'kr', 'RANKED_SOLO_5x5', 'A', 'MASTER', 'I', 1, 1, 1, 'c', 'c', 1),
               ('s', 'kr', 'RANKED_SOLO_5x5', 'B', 'MASTER', 'I', 1, 1, 1, 'c', 'c', 1),
               ('s', 'kr', 'RANKED_SOLO_5x5', 'C', 'DIAMOND', 'I', 1, 1, 1, 'c', 'c', 1);
             -- KR_9 was archived after the slices' recompute (100); 14.10 and
             -- flex were never aggregated.
             INSERT INTO matches (match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size,
               archived_at, game_duration, remake, facts_version) VALUES
               ('KR_1', 'asia', '14.18', 420, 1, x'00', 1, 10, 1800, 0, 3),
               ('KR_2', 'asia', '14.18', 420, 1, x'00', 1, 10, 1800, 0, 3),
               ('KR_3', 'asia', '14.18', 420, 1, x'00', 1, 10, 200, 1, 3),
               ('KR_9', 'asia', '14.18', 420, 1, x'00', 1, 500, 1800, 0, 3),
               ('KR_7', 'asia', '14.10', 420, 1, x'00', 1, 10, 1800, 0, 3),
               ('KR_5', 'asia', '14.18', 440, 1, x'00', 1, 10, 1800, 0, 3);
             INSERT INTO match_facts (match_id, key_scope, puuid, team_id, position, champion_id, win, facts_version)
               VALUES ('KR_1', 's', 'A', 100, 'MIDDLE', 1, 1, 3), ('KR_1', 's', 'C', 200, 'MIDDLE', 2, 0, 3),
                      ('KR_2', 's', 'A', 100, 'MIDDLE', 1, 0, 3), ('KR_2', 's', 'B', 200, 'MIDDLE', 2, 1, 3),
                      ('KR_3', 's', 'A', 100, 'MIDDLE', 1, 1, 3), ('KR_9', 's', 'A', 100, 'MIDDLE', 1, 1, 3),
                      ('KR_7', 's', 'A', 100, 'MIDDLE', 1, 1, 3), ('KR_5', 's', 'A', 100, 'MIDDLE', 1, 1, 3);
             INSERT INTO match_bans (match_id, team_id, pick_turn, champion_id) VALUES
               ('KR_1', 100, 1, 10), ('KR_1', 200, 6, 10), ('KR_1', 200, 7, 11), ('KR_2', 100, 1, 11),
               ('KR_9', 100, 1, 10);
             -- What a V0014 rebuild of 14.18 wrote: KR_1 in MASTER and DIAMOND.
             INSERT INTO analytics_slices (key_scope, platform, queue, tier, patch, remake, matches, computed_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', 'MASTER', '14.18', 0, 2, 100),
                      ('s', 'kr', 'RANKED_SOLO_5x5', 'DIAMOND', '14.18', 0, 1, 100),
                      ('s', 'kr', 'RANKED_SOLO_5x5', 'MASTER', '14.18', 1, 1, 100);",
        )
        .expect("seed");
    }
    let db = Db::open(&path, 1).expect("upgrade");
    let totals = |db: Db| async move {
        db.read(|c| {
            let rows = |sql: &str| -> Result<Vec<String>, DbError> {
                let mut stmt = c.prepare(sql)?;
                let out = stmt.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
                Ok(out)
            };
            Ok::<_, DbError>((
                rows(
                    "SELECT key_scope || ' ' || platform || ' ' || queue || ' ' || patch || ' ' || remake || ' '
                       || matches || ' ' || computed_at FROM analytics_match_totals ORDER BY remake",
                )?,
                rows(
                    "SELECT patch || ' ' || champion_id || ' ' || remake || ' ' || bans || ' ' || computed_at
                       FROM champion_ban_totals ORDER BY champion_id",
                )?,
            ))
        })
        .await
        .expect("totals")
    };
    let (matches, bans) = totals(db.clone()).await;
    assert_eq!(
        matches,
        [
            "s kr RANKED_SOLO_5x5 14.18 0 2 100",
            "s kr RANKED_SOLO_5x5 14.18 1 1 100"
        ]
    );
    assert_eq!(bans, ["14.18 10 0 1 100", "14.18 11 0 2 100"]);

    // A rebuild of 14.18 without KR_9 counts the same.
    db.write(|c| {
        c.execute("DELETE FROM matches WHERE match_id = 'KR_9'", [])?;
        // What `tiers:backfill` does before the first rebuild after V0016.
        for (id, queue_id) in crate::archive::tiers::unstamped(c, "", 100)? {
            crate::archive::tiers::stamp(c, &id, queue_id)?;
        }
        let scope = crate::archive::analytics::Scope {
            key_scope: "s".into(),
            platform: "kr".into(),
            queue: "RANKED_SOLO_5x5".into(),
            queue_id: 420,
            patches: Some(vec!["14.18".into()]),
            now: 100,
        };
        crate::archive::analytics::rebuild_champions(c, &scope)
    })
    .await
    .expect("rebuild");
    assert_eq!(totals(db).await, (matches, bans));
}

/// V0019 (DSK-04, ADR-138) moves each stamp onto its fact row and drops
/// `match_tiers`: a fact with no stamp reads NULL and is what `tiers:backfill`
/// finds; a match outside solo and flex stays NULL and is not found.
#[tokio::test]
async fn v0019_moves_the_stamps_onto_the_facts_and_drops_the_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    {
        let mut conn = Connection::open(&path).expect("open");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(18))
            .run(&mut conn)
            .expect("to V0018");
        conn.execute_batch(
            "INSERT INTO matches (match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size, archived_at)
               VALUES ('KR_1', 'asia', '14.18', 420, 1, x'00', 1, 1),
                      ('KR_2', 'asia', '14.18', 420, 1, x'00', 1, 1),
                      ('KR_3', 'asia', '14.18', 450, 1, x'00', 1, 1);
             INSERT INTO match_facts (match_id, key_scope, puuid, team_id, champion_id, win, facts_version)
               VALUES ('KR_1', 's', 'a', 100, 1, 1, 3), ('KR_1', 's', 'b', 200, 2, 0, 3),
                      ('KR_2', 's', 'a', 100, 1, 1, 3), ('KR_2', 's', 'c', 200, 3, 0, 3),
                      ('KR_3', 's', 'a', 100, 1, 1, 3);
             INSERT INTO match_tiers (match_id, key_scope, puuid, platform, queue, tier, stamped_at)
               VALUES ('KR_1', 's', 'a', 'kr', 'RANKED_SOLO_5x5', 'MASTER', 1),
                      ('KR_1', 's', 'b', 'kr', 'RANKED_SOLO_5x5', 'UNKNOWN', 1),
                      ('KR_2', 's', 'a', 'kr', 'RANKED_SOLO_5x5', 'DIAMOND', 1);",
        )
        .expect("seed");
    }
    let db = Db::open(&path, 1).expect("migrate");
    assert!(!names(&db, "table").await.contains(&"match_tiers".to_string()));
    let (tiers, left): (Vec<String>, Vec<(String, i64)>) = db
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT match_id || ' ' || puuid || ' ' || coalesce(tier, 'NULL') FROM match_facts
                  ORDER BY match_id, puuid",
            )?;
            let tiers = stmt
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            Ok::<_, DbError>((tiers, crate::archive::tiers::unstamped(c, "", 10)?))
        })
        .await
        .expect("read");
    assert_eq!(
        tiers,
        [
            "KR_1 a MASTER",
            "KR_1 b UNKNOWN",
            "KR_2 a DIAMOND",
            "KR_2 c NULL",
            "KR_3 a NULL"
        ]
    );
    assert_eq!(
        left,
        [("KR_2".to_string(), 420)],
        "the ranked match with an unstamped fact"
    );
}

/// V0020 (DSK-06, ADR-140) rebuilds the key-only derived tables WITHOUT
/// ROWID: every row survives with its values, each table says so in its
/// DDL, and the foreign keys to `matches` still cascade. It recreated
/// `champion_stats_slice`, which V0025 then drops (PERF-02).
#[tokio::test]
async fn v0020_rebuilds_the_derived_tables_without_rowid_and_keeps_their_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    {
        let mut conn = Connection::open(&path).expect("open");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(19))
            .run(&mut conn)
            .expect("to V0019");
        conn.execute_batch(
            "INSERT INTO matches (match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size, archived_at)
               VALUES ('KR_1', 'asia', '14.18', 420, 1, x'00', 1, 1), ('KR_2', 'asia', '14.18', 420, 1, x'00', 1, 1);
             INSERT INTO match_builds (match_id, key_scope, puuid, starter, boots, items, skills, skill_order,
               builds_version) VALUES ('KR_2', 's', 'b', '[1056]', 3020, '[6655,3157]', 'QWE', 'QWE', 3),
                                      ('KR_1', 's', 'a', '[1055]', NULL, '[3157]', 'QEW', NULL, 3);
             INSERT INTO match_bans (match_id, team_id, pick_turn, champion_id)
               VALUES ('KR_2', 100, 1, 10), ('KR_1', 200, 2, 11), ('KR_1', 100, 1, 12);
             INSERT INTO analytics_slices (key_scope, platform, queue, tier, patch, remake, matches, computed_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', 'MASTER', '14.18', 0, 2, 100);
             INSERT INTO analytics_match_totals (key_scope, platform, queue, patch, remake, matches, computed_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', '14.18', 0, 2, 100);
             INSERT INTO champion_stats (key_scope, platform, queue, tier, patch, champion_id, role, remake, side,
               games, wins, matches_picked, stated_games, kills, deaths, assists, cs, gold, damage, vision,
               duration_s, computed_at) VALUES
               ('s', 'kr', 'RANKED_SOLO_5x5', 'MASTER', '14.18', 1, 'MIDDLE', 0, 'blue', 3, 2, 3, 3, 1, 2, 3, 4, 5, 6, 7, 8, 100);
             INSERT INTO champion_bans (key_scope, platform, queue, tier, patch, champion_id, remake, bans, computed_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', 'MASTER', '14.18', 10, 0, 1, 100);
             INSERT INTO champion_ban_totals (key_scope, platform, queue, patch, champion_id, remake, bans, computed_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', '14.18', 10, 0, 1, 100);
             INSERT INTO champion_matchups (key_scope, platform, queue, patch, champion_id, role, opponent_id, remake,
               tier, side, games, wins, computed_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', '14.18', 1, 'MIDDLE', 2, 0, 'MASTER', 'blue', 3, 2, 100);
             INSERT INTO champion_items (key_scope, platform, queue, patch, champion_id, role, item_id, remake,
               tier, side, games, wins, computed_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', '14.18', 1, 'MIDDLE', 3157, 0, 'MASTER', 'blue', 3, 2, 100);
             INSERT INTO champion_runes (key_scope, platform, queue, patch, champion_id, role, keystone_id,
               sub_style_id, remake, tier, side, games, wins, computed_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', '14.18', 1, 'MIDDLE', 8112, 8300, 0, 'MASTER', 'blue', 3, 2, 100);
             INSERT INTO champion_spells (key_scope, platform, queue, patch, champion_id, role, spell_a, spell_b,
               remake, tier, side, games, wins, computed_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', '14.18', 1, 'MIDDLE', 4, 14, 0, 'MASTER', 'blue', 3, 2, 100);
             INSERT INTO champion_builds (key_scope, platform, queue, patch, champion_id, role, remake, core,
               tier, side, games, wins, computed_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', '14.18', 1, 'MIDDLE', 0, '[6655,3157]', 'MASTER', 'blue', 2, 1, 100);
             INSERT INTO champion_build_parts (key_scope, platform, queue, patch, champion_id, role, remake, core,
               part, value, tier, side, games, wins, computed_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', '14.18', 1, 'MIDDLE', 0, '[6655,3157]', 'boots', '3020',
                       'MASTER', 'blue', 2, 1, 100);",
        )
        .expect("seed");
    }
    let db = Db::open(&path, 1).expect("migrate");
    const REBUILT: [&str; 13] = [
        "match_builds",
        "match_bans",
        "analytics_slices",
        "analytics_match_totals",
        "champion_stats",
        "champion_bans",
        "champion_ban_totals",
        "champion_matchups",
        "champion_items",
        "champion_runes",
        "champion_spells",
        "champion_builds",
        "champion_build_parts",
    ];
    let (ddl, counts, sample, cascade) = db
        .read(|c| {
            let mut ddl = vec![];
            let mut counts = vec![];
            for t in REBUILT {
                let sql: String = c.query_row(
                    "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [t],
                    |r| r.get(0),
                )?;
                ddl.push((t, sql.trim_end().ends_with("WITHOUT ROWID")));
                counts.push(c.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0))?);
            }
            let mut stmt = c.prepare(
                "SELECT match_id || ' ' || puuid || ' ' || starter || ' ' || coalesce(boots, '-') || ' ' || items
                   || ' ' || skills || ' ' || coalesce(skill_order, '-') FROM match_builds ORDER BY match_id",
            )?;
            let sample = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let slice: i64 = c.query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = 'champion_stats_slice'",
                [],
                |r| r.get(0),
            )?;
            let fks: i64 = c.query_row(
                "SELECT (SELECT count(*) FROM pragma_foreign_key_list('match_builds'))
                      + (SELECT count(*) FROM pragma_foreign_key_list('match_bans'))",
                [],
                |r| r.get(0),
            )?;
            Ok::<_, DbError>((ddl, counts, sample, (slice, fks)))
        })
        .await
        .expect("read");
    assert!(ddl.iter().all(|(_, w)| *w), "{ddl:?}");
    assert_eq!(counts, [2, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]);
    assert_eq!(
        sample,
        [
            "KR_1 a [1055] - [3157] QEW -",
            "KR_2 b [1056] 3020 [6655,3157] QWE QWE"
        ]
    );
    assert_eq!(
        cascade,
        (0, 2),
        "both foreign keys are back; V0025 dropped the slice index"
    );
    // The keys still cascade from matches.
    db.write(|c| {
        c.execute("DELETE FROM matches WHERE match_id = 'KR_1'", [])?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("delete");
    let left: (i64, i64) = db
        .read(|c| {
            Ok::<_, DbError>(c.query_row(
                "SELECT (SELECT count(*) FROM match_builds), (SELECT count(*) FROM match_bans)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .await
        .expect("read");
    assert_eq!(left, (1, 1));
}

/// V0021 (DSK-07, ADR-141) rebuilds `match_facts` WITHOUT ROWID in key order,
/// keeps every row and its tier, recreates `facts_player`, drops `facts_champ`
/// (no reader), and the foreign key still cascades from `matches`.
#[tokio::test]
async fn v0021_rebuilds_match_facts_without_rowid_and_keeps_every_row() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    {
        let mut conn = Connection::open(&path).expect("open");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(20))
            .run(&mut conn)
            .expect("to V0020");
        conn.execute_batch(
            "INSERT INTO matches (match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size, archived_at)
               VALUES ('KR_1', 'asia', '14.18', 420, 1, x'00', 1, 1), ('KR_2', 'asia', '14.18', 420, 1, x'00', 1, 1);
             INSERT INTO match_facts (match_id, key_scope, puuid, team_id, position, champion_id, win, kills, deaths,
               assists, items, runes, summoners, facts_version, cs, gold, damage, vision, tier)
               VALUES ('KR_2', 's', 'b', 200, 'MIDDLE', 2, 0, 1, 2, 3, '[3157]', '[8000,8010,8400,[],null]', '[4,14]',
                         4, 100, 5000, 10000, 10, 'DIAMOND'),
                      ('KR_1', 's', 'a', 100, NULL, 1, 1, NULL, NULL, NULL, '[]', NULL, NULL, 4, NULL, NULL, NULL,
                         NULL, NULL),
                      ('KR_1', 's', 'b', 200, 'TOP', 3, 0, 0, 0, 0, '[1055]', NULL, '[4,12]', 4, 1, 2, 3, 4, 'MASTER');",
        )
        .expect("seed");
    }
    let db = Db::open(&path, 1).expect("migrate");
    let indexes = names(&db, "index").await;
    assert!(indexes.contains(&"facts_player".to_string()), "{indexes:?}");
    assert!(!indexes.contains(&"facts_champ".to_string()), "{indexes:?}");
    let (ddl, rows, fks): (String, Vec<String>, i64) = db
        .read(|c| {
            let ddl = c.query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'match_facts'",
                [],
                |r| r.get(0),
            )?;
            let mut stmt = c.prepare(
                "SELECT match_id || ' ' || puuid || ' ' || team_id || ' ' || coalesce(position, '-') || ' '
                   || champion_id || ' ' || win || ' ' || coalesce(kills, '-') || ' ' || items || ' '
                   || coalesce(runes, '-') || ' ' || coalesce(summoners, '-') || ' ' || facts_version || ' '
                   || coalesce(cs, '-') || ' ' || coalesce(gold, '-') || ' ' || coalesce(tier, '-')
                   FROM match_facts ORDER BY match_id, puuid",
            )?;
            let rows = stmt
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            let fks = c.query_row(
                "SELECT count(*) FROM pragma_foreign_key_list('match_facts')",
                [],
                |r| r.get(0),
            )?;
            Ok::<_, DbError>((ddl, rows, fks))
        })
        .await
        .expect("read");
    assert!(ddl.trim_end().ends_with("WITHOUT ROWID"), "{ddl}");
    assert_eq!(
        rows,
        [
            "KR_1 a 100 - 1 1 - [] - - 4 - - -",
            "KR_1 b 200 TOP 3 0 0 [1055] - [4,12] 4 1 2 MASTER",
            "KR_2 b 200 MIDDLE 2 0 1 [3157] [8000,8010,8400,[],null] [4,14] 4 100 5000 DIAMOND",
        ]
    );
    assert_eq!(fks, 1);
    db.write(|c| {
        c.execute("DELETE FROM matches WHERE match_id = 'KR_1'", [])?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("delete");
    let left: i64 = db
        .read(|c| Ok::<_, DbError>(c.query_row("SELECT count(*) FROM match_facts", [], |r| r.get(0))?))
        .await
        .expect("count");
    assert_eq!(left, 1, "the key cascades");
}

/// V0017 (FLT-01, ADR-129) keeps every analytics row, with tier and side ''
/// where it has none to give, and lists each ladder that had rows, so its
/// next rebuild covers every patch. `champion_stats` keeps its tier.
#[tokio::test]
async fn v0017_keeps_every_row_unsplit_and_lists_its_ladder() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    {
        let mut conn = Connection::open(&path).expect("open");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(16))
            .run(&mut conn)
            .expect("to V0016");
        conn.execute_batch(
            "INSERT INTO champion_stats (key_scope, platform, queue, tier, patch, champion_id, role, remake, games,
               wins, matches_picked, stated_games, kills, deaths, assists, cs, gold, damage, vision, duration_s,
               computed_at) VALUES
               ('s', 'kr', 'RANKED_SOLO_5x5', 'MASTER', '14.18', 1, 'MIDDLE', 0, 3, 2, 3, 3, 1, 2, 3, 4, 5, 6, 7, 8, 100),
               ('s', 'kr', 'RANKED_SOLO_5x5', 'DIAMOND', '14.10', 1, 'MIDDLE', 0, 1, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 90);
             INSERT INTO champion_matchups (key_scope, platform, queue, patch, champion_id, role, opponent_id, remake,
               games, wins, computed_at) VALUES ('s', 'kr', 'RANKED_SOLO_5x5', '14.18', 1, 'MIDDLE', 2, 0, 3, 2, 100);
             INSERT INTO champion_items (key_scope, platform, queue, patch, champion_id, role, item_id, remake,
               games, wins, computed_at) VALUES ('s', 'kr', 'RANKED_SOLO_5x5', '14.18', 1, 'MIDDLE', 3157, 0, 3, 2, 100);
             INSERT INTO champion_runes (key_scope, platform, queue, patch, champion_id, role, keystone_id,
               sub_style_id, remake, games, wins, computed_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', '14.18', 1, 'MIDDLE', 8112, 8300, 0, 3, 2, 100);
             INSERT INTO champion_spells (key_scope, platform, queue, patch, champion_id, role, spell_a, spell_b,
               remake, games, wins, computed_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', '14.18', 1, 'MIDDLE', 4, 14, 0, 3, 2, 100);
             -- Flex has set builds only, under another key scope.
             INSERT INTO champion_builds (key_scope, platform, queue, patch, champion_id, role, remake, core,
               games, wins, computed_at)
               VALUES ('t', 'euw1', 'RANKED_FLEX_SR', '14.18', 1, 'MIDDLE', 0, '[6655,3157]', 2, 1, 100);
             INSERT INTO champion_build_parts (key_scope, platform, queue, patch, champion_id, role, remake, core,
               part, value, games, wins, computed_at)
               VALUES ('t', 'euw1', 'RANKED_FLEX_SR', '14.18', 1, 'MIDDLE', 0, '[6655,3157]', 'boots', '3020', 2, 1, 100);",
        )
        .expect("seed");
    }
    let db = Db::open(&path, 1).expect("migrate");
    let rows = db
        .read(|c| {
            let mut out = vec![];
            for (t, cols) in [
                (
                    "champion_stats",
                    "tier, patch, games, kills, duration_s, computed_at",
                ),
                (
                    "champion_matchups",
                    "patch, opponent_id, games, wins, computed_at",
                ),
                ("champion_items", "patch, item_id, games, wins, computed_at"),
                (
                    "champion_runes",
                    "patch, keystone_id, sub_style_id, games, wins, computed_at",
                ),
                (
                    "champion_spells",
                    "patch, spell_a, spell_b, games, wins, computed_at",
                ),
                ("champion_builds", "key_scope, core, games, wins, computed_at"),
                (
                    "champion_build_parts",
                    "key_scope, core, part, value, games, wins, computed_at",
                ),
            ] {
                let tier = if t == "champion_stats" { "'-'" } else { "tier" };
                let mut stmt = c.prepare(&format!(
                    "SELECT '{t}' || ' [' || {tier} || '/' || side || '] ' || concat_ws(' ', {cols})
                       FROM {t} ORDER BY patch DESC"
                ))?;
                out.extend(
                    stmt.query_map([], |r| r.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()?,
                );
            }
            let mut stmt =
                c.prepare("SELECT key_scope, platform, queue FROM analytics_unsplit ORDER BY key_scope")?;
            let listed = stmt
                .query_map([], |r| {
                    Ok(format!(
                        "{} {} {}",
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, DbError>((out, listed))
        })
        .await
        .expect("rows");
    assert_eq!(
        rows,
        (
            vec![
                "champion_stats [-/] MASTER 14.18 3 1 8 100".to_string(),
                "champion_stats [-/] DIAMOND 14.10 1 1 1 90".into(),
                "champion_matchups [/] 14.18 2 3 2 100".into(),
                "champion_items [/] 14.18 3157 3 2 100".into(),
                "champion_runes [/] 14.18 8112 8300 3 2 100".into(),
                "champion_spells [/] 14.18 4 14 3 2 100".into(),
                "champion_builds [/] t [6655,3157] 2 1 100".into(),
                "champion_build_parts [/] t [6655,3157] boots 3020 2 1 100".into(),
            ],
            vec!["s kr RANKED_SOLO_5x5".to_string(), "t euw1 RANKED_FLEX_SR".into()]
        )
    );
}

/// match_facts is a pure derivation of matches: deleting a match cascades (design 04).
/// A timeline has no foreign key to its match (TL-01): it may be stored first,
/// and outlives a deleted match.
#[tokio::test]
async fn archive_foreign_keys_behave_as_designed() {
    let (_dir, db) = open_temp(1);
    let left = db
        .write(|c| {
            c.execute_batch(
                "INSERT INTO timelines (match_id, body_zstd) VALUES ('EUW1_1', x'00');
                 INSERT INTO matches (match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size, archived_at)
                   VALUES ('EUW1_1', 'europe', '14.18', 420, 1, x'00', 1, 1);
                 INSERT INTO match_facts (match_id, key_scope, puuid, team_id, champion_id, win, facts_version)
                   VALUES ('EUW1_1', 'abcd1234', 'P1', 100, 1, 1, 1), ('EUW1_1', 'abcd1234', 'P2', 200, 2, 0, 1);",
            )?;
            c.execute("DELETE FROM matches WHERE match_id = 'EUW1_1'", [])?;
            let count = |table: &str| {
                c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get::<_, i64>(0))
            };
            Ok::<_, DbError>((count("match_facts")?, count("timelines")?))
        })
        .await
        .expect("write");
    assert_eq!(left, (0, 1));
}

/// V0013 rebuilds `timelines` without its foreign key and keeps every row.
#[tokio::test]
async fn timelines_survive_the_rebuild_without_their_foreign_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    {
        let mut conn = Connection::open(&path).expect("open");
        conn.execute_batch("PRAGMA foreign_keys = ON;").expect("pragma");
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(12))
            .run(&mut conn)
            .expect("migrate to V0012");
        conn.execute_batch(
            "INSERT INTO matches (match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size, archived_at)
               VALUES ('EUW1_1', 'europe', '14.18', 420, 1, x'00', 1, 1);
             INSERT INTO timelines (match_id, body_zstd) VALUES ('EUW1_1', x'0102');",
        )
        .expect("seed");
    }
    let db = Db::open(&path, 1).expect("upgrade");
    let (row, fks): (Vec<u8>, i64) = db
        .read(|c| {
            Ok::<_, DbError>((
                c.query_row(
                    "SELECT body_zstd FROM timelines WHERE match_id = 'EUW1_1'",
                    [],
                    |r| r.get(0),
                )?,
                c.query_row(
                    "SELECT COUNT(*) FROM pragma_foreign_key_list('timelines')",
                    [],
                    |r| r.get(0),
                )?,
            ))
        })
        .await
        .expect("read");
    assert_eq!((row, fks), (vec![1, 2], 0));
}

#[tokio::test]
async fn facts_are_unique_per_match_and_player() {
    let (_dir, db) = open_temp(1);
    let dup = db
        .write(|c| {
            c.execute_batch(
                "INSERT INTO matches (match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size, archived_at)
                   VALUES ('KR_1', 'asia', '14.18', 420, 1, x'00', 1, 1);
                 INSERT INTO match_facts (match_id, key_scope, puuid, team_id, champion_id, win, facts_version)
                   VALUES ('KR_1', 's', 'P', 100, 1, 1, 1);",
            )?;
            Ok::<_, DbError>(
                c.execute(
                    "INSERT INTO match_facts (match_id, key_scope, puuid, team_id, champion_id, win, facts_version)
                       VALUES ('KR_1', 's', 'P', 100, 1, 1, 1)",
                    [],
                )
                .is_err(),
            )
        })
        .await
        .expect("write");
    assert!(dup);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hundred_concurrent_writes_all_succeed() {
    let (_dir, db) = open_temp(2);
    let tasks: Vec<_> = (0..100)
        .map(|i| {
            let db = db.clone();
            tokio::spawn(async move {
                db.write(move |c| {
                    c.execute(
                        "INSERT INTO metrics_history (at, point) VALUES (?1, ?2)",
                        params![i, format!("{{\"i\":{i}}}")],
                    )
                    .map_err(DbError::from)
                })
                .await
            })
        })
        .collect();
    for t in tasks {
        assert_eq!(t.await.expect("join").expect("no SQLITE_BUSY"), 1);
    }
    let n: i64 = db
        .read(|c| Ok::<_, DbError>(c.query_row("SELECT COUNT(*) FROM metrics_history", [], |r| r.get(0))?))
        .await
        .expect("count");
    assert_eq!(n, 100);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_never_overlap() {
    let (_dir, db) = open_temp(1);
    let in_flight = Arc::new(AtomicBool::new(false));
    let overlaps = Arc::new(AtomicUsize::new(0));
    let tasks: Vec<_> = (0..50)
        .map(|_| {
            let (db, in_flight, overlaps) = (db.clone(), in_flight.clone(), overlaps.clone());
            tokio::spawn(async move {
                db.write(move |_| {
                    if in_flight.swap(true, Ordering::SeqCst) {
                        overlaps.fetch_add(1, Ordering::SeqCst);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    in_flight.store(false, Ordering::SeqCst);
                    Ok::<_, DbError>(())
                })
                .await
            })
        })
        .collect();
    for t in tasks {
        t.await.expect("join").expect("write");
    }
    assert_eq!(overlaps.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn migrations_apply_once_across_reopens() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    let history = |db: Db| async move {
        db.read(|c| {
            Ok::<i64, DbError>(c.query_row("SELECT COUNT(*) FROM refinery_schema_history", [], |r| r.get(0))?)
        })
        .await
    };

    let first = Db::open(&path, 1).expect("first open");
    first
        .write(|c| {
            c.execute(
                "INSERT INTO consumers (id, name, key_sha256, scopes, created_at) VALUES ('c1', 'n', x'00', '[]', 0)",
                [],
            )
            .map_err(DbError::from)
        })
        .await
        .expect("insert");
    assert_eq!(history(first.clone()).await.expect("history"), 33);
    drop(first);

    let second = Db::open(&path, 1).expect("second open");
    assert_eq!(history(second.clone()).await.expect("history"), 33, "no re-run");
    let name: Option<String> = second
        .read(|c| {
            Ok::<_, DbError>(
                c.query_row("SELECT name FROM consumers WHERE id = 'c1'", [], |r| r.get(0))
                    .optional()?,
            )
        })
        .await
        .expect("row survives");
    assert_eq!(name.as_deref(), Some("n"));

    // And directly: running the embedded runner again is a no-op.
    let mut conn = Connection::open(&path).expect("raw open");
    let report = migrate(&mut conn).expect("migrate again");
    assert!(report.applied_migrations().is_empty());
}

#[tokio::test]
async fn readers_are_read_only() {
    let (_dir, db) = open_temp(1);
    let err = db
        .read(|c| {
            c.execute("INSERT INTO metrics_history (at, point) VALUES (1, '{}')", [])
                .map_err(DbError::from)
        })
        .await
        .expect_err("read-only");
    assert!(err.to_string().contains("readonly"), "{err}");
}

#[tokio::test]
async fn readers_see_committed_writes() {
    let (_dir, db) = open_temp(3);
    db.write(|c| {
        c.execute("INSERT INTO metrics_history (at, point) VALUES (42, '{}')", [])
            .map_err(DbError::from)
    })
    .await
    .expect("write");
    for _ in 0..3 {
        let at: i64 = db
            .read(|c| Ok::<_, DbError>(c.query_row("SELECT at FROM metrics_history", [], |r| r.get(0))?))
            .await
            .expect("read");
        assert_eq!(at, 42);
    }
}

#[tokio::test]
async fn a_panicking_write_does_not_kill_the_writer() {
    let (_dir, db) = open_temp(1);
    let err = db
        .write(|_| -> Result<(), DbError> { panic!("boom") })
        .await
        .expect_err("panic surfaces as an error");
    assert!(matches!(err, DbError::WriterGone), "{err:?}");

    let n = db
        .write(|c| {
            c.execute("INSERT INTO metrics_history (at, point) VALUES (1, '{}')", [])
                .map_err(DbError::from)
        })
        .await
        .expect("writer still alive");
    assert_eq!(n, 1);
}

#[tokio::test]
async fn a_panicking_transaction_is_rolled_back() {
    let (_dir, db) = open_temp(1);
    let _ = db
        .write(|c| -> Result<(), DbError> {
            let tx = c.transaction()?;
            tx.execute("INSERT INTO metrics_history (at, point) VALUES (7, '{}')", [])?;
            panic!("mid-transaction");
        })
        .await;
    let n: i64 = db
        .read(|c| Ok::<_, DbError>(c.query_row("SELECT COUNT(*) FROM metrics_history", [], |r| r.get(0))?))
        .await
        .expect("count");
    assert_eq!(n, 0);
}

#[tokio::test]
async fn a_panicking_read_returns_its_connection() {
    let (_dir, db) = open_temp(1);
    let err = db
        .read(|_| -> Result<(), DbError> { panic!("boom") })
        .await
        .expect_err("panic");
    assert!(matches!(err, DbError::ReaderPanicked), "{err:?}");
    // With a pool of one, this would hang or fail if the connection had been lost.
    db.read(|c| Ok::<_, DbError>(pragma(c, "journal_mode")?))
        .await
        .expect("pool intact");
    assert_eq!(db.readers_free(), 1);
}

/// Wait (up to 2 s) until `want` readers are idle, then assert it.
async fn wait_for_idle_readers(db: &Db, want: usize) {
    for _ in 0..200 {
        if db.readers_free() == want {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(db.readers_free(), want, "idle readers");
}

/// INC-01 (ADR-113): a `read` future dropped while its closure runs, as `try_join!`
/// does to a sibling and axum does when the client goes away, must not lose the
/// connection. Before the fix, two of these on a two-reader pool made every later
/// read fail with `PoolEmpty`.
#[tokio::test]
async fn a_cancelled_read_returns_its_connection() {
    let (_dir, db) = open_temp(2);
    let finished = Arc::new(AtomicUsize::new(0));
    for _ in 0..5 {
        let done = Arc::clone(&finished);
        let slow = db.read(move |c| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            done.fetch_add(1, Ordering::SeqCst);
            Ok::<_, DbError>(pragma(c, "journal_mode")?)
        });
        let res = tokio::time::timeout(std::time::Duration::from_millis(10), slow).await;
        assert!(
            res.is_err(),
            "the read should still be running when it is dropped"
        );
    }
    // The first two were dropped mid-query; their closures still run to the end and
    // hand the connections back. The other three were dropped while waiting for a
    // reader, so theirs never ran.
    wait_for_idle_readers(&db, 2).await;
    assert_eq!(finished.load(Ordering::SeqCst), 2);
    // Both readers at once, so a lost connection can't hide behind the other one.
    let (a, b) = tokio::join!(
        db.read(|c| Ok::<_, DbError>(pragma(c, "journal_mode")?)),
        db.read(|c| Ok::<_, DbError>(pragma(c, "journal_mode")?)),
    );
    assert_eq!(a.expect("first reader"), "wal");
    assert_eq!(b.expect("second reader"), "wal");
}

/// Many reads cancelled together, with more waiting on the semaphore than there are
/// connections: whichever are dropped, the pool ends full and serves every reader.
#[tokio::test]
async fn many_cancelled_reads_leave_the_pool_full() {
    let (_dir, db) = open_temp(2);
    let reads: Vec<_> = (0..20)
        .map(|_| {
            let db = db.clone();
            tokio::spawn(async move {
                db.read(|_| {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    Ok::<_, DbError>(())
                })
                .await
            })
        })
        .collect();
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    for r in &reads {
        r.abort();
    }
    for r in reads {
        let _ = r.await;
    }
    // Aborted tasks may leave closures running on the blocking pool.
    wait_for_idle_readers(&db, 2).await;
    let all = futures_util::future::join_all(
        (0..10).map(|_| db.read(|c| Ok::<_, DbError>(pragma(c, "journal_mode")?))),
    )
    .await;
    assert!(all.iter().all(|r| matches!(r, Ok(m) if m == "wal")), "{all:?}");
}

#[tokio::test]
async fn open_async_and_custom_error_types() {
    #[derive(Debug)]
    enum AppError {
        Db,
        NotFound,
    }
    impl From<DbError> for AppError {
        fn from(_: DbError) -> Self {
            Self::Db
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let db = Db::open_async(dir.path().join("a.db"), 1).await.expect("open");
    let res: Result<(), AppError> = db.read(|_| Err(AppError::NotFound)).await;
    assert!(matches!(res, Err(AppError::NotFound)));
    assert!(Db::default_readers() >= 1);
    assert_eq!(db.path(), dir.path().join("a.db"));
}

/// V0003 (ADR-043): CS and game length, nullable for rows archived before it.
#[tokio::test]
async fn cs_and_game_duration_columns_exist_and_are_nullable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Db::open(&dir.path().join("riot-proxy.db"), 1).expect("open");
    let cols = |table: &'static str| {
        let db = db.clone();
        async move {
            db.read(move |c| {
                let mut s = c.prepare(&format!(
                    "SELECT name, \"notnull\" FROM pragma_table_info('{table}')"
                ))?;
                let rows = s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
                Ok::<_, DbError>(rows.collect::<Result<Vec<_>, _>>()?)
            })
            .await
            .expect("columns")
        }
    };
    assert!(cols("matches").await.contains(&("game_duration".to_string(), 0)));
    assert!(cols("match_facts").await.contains(&("cs".to_string(), 0)));
}

/// One live crawl per ladder (v1's partial unique index), and a crawl's legs and
/// match ids go with it.
#[tokio::test]
async fn one_running_crawl_per_ladder_and_its_state_cascades() {
    let (_dir, db) = open_temp(1);
    let (second_live, after_finish, legs) = db
        .write(|c| {
            let crawl = |id: &str| {
                format!(
                    "INSERT INTO ladder_crawls (id, key_scope, platform, queue, tier_floor, started_at)
                       VALUES ('{id}', 's', 'kr', 'RANKED_SOLO_5x5', 'MASTER', 1)"
                )
            };
            c.execute(&crawl("A"), [])?;
            let second_live = c.execute(&crawl("B"), []).is_ok();
            c.execute("UPDATE ladder_crawls SET status = 'completed' WHERE id = 'A'", [])?;
            let after_finish = c.execute(&crawl("B"), []).is_ok();
            c.execute_batch(
                "INSERT INTO crawl_legs (crawl_id, leg) VALUES ('A', 'ladder:apex:MASTER');
                 INSERT INTO crawl_match_ids (crawl_id, match_id) VALUES ('A', 'KR_1');
                 DELETE FROM ladder_crawls WHERE id = 'A';",
            )?;
            let legs: i64 = c.query_row(
                "SELECT (SELECT COUNT(*) FROM crawl_legs) + (SELECT COUNT(*) FROM crawl_match_ids)",
                [],
                |r| r.get(0),
            )?;
            Ok::<_, DbError>((second_live, after_finish, legs))
        })
        .await
        .expect("write");
    assert_eq!((second_live, after_finish, legs), (false, true, 0));
}

/// `jobs` rows and the `sqlite_stat1` row count for `jobs_lane_claim`.
fn add_jobs(c: &Connection, from: usize, to: usize) -> rusqlite::Result<()> {
    for i in from..to {
        c.execute(
            "INSERT INTO jobs (id, kind, priority, payload, state, run_after) VALUES (?1, 'poll:live', 1, '{}', 'pending', 0)",
            [format!("j{i}")],
        )?;
    }
    Ok(())
}

fn analysed_rows(c: &Connection) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "SELECT CAST(stat AS INTEGER) FROM sqlite_stat1 WHERE tbl = 'jobs' AND idx = 'jobs_lane_claim'",
        [],
        |r| r.get(0),
    )
    .optional()
}

#[tokio::test]
async fn opening_analyses_tables_that_have_rows_but_no_statistics() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    let db = Db::open(&path, 1).expect("open");
    db.write(|c| {
        add_jobs(c, 0, 200)?;
        // Opened empty, so nothing to analyse in `jobs` yet.
        assert_eq!(analysed_rows(c)?, None);
        Ok::<_, DbError>(())
    })
    .await
    .expect("seed");
    drop(db);
    let db = Db::open(&path, 1).expect("reopen");
    // ADR-102: the reopen analysed `jobs`, and a reader sees it.
    let rows = db
        .read(|c| Ok::<_, DbError>(analysed_rows(c)?))
        .await
        .expect("read");
    assert_eq!(rows, Some(200));
}

#[tokio::test]
async fn optimize_reanalyses_a_table_that_grew_tenfold() {
    let (_dir, db) = open_temp(1);
    let rows = |from, to| {
        db.write(move |c| {
            add_jobs(c, from, to)?;
            optimize(c)?;
            Ok::<_, DbError>(analysed_rows(c)?)
        })
    };
    assert_eq!(rows(0, 100).await.expect("first"), Some(100));
    // Doubling is within SQLite's margin: the statistics stand.
    assert_eq!(rows(100, 200).await.expect("double"), Some(100));
    assert_eq!(rows(200, 1_000).await.expect("tenfold"), Some(1_000));
}

/// V0022 (ADM-02): every count over `jobs` reads `jobs_state_kind` alone,
/// never the table and its payloads.
#[tokio::test]
async fn job_counts_read_only_the_state_kind_index() {
    let (_dir, db) = open_temp(1);
    for sql in [
        crate::stats::QUEUE_COUNTS_SQL,
        crate::jobs::scheduler::STATS_SQL,
        crate::jobs::scheduler::PENDING_BY_KIND_SQL,
    ] {
        let plan: Vec<String> = db
            .read(move |c| {
                let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
                // Any parameters bind as NULL: the plan does not depend on them.
                let nulls = vec![rusqlite::types::Null; stmt.parameter_count()];
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(nulls), |r| r.get(3))?
                    .collect::<Result<Vec<String>, _>>()?;
                Ok::<_, DbError>(rows)
            })
            .await
            .expect("plan");
        assert!(
            plan.iter().any(|d| d.contains("COVERING INDEX jobs_state_kind")),
            "{sql}: {plan:?}"
        );
    }
}

/// AVL-06 (ADR-213): the boot's stale-facts check is two seeks on
/// `matches_facts_version`, each stopping at its first entry, not a count
/// over the index; and it answers both halves (NULL and older).
#[tokio::test]
async fn the_stale_facts_check_seeks_the_version_index() {
    let (_dir, db) = open_temp(1);
    let sql = crate::jobs::analytics::ANY_STALE;
    let v = crate::archive::facts::FACTS_VERSION;
    let (plan, answers) = db
        .write(move |c| {
            let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
            let plan = stmt
                .query_map([v], |r| r.get::<_, String>(3))?
                .collect::<Result<Vec<_>, _>>()?;
            let any = |c: &rusqlite::Connection| c.query_row(sql, [v], |r| r.get::<_, bool>(0));
            let mut answers = vec![any(c)?];
            c.execute(
                "INSERT INTO matches (match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size,
                   archived_at, facts_version) VALUES ('OC1_1', 'sea', '16.20', 420, 0, x'00', 1, 0, ?1)",
                [v],
            )?;
            answers.push(any(c)?);
            c.execute("UPDATE matches SET facts_version = NULL", [])?;
            answers.push(any(c)?);
            c.execute("UPDATE matches SET facts_version = ?1", [v - 1])?;
            answers.push(any(c)?);
            Ok::<_, DbError>((plan.join(" | "), answers))
        })
        .await
        .expect("plan");
    assert_eq!(answers, [false, false, true, true]);
    assert!(
        plan.contains("SEARCH matches USING COVERING INDEX matches_facts_version (facts_version=?)"),
        "{plan}"
    );
    assert!(
        plan.contains("SEARCH matches USING COVERING INDEX matches_facts_version (facts_version<?)"),
        "{plan}"
    );
    assert!(!plan.contains("SCAN matches"), "{plan}");
}

/// WR-01 (ADR-179): every job statement of a crawl's activity view seeks an
/// index, with and without statistics. Before, `kind LIKE 'ladder:%'` and the
/// downloads count read every pending or archive:match row from the table.
#[tokio::test]
async fn crawl_activity_reads_seek_their_indexes() {
    use crate::jobs::ladder::store::activity_sql;
    let (_dir, db) = open_temp(1);
    let plans = |db: Db| async move {
        db.read(|c| {
            let sql = activity_sql();
            let id = "01M5A4VKTJ7HDGXBV1V2ZPPG5S";
            let plan = |sql: &str, args: &[&dyn rusqlite::ToSql]| -> Result<String, DbError> {
                let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
                let rows = stmt
                    .query_map(args, |r| r.get::<_, String>(3))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows.join(" | "))
            };
            Ok::<_, DbError>(vec![
                ("running", plan(&sql.running, &[&id])?),
                ("next", plan(&sql.next, &[&id, &1i64, &20i64])?),
                ("failed", plan(&sql.failed, &[&id, &20i64])?),
                ("done_recently", plan(&sql.done_recently, &[&id, &1i64])?),
                (
                    "downloads",
                    plan(&sql.downloads, &[&"OC1\\_%", &1i64, &1i64, &20_005i64])?,
                ),
            ])
        })
        .await
        .expect("plans")
    };
    let check = |plans: Vec<(&str, String)>, when: &str| {
        for (name, plan) in plans {
            assert!(!plan.contains("SCAN jobs"), "{name} {when}: {plan}");
            let want = if name == "downloads" {
                "COVERING INDEX jobs_crawl_matches (priority=? AND dedupe_key>? AND dedupe_key<?)"
            } else {
                "INDEX jobs_state_kind (state=? AND kind=?)"
            };
            assert!(plan.contains(want), "{name} {when}: {plan}");
        }
    };
    check(plans(db.clone()).await, "without statistics");

    // A queue shaped like production's: mostly pending archive:match.
    db.write(|c| {
        let tx = c.transaction()?;
        for i in 0..2_000 {
            let (state, finished) = if i % 4 == 0 {
                ("done", Some(i))
            } else {
                ("pending", None)
            };
            tx.execute(
                "INSERT INTO jobs (id, kind, dedupe_key, priority, payload, state, run_after, finished_at)
                 VALUES (?1, 'archive:match', ?2, 20005, '{}', ?3, 0, ?4)",
                params![format!("{i:026}"), format!("OC1_{i}"), state, finished],
            )?;
        }
        tx.execute(
            "INSERT INTO jobs (id, kind, priority, payload, state, run_after)
             VALUES ('X', 'ladder:apex', 20001, '{\"crawlId\":\"c\"}', 'pending', 0)",
            [],
        )?;
        tx.execute_batch("ANALYZE")?;
        tx.commit()?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("seed");
    check(plans(db).await, "with statistics");
}

/// The activity view's kind list is every ladder kind (WR-01).
#[test]
fn crawl_activity_names_every_ladder_kind() {
    let ladder: Vec<&str> = crate::jobs::kinds::ALL
        .iter()
        .copied()
        .filter(|k| k.starts_with("ladder:"))
        .collect();
    assert_eq!(crate::jobs::ladder::store::LADDER_KINDS.to_vec(), ladder);
}

/// V0023 (OBJ-02, ADR-163) adds the pack tables and the state columns. Every
/// existing body is local: unpacked, not offloaded, its blob untouched, and
/// in the "to pack" indexes.
#[tokio::test]
async fn v0023_leaves_every_existing_body_local() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    {
        let mut conn = Connection::open(&path).expect("open");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(22))
            .run(&mut conn)
            .expect("to V0022");
        conn.execute_batch(
            "INSERT INTO matches (match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size, archived_at)
               VALUES ('KR_1', 'asia', '14.18', 420, 1, x'28b52ffd0001', 9, 5),
                      ('KR_2', 'asia', '14.18', 420, 1, x'28b52ffd0002', 9, 6);
             INSERT INTO timelines (match_id, body_zstd) VALUES ('KR_1', x'28b52ffd0003');",
        )
        .expect("seed");
    }
    let db = Db::open(&path, 1).expect("migrate");
    let tables = names(&db, "table").await;
    assert!(tables.contains(&"body_packs".to_string()) && tables.contains(&"body_locations".to_string()));
    let (rows, to_pack, to_free, packs, located): (Vec<String>, i64, i64, i64, i64) = db
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT match_id || ' ' || hex(body_zstd) || ' ' || coalesce(packed_at, '-') || ' '
                        || coalesce(offloaded_at, '-') FROM matches
                 UNION ALL
                 SELECT 't' || match_id || ' ' || hex(body_zstd) || ' ' || coalesce(packed_at, '-') || ' '
                        || coalesce(offloaded_at, '-') FROM timelines ORDER BY 1",
            )?;
            let rows = stmt.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
            let n = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0));
            Ok::<_, DbError>((
                rows,
                n("SELECT (SELECT count(*) FROM matches WHERE packed_at IS NULL)
                        + (SELECT count(*) FROM timelines WHERE packed_at IS NULL)")?,
                n("SELECT (SELECT count(*) FROM matches WHERE packed_at IS NOT NULL AND offloaded_at IS NULL)
                        + (SELECT count(*) FROM timelines WHERE packed_at IS NOT NULL AND offloaded_at IS NULL)")?,
                n("SELECT count(*) FROM body_packs")?,
                n("SELECT count(*) FROM body_locations")?,
            ))
        })
        .await
        .expect("read");
    assert_eq!(
        rows,
        [
            "KR_1 28B52FFD0001 - -",
            "KR_2 28B52FFD0002 - -",
            "tKR_1 28B52FFD0003 - -"
        ]
    );
    assert_eq!((to_pack, to_free, packs, located), (3, 0, 0, 0));
}

/// V0025 (PERF-02, ADR-168) fills `champion_stats_totals` with
/// `champion_stats` summed over tier, key for key, `matches_picked` a plain
/// sum and `computed_at` the newest; the table is WITHOUT ROWID,
/// `champion_stats` keeps its rows, and `champion_stats_slice` is gone.
#[tokio::test]
async fn v0025_sums_champion_stats_over_tier_and_drops_the_slice_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    {
        let mut conn = Connection::open(&path).expect("open");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(24))
            .run(&mut conn)
            .expect("to V0024");
        // One key in three tiers; the same key on the other side; a remake;
        // another patch; another platform.
        conn.execute_batch(
            "INSERT INTO champion_stats (key_scope, platform, queue, tier, patch, champion_id, role, remake, side,
               games, wins, matches_picked, stated_games, kills, deaths, assists, cs, gold, damage, vision,
               duration_s, computed_at) VALUES
               ('s', 'kr', 'RANKED_SOLO_5x5', 'MASTER',  '14.18', 1, 'MIDDLE', 0, 'blue', 3, 2, 3, 3, 1, 2, 3, 4, 5, 6, 7, 8, 100),
               ('s', 'kr', 'RANKED_SOLO_5x5', 'DIAMOND', '14.18', 1, 'MIDDLE', 0, 'blue', 2, 1, 2, 1, 10, 20, 30, 40, 50, 60, 70, 80, 300),
               ('s', 'kr', 'RANKED_SOLO_5x5', 'UNKNOWN', '14.18', 1, 'MIDDLE', 0, 'blue', 1, 0, 1, 1, 100, 200, 300, 400, 500, 600, 700, 800, 200),
               ('s', 'kr', 'RANKED_SOLO_5x5', 'MASTER',  '14.18', 1, 'MIDDLE', 0, 'red', 4, 4, 4, 4, 1, 1, 1, 1, 1, 1, 1, 1, 100),
               ('s', 'kr', 'RANKED_SOLO_5x5', 'MASTER',  '14.18', 1, 'MIDDLE', 1, 'blue', 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 100),
               ('s', 'kr', 'RANKED_SOLO_5x5', 'DIAMOND', '14.17', 1, 'MIDDLE', 0, 'blue', 5, 2, 5, 5, 2, 2, 2, 2, 2, 2, 2, 2, 50),
               ('s', 'oc1', 'RANKED_SOLO_5x5', 'MASTER', '14.18', 1, 'MIDDLE', 0, 'blue', 6, 3, 6, 6, 3, 3, 3, 3, 3, 3, 3, 3, 100);",
        )
        .expect("seed");
    }
    let db = Db::open(&path, 1).expect("migrate");
    let (rows, drift, ddl, slice, stats): (Vec<String>, i64, String, i64, i64) = db
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT platform || ' ' || patch || ' ' || side || ' ' || remake || ': ' || games || ' ' || wins
                        || ' ' || matches_picked || ' ' || stated_games || ' ' || kills || ' ' || deaths || ' '
                        || assists || ' ' || cs || ' ' || gold || ' ' || damage || ' ' || vision || ' '
                        || duration_s || ' @' || computed_at
                   FROM champion_stats_totals ORDER BY key_scope, platform, queue, patch, champion_id, role, remake, side",
            )?;
            let rows = stmt.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
            const KEY: &str = "key_scope, platform, queue, patch, champion_id, role, remake, side";
            let summed = format!(
                "SELECT {KEY}, sum(games), sum(wins), sum(matches_picked), sum(stated_games), sum(kills),
                        sum(deaths), sum(assists), sum(cs), sum(gold), sum(damage), sum(vision), sum(duration_s),
                        max(computed_at) FROM champion_stats GROUP BY {KEY}"
            );
            let totals = format!(
                "SELECT {KEY}, games, wins, matches_picked, stated_games, kills, deaths, assists, cs, gold, damage,
                        vision, duration_s, computed_at FROM champion_stats_totals"
            );
            let drift = c.query_row(
                &format!(
                    "SELECT (SELECT count(*) FROM ({totals} EXCEPT {summed}))
                          + (SELECT count(*) FROM ({summed} EXCEPT {totals}))"
                ),
                [],
                |r| r.get(0),
            )?;
            let ddl: String = c.query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'champion_stats_totals'",
                [],
                |r| r.get(0),
            )?;
            let slice = c.query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = 'champion_stats_slice'",
                [],
                |r| r.get(0),
            )?;
            let stats = c.query_row("SELECT count(*) FROM champion_stats", [], |r| r.get(0))?;
            Ok::<_, DbError>((rows, drift, ddl, slice, stats))
        })
        .await
        .expect("read");
    assert_eq!(
        rows,
        [
            "kr 14.17 blue 0: 5 2 5 5 2 2 2 2 2 2 2 2 @50",
            "kr 14.18 blue 0: 6 3 6 5 111 222 333 444 555 666 777 888 @300",
            "kr 14.18 red 0: 4 4 4 4 1 1 1 1 1 1 1 1 @100",
            "kr 14.18 blue 1: 1 1 1 0 0 0 0 0 0 0 0 0 @100",
            "oc1 14.18 blue 0: 6 3 6 6 3 3 3 3 3 3 3 3 @100",
        ]
    );
    assert_eq!(drift, 0);
    assert!(ddl.trim_end().ends_with("WITHOUT ROWID"), "{ddl}");
    assert_eq!(slice, 0, "champion_stats_slice is dropped");
    assert_eq!(stats, 7, "champion_stats keeps its rows");
}

/// V0026 (FLT-03, ADR-170) backfills each aggregated slice's floor totals as
/// a rebuild counts them: a match once in every floor at or below its best
/// stamped player, none for a match of UNKNOWN or unstamped players, a ban
/// by both teams once, only matches archived by the slice's recompute, only
/// slices that exist.
#[tokio::test]
async fn v0026_backfills_the_floors_of_every_aggregated_slice() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    {
        let mut conn = Connection::open(&path).expect("open");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(25))
            .run(&mut conn)
            .expect("to V0025");
        let mut sql = String::from(
            "INSERT INTO matches (match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size, archived_at,
               game_duration, remake, facts_version) VALUES
               ('KR_1', 'asia', '14.18', 420, 1, x'00', 1, 50, 1500, 0, 3),
               ('KR_2', 'asia', '14.18', 420, 1, x'00', 1, 50, 1500, 0, 3),
               ('KR_3', 'asia', '14.18', 420, 1, x'00', 1, 50, 1500, 0, 3),
               ('KR_4', 'asia', '14.18', 420, 1, x'00', 1, 50, 200, 1, 3),
               ('KR_5', 'asia', '14.18', 440, 1, x'00', 1, 50, 1500, 0, 3),
               ('KR_6', 'asia', '14.17', 420, 1, x'00', 1, 50, 1500, 0, 3),
               ('KR_9', 'asia', '14.18', 420, 1, x'00', 1, 200, 1500, 0, 3),
               ('OC1_1', 'sea', '14.18', 420, 1, x'00', 1, 50, 1500, 0, 3);
             INSERT INTO match_bans (match_id, team_id, pick_turn, champion_id) VALUES
               ('KR_1', 100, 1, 9), ('KR_1', 200, 6, 9), ('KR_2', 100, 1, 10), ('KR_3', 100, 1, 11);
             INSERT INTO analytics_slices (key_scope, platform, queue, tier, patch, remake, matches, computed_at) VALUES
               ('s', 'kr', 'RANKED_SOLO_5x5', 'MASTER', '14.18', 0, 1, 100),
               ('s', 'kr', 'RANKED_SOLO_5x5', 'EMERALD', '14.18', 1, 1, 100),
               ('s', 'oc1', 'RANKED_SOLO_5x5', 'MASTER', '14.18', 0, 1, 100);
             INSERT INTO match_facts (match_id, key_scope, puuid, team_id, champion_id, win, facts_version, tier) VALUES
               ('KR_1', 's', 'A', 100, 1, 1, 3, 'MASTER'), ('KR_1', 's', 'B', 200, 2, 0, 3, 'GRANDMASTER'),
               ('KR_1', 's', 'C', 200, 3, 0, 3, 'UNKNOWN'), ('KR_1', 's', 'D', 100, 4, 1, 3, NULL),
               ('KR_3', 's', 'U1', 100, 1, 1, 3, 'UNKNOWN'), ('KR_3', 's', 'U2', 200, 2, 0, 3, NULL),
               ('KR_4', 's', 'E', 100, 1, 1, 3, 'EMERALD'),
               ('KR_5', 's', 'F', 100, 1, 1, 3, 'GOLD'),
               ('KR_6', 's', 'F', 100, 1, 1, 3, 'GOLD'),
               ('KR_9', 's', 'A', 100, 1, 1, 3, 'MASTER'),
               ('OC1_1', 's', 'O', 100, 1, 1, 3, 'MASTER')",
        );
        // KR_2 has a player in every tier, so it is in every floor.
        for (i, t) in crate::riot::ladder::tiers().enumerate() {
            sql.push_str(&format!(
                ", ('KR_2', 's', 'T{i}', {}, {}, 1, 3, '{t}')",
                100 + 100 * (i % 2),
                20 + i
            ));
        }
        sql.push(';');
        conn.execute_batch(&sql).expect("seed");
    }
    let db = Db::open(&path, 1).expect("migrate");
    let read = |db: Db| async move {
        db.read(|c| {
            let rows = |sql: &str| -> Result<Vec<String>, DbError> {
                let mut stmt = c.prepare(sql)?;
                let out = stmt.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
                Ok(out)
            };
            Ok::<_, DbError>((
                rows(
                    "SELECT platform || ' ' || patch || ' ' || remake || ' ' || group_concat(floor_tier || '=' || matches, ',')
                       || ' @' || max(computed_at)
                       FROM (SELECT * FROM analytics_floor_totals ORDER BY floor_tier)
                      GROUP BY platform, queue, patch, remake ORDER BY platform, remake",
                )?,
                rows(
                    "SELECT champion_id || ' ' || group_concat(floor_tier || '=' || bans, ',')
                       FROM (SELECT * FROM champion_ban_floor_totals ORDER BY floor_tier)
                      GROUP BY champion_id ORDER BY champion_id",
                )?,
            ))
        })
        .await
        .expect("read")
    };
    let (floors, bans) = read(db.clone()).await;
    assert_eq!(
        floors,
        [
            "kr 14.18 0 BRONZE=2,CHALLENGER=1,DIAMOND=2,EMERALD=2,GOLD=2,GRANDMASTER=2,IRON=2,MASTER=2,PLATINUM=2,SILVER=2 @100",
            "kr 14.18 1 BRONZE=1,EMERALD=1,GOLD=1,IRON=1,PLATINUM=1,SILVER=1 @100",
            "oc1 14.18 0 BRONZE=1,DIAMOND=1,EMERALD=1,GOLD=1,IRON=1,MASTER=1,PLATINUM=1,SILVER=1 @100",
        ]
    );
    assert_eq!(
        bans,
        [
            "9 BRONZE=1,DIAMOND=1,EMERALD=1,GOLD=1,GRANDMASTER=1,IRON=1,MASTER=1,PLATINUM=1,SILVER=1",
            "10 BRONZE=1,CHALLENGER=1,DIAMOND=1,EMERALD=1,GOLD=1,GRANDMASTER=1,IRON=1,MASTER=1,PLATINUM=1,SILVER=1",
        ]
    );
    let (ddl, temp): (Vec<String>, i64) = db
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT sql FROM sqlite_master WHERE type = 'table'
                   AND name IN ('analytics_floor_totals', 'champion_ban_floor_totals')",
            )?;
            let ddl = stmt
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            let temp = c.query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'v26_top'",
                [],
                |r| r.get(0),
            )?;
            Ok::<_, DbError>((ddl, temp))
        })
        .await
        .expect("ddl");
    assert_eq!(ddl.len(), 2);
    assert!(
        ddl.iter().all(|d| d.trim_end().ends_with("WITHOUT ROWID")),
        "{ddl:?}"
    );
    assert_eq!(temp, 0);

    // A rebuild of the kr ladder at the slices' time counts the same, once
    // KR_9 (archived after that recompute) is gone.
    db.write(|c| {
        c.execute("DELETE FROM matches WHERE match_id = 'KR_9'", [])?;
        let s = crate::archive::analytics::Scope {
            key_scope: "s".into(),
            platform: "kr".into(),
            queue: "RANKED_SOLO_5x5".into(),
            queue_id: 420,
            patches: Some(vec!["14.18".into()]),
            now: 100,
        };
        crate::archive::analytics::rebuild_champions(c, &s)?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("rebuild");
    assert_eq!(read(db.clone()).await, (floors, bans));
}

/// V0027 (FLT-04, ADR-171) creates the set builds against a lane opponent,
/// empty (no backfill: the next rebuild fills them), WITHOUT ROWID, keyed as
/// champion_matchups up to the opponent and champion_builds after it.
#[tokio::test]
async fn v0027_creates_the_matchup_build_tables() {
    let (_dir, db) = open_temp(1);
    let got: Vec<(String, String, i64, Vec<String>)> = db
        .read(|c| {
            let mut out = vec![];
            for t in ["champion_matchup_builds", "champion_matchup_build_parts"] {
                let ddl: String =
                    c.query_row("SELECT sql FROM sqlite_master WHERE name = ?1", [t], |r| r.get(0))?;
                let rows: i64 = c.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0))?;
                let mut stmt = c.prepare(&format!(
                    "SELECT name FROM pragma_table_info('{t}') WHERE pk > 0 ORDER BY pk"
                ))?;
                let key = stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<String>, _>>()?;
                out.push((t.to_string(), ddl, rows, key));
            }
            Ok::<_, DbError>(out)
        })
        .await
        .expect("ddl");
    let head = "key_scope platform queue patch champion_id role opponent_id remake core";
    for (t, ddl, rows, key) in got {
        assert!(ddl.trim_end().ends_with("WITHOUT ROWID"), "{t}: {ddl}");
        assert_eq!(rows, 0, "{t} is not backfilled");
        let want = if t == "champion_matchup_builds" {
            format!("{head} tier side")
        } else {
            format!("{head} part value tier side")
        };
        assert_eq!(key.join(" "), want, "{t}");
    }
}

/// V0029 (THR-03, ADR-182): the stamp tables start empty; the runs keep
/// their rows as rebuilds; the trigger records, for a counted player whose
/// tier moves, one row per step that counted them, at the old tier, and
/// nothing for an uncounted match or an unchanged tier.
#[tokio::test]
async fn v0029_creates_the_stamp_tables_and_the_tier_trigger() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    {
        let mut conn = Connection::open(&path).expect("open");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(28))
            .run(&mut conn)
            .expect("to V0028");
        conn.execute_batch(
            "INSERT INTO analytics_runs (key_scope, platform, queue, at, status, ms, steps, rows, games)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', 5, 'completed', 9, '{}', '{}', 3);
             INSERT INTO matches (match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size, archived_at)
               VALUES ('KR_1', 'asia', '14.18', 420, 1, x'00', 1, 1), ('KR_2', 'asia', '14.18', 420, 1, x'00', 1, 1);
             INSERT INTO match_facts (match_id, key_scope, puuid, team_id, champion_id, win, facts_version, tier) VALUES
               ('KR_1', 's', 'A', 100, 1, 1, 4, 'UNKNOWN'), ('KR_1', 's', 'B', 200, 2, 0, 4, 'MASTER'),
               ('KR_2', 's', 'C', 100, 1, 1, 4, 'UNKNOWN');",
        )
        .expect("seed");
    }
    let db = Db::open(&path, 1).expect("to V0029");
    let got = db
        .write(|c| {
            let empty: i64 = c.query_row(
                "SELECT (SELECT count(*) FROM analytics_counted) + (SELECT count(*) FROM analytics_retract)
                      + (SELECT count(*) FROM analytics_stamped)",
                [],
                |r| r.get(0),
            )?;
            let run: (String, i64) =
                c.query_row("SELECT kind, games FROM analytics_runs", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
            // KR_1 counted by champions (1) and items (4); KR_2 by nothing.
            c.execute_batch(
                "INSERT INTO analytics_counted (match_id, key_scope, bits) VALUES ('KR_1', 's', 5), ('KR_2', 's', 0);
                 UPDATE match_facts SET tier = 'MASTER' WHERE puuid = 'B';
                 UPDATE match_facts SET tier = 'MASTER' WHERE tier = 'UNKNOWN';
                 UPDATE match_facts SET tier = 'GRANDMASTER' WHERE puuid = 'A';",
            )?;
            let mut stmt =
                c.prepare("SELECT match_id, puuid, step, tier FROM analytics_retract ORDER BY match_id, puuid, step")?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(format!(
                        "{} {} {} {}",
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, DbError>((empty, run, rows))
        })
        .await
        .expect("trigger");
    assert_eq!(got.0, 0, "empty");
    assert_eq!(got.1, ("rebuild".to_string(), 3), "the run kept, as a rebuild");
    // A moved twice; the first move (from UNKNOWN) is kept.
    assert_eq!(got.2, ["KR_1 A 1 UNKNOWN", "KR_1 A 4 UNKNOWN"]);
}

/// PERF-03: a cached analytics hit is proven by this counter not moving.
#[tokio::test]
async fn the_reads_counter_counts_every_read() {
    let (_dir, db) = open_temp(2);
    let before = db.reads();
    for _ in 0..3 {
        db.read(|c| Ok::<_, DbError>(c.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?))
            .await
            .unwrap();
    }
    db.write(|c| Ok::<_, DbError>(c.execute_batch("SELECT 1")?))
        .await
        .unwrap();
    assert_eq!(db.reads() - before, 3, "writes don't count");
}

/// ADR-180's overhead figure: a 1 M-row insert in one transaction, row by row and
/// as one statement, on a plain connection, without the progress stamps and with
/// them at several intervals.
/// `cargo test --release --lib progress_handler_overhead -- --ignored --nocapture`
#[test]
#[ignore = "timing, run by hand"]
fn progress_handler_overhead() {
    fn insert(ops: Option<i32>) -> (std::time::Duration, std::time::Duration) {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = Connection::open(dir.path().join("bench.db")).expect("open");
        apply_pragmas(&conn, WRITER_PRAGMAS).expect("pragmas");
        let stamps = Arc::new(Stamps::new());
        if let Some(ops) = ops {
            let s = Arc::clone(&stamps);
            conn.progress_handler(
                ops,
                Some(move || {
                    s.progress();
                    false
                }),
            )
            .expect("handler");
        }
        conn.execute_batch("CREATE TABLE t (a INTEGER PRIMARY KEY, b TEXT, c INTEGER)")
            .expect("table");
        let started = std::time::Instant::now();
        conn.execute_batch("BEGIN").expect("begin");
        {
            let mut stmt = conn
                .prepare_cached("INSERT INTO t (b, c) VALUES (?1, ?2)")
                .expect("prepare");
            for i in 0..1_000_000_i64 {
                stmt.execute(params![format!("row-{i}"), i * 7]).expect("insert");
            }
        }
        conn.execute_batch("COMMIT").expect("commit");
        let one_by_one = started.elapsed();
        // The rebuild shape: one statement writing every row.
        let started = std::time::Instant::now();
        conn.execute_batch("CREATE TABLE u AS SELECT a, b, c * 2 AS c FROM t ORDER BY c DESC")
            .expect("bulk");
        (one_by_one, started.elapsed())
    }
    // Interleaved rounds, so drift in the machine's speed lands on every setting.
    let settings = [None, Some(1000), Some(100), Some(10)];
    let mut rows = vec![Vec::new(); settings.len()];
    let mut bulk = vec![Vec::new(); settings.len()];
    for _ in 0..11 {
        for (k, ops) in settings.iter().enumerate() {
            let (r, b) = insert(*ops);
            rows[k].push(r);
            bulk[k].push(b);
        }
    }
    let median = |v: &mut Vec<std::time::Duration>| {
        v.sort();
        v[v.len() / 2]
    };
    let (base_rows, base_bulk) = (median(&mut rows[0]), median(&mut bulk[0]));
    for (k, ops) in settings.iter().enumerate() {
        let (r, b) = (median(&mut rows[k]), median(&mut bulk[k]));
        let pct = |x: std::time::Duration, base: std::time::Duration| {
            100.0 * (x.as_secs_f64() / base.as_secs_f64() - 1.0)
        };
        println!(
            "ops={ops:?} row-by-row median={r:?} ({:+.1} %) bulk median={b:?} ({:+.1} %)",
            pct(r, base_rows),
            pct(b, base_bulk)
        );
    }
}

/// A write that blocks the writer until `release` is sent, after telling `started`.
fn hold_writer(db: &Db) -> (std::sync::mpsc::Sender<()>, tokio::task::JoinHandle<()>) {
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let db = db.clone();
    let task = tokio::spawn(async move {
        db.write(move |_| {
            let _ = started_tx.send(());
            let _ = wait.recv();
            Ok::<_, DbError>(())
        })
        .await
        .expect("held write");
    });
    started_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the held write started");
    (release, task)
}

async fn wait_for_idle_writer(db: &Db) {
    for _ in 0..500 {
        if !db.writer_status().busy() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    panic!("writer still busy: {:?}", db.writer_status());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writer_status_goes_idle_busy_idle_and_counts_the_queue() {
    let (_dir, db) = open_temp(1);
    db.write(|c| c.execute_batch("SELECT 1").map_err(DbError::from))
        .await
        .expect("warm-up write");
    wait_for_idle_writer(&db).await;
    let idle = db.writer_status();
    assert_eq!(idle.busy_since, None);
    assert_eq!(idle.busy_for, None);
    assert_eq!(idle.queued, 0);
    assert!(idle.last_finished > 0 && idle.last_progress > 0, "{idle:?}");

    let (release, held) = hold_writer(&db);
    let busy = db.writer_status();
    assert!(busy.busy(), "{busy:?}");
    // Unix times are derived per read, so two reads may differ by a millisecond.
    assert!(busy.busy_since.expect("busy_since") + 1 >= idle.last_finished);
    assert_eq!(busy.queued, 0);

    let queued: Vec<_> = (0..3)
        .map(|_| {
            let db = db.clone();
            tokio::spawn(async move { db.write(|_| Ok::<_, DbError>(())).await })
        })
        .collect();
    for _ in 0..500 {
        if db.writer_status().queued == 3 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    assert_eq!(db.writer_status().queued, 3);

    release.send(()).expect("release");
    held.await.expect("held");
    for q in queued {
        q.await.expect("join").expect("queued write");
    }
    wait_for_idle_writer(&db).await;
    let after = db.writer_status();
    assert_eq!((after.busy_since, after.queued), (None, 0));
    assert_eq!(
        after.finished,
        busy.finished + 4,
        "the held write and the three queued"
    );
    assert!(after.last_finished + 1 >= busy.busy_since.expect("busy_since"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_work_stamps_progress_and_a_sleep_does_not() {
    let (_dir, db) = open_temp(1);
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let job = {
        let db = db.clone();
        tokio::spawn(async move {
            db.write(move |c| {
                c.execute_batch("CREATE TABLE t (a INTEGER)")?;
                std::thread::sleep(std::time::Duration::from_millis(150));
                let _ = tx.send(());
                let _ = wait.recv();
                // Executing for a while: progress keeps up.
                c.execute_batch(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300000) \
                     INSERT INTO t SELECT i FROM n",
                )?;
                Ok::<_, DbError>(())
            })
            .await
        })
    };
    rx.recv_timeout(std::time::Duration::from_secs(5)).expect("slept");
    // The sleep left no progress behind it.
    let stuck = db.writer_status();
    assert!(stuck.busy());
    assert!(
        stuck.since_progress.expect("stamped") >= std::time::Duration::from_millis(100),
        "{stuck:?}"
    );
    go.send(()).expect("go");
    job.await.expect("join").expect("job");
    let done = db.writer_status();
    assert!(
        done.last_progress >= stuck.last_progress + 100,
        "{stuck:?} {done:?}"
    );
}

/// Writes that each wait out `busy_timeout` back to back must not look fresh
/// because each one starts: only a job that finds the writer idle is progress.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_queued_behind_another_inherits_its_stamps() {
    let (_dir, db) = open_temp(1);
    let (release, held) = hold_writer(&db);
    let first = db.writer_status();
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let second = {
        let db = db.clone();
        tokio::spawn(async move {
            db.write(move |_| {
                let _ = started_tx.send(());
                let _ = wait.recv();
                Ok::<_, DbError>(())
            })
            .await
        })
    };
    for _ in 0..500 {
        if db.writer_status().queued == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    release.send(()).expect("release");
    started_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the queued write started");
    let s = db.writer_status();
    assert!(s.busy(), "{s:?}");
    // Unix times are derived per read and may differ by a millisecond.
    assert!(
        s.last_progress.abs_diff(first.last_progress) <= 1,
        "{first:?} {s:?}"
    );
    assert!(
        s.since_progress.expect("stamped") >= std::time::Duration::from_millis(150),
        "{s:?}"
    );
    go.send(()).expect("go");
    held.await.expect("held");
    second.await.expect("join").expect("second");

    // Idle again: the next job is fresh.
    wait_for_idle_writer(&db).await;
    let (release, held) = hold_writer(&db);
    assert!(db.writer_status().since_progress.expect("stamped") < std::time::Duration::from_millis(100));
    release.send(()).expect("release");
    held.await.expect("held");
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_writer_cpu_clock_counts_work_and_not_sleep() {
    let (_dir, db) = open_temp(1);
    let before = db.writer_cpu_time().expect("a CPU clock on Linux");
    db.write(|_| {
        std::thread::sleep(std::time::Duration::from_millis(200));
        Ok::<_, DbError>(())
    })
    .await
    .expect("sleep");
    let slept = db.writer_cpu_time().expect("clock");
    assert!(
        slept - before < std::time::Duration::from_millis(50),
        "{before:?} {slept:?}"
    );
    db.write(|_| {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(200);
        let mut x = 0_u64;
        while std::time::Instant::now() < until {
            x = std::hint::black_box(x.wrapping_add(1));
        }
        Ok::<_, DbError>(())
    })
    .await
    .expect("spin");
    let worked = db.writer_cpu_time().expect("clock");
    assert!(
        worked - slept >= std::time::Duration::from_millis(100),
        "{slept:?} {worked:?}"
    );
}

#[tokio::test]
async fn a_panicking_write_still_clears_busy_since() {
    let (_dir, db) = open_temp(1);
    let r = db.write(|_| -> Result<(), DbError> { panic!("boom") }).await;
    assert!(matches!(r, Err(DbError::WriterGone)));
    wait_for_idle_writer(&db).await;
    let s = db.writer_status();
    assert_eq!(s.busy_since, None);
    assert!(s.last_finished > 0);
}

/// THR-04 (ADR-185): V0030 adds the collect cursor, NULL on every ladder row
/// already there, and a crawl counter that starts at 0.
#[tokio::test]
async fn v0030_adds_the_collect_cursor() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    {
        let mut conn = Connection::open(&path).expect("open");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(29))
            .run(&mut conn)
            .expect("to V0029");
        conn.execute_batch(
            "INSERT INTO ladder_crawls (id, key_scope, platform, queue, tier_floor, started_at, backfills_enqueued)
               VALUES ('C1', 's', 'kr', 'RANKED_SOLO_5x5', 'MASTER', 1, 7);
             INSERT INTO ladder_entries (key_scope, platform, queue, puuid, tier, division, league_points,
                 wins, losses, first_seen_crawl_id, last_seen_crawl_id, updated_at)
               VALUES ('s', 'kr', 'RANKED_SOLO_5x5', 'A', 'MASTER', 'I', 10, 6, 4, 'C1', 'C1', 1);",
        )
        .expect("seed");
    }
    let db = Db::open(&path, 1).expect("to V0030");
    let got = db
        .read(|c| {
            let entry: (i64, Option<i64>, Option<i64>) = c.query_row(
                "SELECT wins + losses, collected_games, collected_at FROM ladder_entries WHERE puuid = 'A'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let crawl: (i64, i64) = c.query_row(
                "SELECT backfills_enqueued, players_skipped FROM ladder_crawls WHERE id = 'C1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok::<_, DbError>((entry, crawl))
        })
        .await
        .expect("read");
    assert_eq!(got, ((10, None, None), (7, 0)));
}

// ── AVL-04: the shutdown interrupt (ADR-211) ───────────────────────────────

/// A recursive count that runs for hours unless something stops it.
const ENDLESS: &str = "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 100000000000)
                       SELECT count(*) FROM r";

fn interrupted(e: &DbError) -> bool {
    matches!(
        e,
        DbError::Sqlite(rusqlite::Error::SqliteFailure(f, _))
            if f.code == rusqlite::ErrorCode::OperationInterrupted
    )
}

/// Until SQLite is executing on the writer's behalf (a progress stamp).
async fn executing(db: &Db) {
    for _ in 0..500 {
        let s = db.writer_status();
        if s.busy() && s.progress_from_sqlite {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the writer never started executing");
}

async fn marker_exists(db: &Db) -> bool {
    db.read(|c| {
        c.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'avl04_marker'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map_err(DbError::from)
    })
    .await
    .expect("read")
        > 0
}

#[tokio::test]
async fn interrupt_cancels_a_running_job_write_and_its_transaction_rolls_back() {
    let (_dir, db) = open_temp(1);
    let running = tokio::spawn(job_writes({
        let db = db.clone();
        async move {
            db.write(|c| {
                let tx = c.transaction()?;
                tx.execute_batch("CREATE TABLE avl04_marker (x); INSERT INTO avl04_marker VALUES (1);")?;
                tx.query_row(ENDLESS, [], |r| r.get::<_, i64>(0))?;
                tx.commit()?;
                Ok::<_, DbError>(())
            })
            .await
        }
    }));
    executing(&db).await;
    let stop = db.interrupt_job_writes(std::time::Duration::from_secs(5)).await;
    assert_eq!(stop, JobWriteStop::Interrupted);
    let err = running.await.expect("join").expect_err("interrupted");
    assert!(interrupted(&err), "{err:?}");
    assert!(!marker_exists(&db).await, "the job's transaction rolled back");
    assert!(!db.writer_status().busy());
    // The writer goes on: the next write is not interrupted.
    let n: i64 = db
        .write(|c| {
            c.query_row("SELECT 41 + 1", [], |r| r.get(0))
                .map_err(DbError::from)
        })
        .await
        .expect("next write");
    assert_eq!(n, 42);
}

#[tokio::test]
async fn the_interrupt_repeats_while_the_job_write_starts_another_statement() {
    let (_dir, db) = open_temp(1);
    let running = tokio::spawn(job_writes({
        let db = db.clone();
        async move {
            db.write(|c| {
                // A closure that swallows the first interrupt and goes on.
                let first = c.query_row(ENDLESS, [], |r| r.get::<_, i64>(0));
                assert!(first.is_err());
                c.query_row(ENDLESS, [], |r| r.get::<_, i64>(0))
                    .map_err(DbError::from)
            })
            .await
        }
    }));
    executing(&db).await;
    let stop = db.interrupt_job_writes(std::time::Duration::from_secs(5)).await;
    assert_eq!(stop, JobWriteStop::Interrupted);
    let err = running.await.expect("join").expect_err("interrupted twice");
    assert!(interrupted(&err), "{err:?}");
}

#[tokio::test]
async fn interrupt_leaves_a_write_made_outside_a_job_alone() {
    const N: i64 = 3_000_000;
    let (_dir, db) = open_temp(1);
    let running = tokio::spawn({
        let db = db.clone();
        async move {
            db.write(|c| {
                c.query_row(
                    &format!(
                        "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < {N})
                         SELECT count(*) FROM r"
                    ),
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(DbError::from)
            })
            .await
        }
    });
    executing(&db).await;
    assert!(!db.interrupt(), "no job write was running");
    assert_eq!(
        db.interrupt_job_writes(std::time::Duration::from_secs(1)).await,
        JobWriteStop::Idle
    );
    assert_eq!(running.await.expect("join").expect("not interrupted"), N);
}

#[tokio::test]
async fn job_writes_queued_before_the_interrupt_are_dropped_and_later_ones_run() {
    let (_dir, db) = open_temp(1);
    // Hold the writer with a write that is not a job's.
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
    while !db.writer_status().busy() {
        tokio::task::yield_now().await;
    }
    let queued = tokio::spawn(job_writes({
        let db = db.clone();
        async move {
            db.write(|c| {
                c.execute_batch("CREATE TABLE avl04_marker (x)")?;
                Ok::<_, DbError>(())
            })
            .await
        }
    }));
    while db.write_queued() == 0 {
        tokio::task::yield_now().await;
    }
    assert!(!db.interrupt(), "the running write is not a job's");
    release.send(()).expect("release");
    holder
        .await
        .expect("join")
        .expect("the holder is not interrupted");
    let err = queued.await.expect("join").expect_err("dropped");
    assert!(matches!(err, DbError::WriterGone), "{err:?}");
    assert!(!marker_exists(&db).await, "the dropped job write never ran");
    // A job write queued after the interrupt runs as usual.
    job_writes(db.write(|c| {
        c.execute_batch("CREATE TABLE avl04_marker (x)")?;
        Ok::<_, DbError>(())
    }))
    .await
    .expect("a later job write");
    assert!(marker_exists(&db).await);
}

// ── AVL-10: a write only its caller can use ─────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_caller_bound_write_whose_caller_left_while_it_queued_never_runs() {
    let (_dir, db) = open_temp(1);
    let (release, holder) = hold_writer(&db);
    let (ran, undone) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let queued = tokio::spawn({
        let (db, ran, undone) = (db.clone(), Arc::clone(&ran), Arc::clone(&undone));
        async move {
            db.write_for_caller(
                move |_| {
                    ran.store(true, Ordering::SeqCst);
                    Ok::<_, DbError>(7)
                },
                move |_, _| undone.store(true, Ordering::SeqCst),
            )
            .await
        }
    });
    while db.write_queued() == 0 {
        tokio::task::yield_now().await;
    }
    queued.abort();
    assert!(queued.await.expect_err("aborted").is_cancelled());
    release.send(()).expect("release");
    holder.await.expect("join");
    // Whatever was queued has had its turn by the time this returns.
    db.write(|_| Ok::<_, DbError>(())).await.expect("barrier");
    assert!(!ran.load(Ordering::SeqCst), "nobody was left to use it");
    assert!(!undone.load(Ordering::SeqCst), "nothing to undo");
}

#[tokio::test]
async fn a_caller_bound_write_whose_caller_leaves_while_it_runs_is_undone() {
    let (_dir, db) = open_temp(1);
    let (started, running) = std::sync::mpsc::channel::<()>();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let undone = Arc::new(std::sync::Mutex::new(None));
    let caller = tokio::spawn({
        let (db, undone) = (db.clone(), Arc::clone(&undone));
        async move {
            db.write_for_caller(
                move |c| {
                    c.execute_batch("CREATE TABLE avl10_marker (x)")?;
                    let _ = started.send(());
                    let _ = held.recv();
                    Ok::<_, DbError>(7)
                },
                move |c, unsent: Result<i32, DbError>| {
                    let dropped = c.execute_batch("DROP TABLE avl10_marker").is_ok();
                    *undone.lock().expect("lock") = Some((unsent.ok(), dropped));
                },
            )
            .await
        }
    });
    tokio::task::spawn_blocking(move || running.recv())
        .await
        .expect("join")
        .expect("the write started");
    caller.abort();
    assert!(caller.await.expect_err("aborted").is_cancelled());
    release.send(()).expect("release");
    db.write(|_| Ok::<_, DbError>(())).await.expect("barrier");
    assert_eq!(
        *undone.lock().expect("lock"),
        Some((Some(7), true)),
        "undone with the result nobody received, on the writer's connection"
    );
}

#[tokio::test]
async fn a_caller_bound_write_answers_its_caller_like_any_write() {
    let (_dir, db) = open_temp(1);
    let undone = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&undone);
    let n = db
        .write_for_caller(
            |c| {
                c.query_row("SELECT 41 + 1", [], |r| r.get::<_, i64>(0))
                    .map_err(DbError::from)
            },
            move |_, _| flag.store(true, Ordering::SeqCst),
        )
        .await
        .expect("write");
    assert_eq!(n, 42);
    assert!(!undone.load(Ordering::SeqCst));
}

// ── MIG-01: shipped migrations and old databases ───────────────────────────

/// The rows a SELECT returns, as SQLite holds them.
fn rows(c: &Connection, sql: &str) -> Vec<Vec<Value>> {
    let mut stmt = c.prepare(sql).expect(sql);
    let columns = stmt.column_count();
    stmt.query_map([], |r| (0..columns).map(|i| r.get(i)).collect())
        .expect(sql)
        .collect::<Result<_, _>>()
        .expect(sql)
}

/// [`rows`] for each query, each checked to return the number of rows given,
/// so a before-and-after comparison cannot pass on nothing.
fn snapshot(c: &Connection, queries: &[(&str, usize)]) -> Vec<Vec<Vec<Value>>> {
    queries
        .iter()
        .map(|(sql, expected)| {
            let got = rows(c, sql);
            assert_eq!(got.len(), *expected, "{sql}");
            got
        })
        .collect()
}

/// A one-column text SELECT.
fn texts(c: &Connection, sql: &str) -> Vec<String> {
    rows(c, sql)
        .into_iter()
        .map(|mut r| match r.remove(0) {
            Value::Text(t) => t,
            other => panic!("{sql}: {other:?}"),
        })
        .collect()
}

fn embedded_count() -> i64 {
    embedded::migrations::runner().get_migrations().len() as i64
}

const CHECKSUM_FILE: &str = "src/db/migration-checksums.txt";

/// `V0001__init <checksum>` as (version, name, checksum).
fn parse_saved_line(line: &str) -> Option<(i32, &str, u64)> {
    let mut fields = line.split_whitespace();
    let (migration, checksum) = (fields.next()?, fields.next()?);
    let (version, name) = migration.strip_prefix('V')?.split_once("__")?;
    let padded = version.len() >= 4 && version.bytes().all(|b| b.is_ascii_digit());
    if fields.next().is_some() || !padded || name.is_empty() {
        return None;
    }
    Some((version.parse().ok()?, name, checksum.parse().ok()?))
}

/// Everything wrong between the saved checksums and the embedded migrations,
/// each with what to do about it (CLAUDE.md, Database migrations). `embedded`
/// is (version, name, checksum) and may hold two files of one version.
fn migration_problems(saved: &str, embedded: &[(i32, String, u64)]) -> Vec<String> {
    let mut problems = Vec::new();
    // (version, name, checksum, line number)
    let mut lines: Vec<(i32, &str, u64, usize)> = Vec::new();
    for (i, line) in saved.lines().enumerate() {
        let (number, line) = (i + 1, line.trim());
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((version, name, checksum)) = parse_saved_line(line) else {
            problems.push(format!(
                "{CHECKSUM_FILE} line {number} is not `V<nnnn>__<name> <checksum>`: {line:?}. Fix that line."
            ));
            continue;
        };
        if let Some(first) = lines.iter().find(|l| l.0 == version) {
            problems.push(format!(
                "{CHECKSUM_FILE} line {number} repeats V{version:04}, saved on line {}. Keep one line per \
                 migration.",
                first.3
            ));
            continue;
        }
        if let Some(newer) = lines.iter().map(|l| l.0).max().filter(|v| *v > version) {
            problems.push(format!(
                "{CHECKSUM_FILE} line {number} is out of order: V{version:04} comes after V{newer:04}. Keep the \
                 lines ascending."
            ));
        }
        lines.push((version, name, checksum, number));
    }

    let shipped = |version: i32, name: &str| embedded.iter().any(|m| m.0 == version && m.1 == name);
    for &(version, name, checksum, _) in &lines {
        let id = format!("V{version:04}__{name}");
        match embedded.iter().find(|m| m.0 == version && m.1 == name) {
            None => problems.push(format!(
                "{id} was removed or renamed after it shipped. Restore it from main and put the change in a new \
                 migration (CLAUDE.md, Database migrations)."
            )),
            Some(m) if m.2 != checksum => problems.push(format!(
                "{id} changed after it shipped. Restore it with git checkout origin/main -- \
                 src/db/migrations/{id}.sql and put the change in a new migration."
            )),
            Some(_) => {}
        }
    }

    let newest = lines.iter().map(|l| l.0).max();
    for (version, name, checksum) in embedded {
        if lines.iter().any(|l| l.0 == *version && l.1 == name) {
            continue;
        }
        // A rename (the saved name is gone and one file has its number) is
        // reported above, once.
        let renamed = lines.iter().any(|l| l.0 == *version && !shipped(l.0, l.1))
            && embedded.iter().filter(|m| m.0 == *version).count() == 1;
        if renamed {
            continue;
        }
        let id = format!("V{version:04}__{name}");
        problems.push(match newest {
            Some(newest) if *version <= newest => format!(
                "{id} is numbered below the newest shipped migration V{newest:04}; refinery refuses it on any \
                 database already past V{newest:04}. Renumber it to V{:04}.",
                newest + 1
            ),
            _ => format!(
                "New migration {id} has no saved checksum. Append this line to {CHECKSUM_FILE}: {id} {checksum}"
            ),
        });
    }
    problems
}

#[test]
fn shipped_migrations_match_their_saved_checksums() {
    let mut embedded: Vec<(i32, String, u64)> = embedded::migrations::runner()
        .get_migrations()
        .iter()
        .map(|m| (m.version(), m.name().to_string(), m.checksum()))
        .collect();
    embedded.sort();
    let problems = migration_problems(include_str!("migration-checksums.txt"), &embedded);
    assert!(problems.is_empty(), "\n{}\n", problems.join("\n"));
}

fn made_up(migrations: &[(i32, &str, u64)]) -> Vec<(i32, String, u64)> {
    migrations
        .iter()
        .map(|&(v, n, c)| (v, n.to_string(), c))
        .collect()
}

#[test]
fn saved_checksums_that_match_have_no_problems() {
    let saved = "# a comment\n\nV0001__a 11\nV0003__c 33\n";
    assert_eq!(
        migration_problems(saved, &made_up(&[(1, "a", 11), (3, "c", 33)])),
        Vec::<String>::new()
    );
}

#[test]
fn a_removed_migration_is_reported() {
    assert_eq!(
        migration_problems("V0001__a 11\nV0002__b 22\n", &made_up(&[(1, "a", 11)])),
        [
            "V0002__b was removed or renamed after it shipped. Restore it from main and put the change in a new \
             migration (CLAUDE.md, Database migrations)."
        ]
    );
}

#[test]
fn a_renamed_migration_is_reported_once() {
    assert_eq!(
        migration_problems("V0001__a 11\n", &made_up(&[(1, "z", 11)])),
        [
            "V0001__a was removed or renamed after it shipped. Restore it from main and put the change in a new \
             migration (CLAUDE.md, Database migrations)."
        ]
    );
}

#[test]
fn a_changed_migration_is_reported() {
    assert_eq!(
        migration_problems("V0001__a 11\n", &made_up(&[(1, "a", 12)])),
        [
            "V0001__a changed after it shipped. Restore it with git checkout origin/main -- \
             src/db/migrations/V0001__a.sql and put the change in a new migration."
        ]
    );
}

#[test]
fn a_new_migration_below_the_newest_saved_one_is_reported() {
    assert_eq!(
        migration_problems(
            "V0001__a 11\nV0034__c 33\n",
            &made_up(&[(1, "a", 11), (31, "b", 22), (34, "c", 33)])
        ),
        [
            "V0031__b is numbered below the newest shipped migration V0034; refinery refuses it on any database \
             already past V0034. Renumber it to V0035."
        ]
    );
}

#[test]
fn a_second_file_with_a_shipped_number_is_told_to_renumber() {
    assert_eq!(
        migration_problems("V0034__a 11\n", &made_up(&[(34, "a", 11), (34, "b", 22)])),
        [
            "V0034__b is numbered below the newest shipped migration V0034; refinery refuses it on any database \
             already past V0034. Renumber it to V0035."
        ]
    );
}

#[test]
fn a_new_migration_is_told_which_line_to_append() {
    assert_eq!(
        migration_problems("V0001__a 11\n", &made_up(&[(1, "a", 11), (2, "b", 22)])),
        [
            "New migration V0002__b has no saved checksum. Append this line to src/db/migration-checksums.txt: \
             V0002__b 22"
        ]
    );
}

#[test]
fn an_unsorted_checksum_file_is_reported() {
    assert_eq!(
        migration_problems(
            "V0002__b 22\nV0001__a 11\n",
            &made_up(&[(1, "a", 11), (2, "b", 22)])
        ),
        [
            "src/db/migration-checksums.txt line 2 is out of order: V0001 comes after V0002. Keep the lines \
             ascending."
        ]
    );
}

#[test]
fn a_duplicated_checksum_line_is_reported() {
    assert_eq!(
        migration_problems("V0001__a 11\nV0001__a 11\n", &made_up(&[(1, "a", 11)])),
        [
            "src/db/migration-checksums.txt line 2 repeats V0001, saved on line 1. Keep one line per migration."
        ]
    );
}

#[test]
fn an_unparsable_checksum_line_is_reported_with_the_rest() {
    assert_eq!(
        migration_problems("# c\nV0001__a eleven\nV0002__b 23\n", &made_up(&[(2, "b", 22)])),
        [
            "src/db/migration-checksums.txt line 2 is not `V<nnnn>__<name> <checksum>`: \"V0001__a eleven\". Fix \
             that line.",
            "V0002__b changed after it shipped. Restore it with git checkout origin/main -- \
             src/db/migrations/V0002__b.sql and put the change in a new migration.",
        ]
    );
}

/// Made-up match ids for the three fixtures.
const SEEDED: [&str; 3] = ["OC1_900000001", "OC1_900000002", "KR_900000003"];

struct SeededMatch {
    id: &'static str,
    body: Vec<u8>,
    timeline: Option<Vec<u8>>,
}

/// A redacted fixture match (and its timeline) under made-up ids and puuids.
fn made_up_match(number: usize, body: &str, timeline: Option<&str>) -> SeededMatch {
    let parsed: serde_json::Value = serde_json::from_str(body).expect("fixture");
    let text = |v: &serde_json::Value| v.as_str().expect("fixture string").to_string();
    let original = text(&parsed["metadata"]["matchId"]);
    let puuids: Vec<String> = parsed["metadata"]["participants"]
        .as_array()
        .expect("participants")
        .iter()
        .map(text)
        .collect();
    let id = SEEDED[number - 1];
    let digits = |id: &str| id.split_once('_').expect("match id").1.to_string();
    let rewrite = |mut s: String| {
        s = s.replace(&digits(&original), &digits(id));
        for (i, puuid) in puuids.iter().enumerate() {
            s = s.replace(puuid.as_str(), &format!("made-up-{number}-{:02}", i + 1));
        }
        s.into_bytes()
    };
    SeededMatch {
        id,
        body: rewrite(body.to_string()),
        timeline: timeline.map(|t| rewrite(t.to_string())),
    }
}

/// Seed players, matches, timelines and facts through V0002's columns only, as
/// a P5 binary left them: rune pages in the keyed object shape (ADR-139) and
/// facts at version 1.
fn seed_archive(conn: &Connection) -> Vec<SeededMatch> {
    let seeded = vec![
        made_up_match(
            1,
            include_str!("../../tests/fixtures/builds/OC1_706102889.match.json"),
            Some(include_str!(
                "../../tests/fixtures/builds/OC1_706102889.timeline.json"
            )),
        ),
        made_up_match(
            2,
            include_str!("../../tests/fixtures/builds/OC1_711969250.match.json"),
            Some(include_str!(
                "../../tests/fixtures/builds/OC1_711969250.timeline.json"
            )),
        ),
        made_up_match(3, include_str!("../../tests/fixtures/matches/remake.json"), None),
    ];
    conn.execute_batch(
        r#"INSERT INTO players (key_scope, puuid, platform, game_name, tag_line, tracked, last_seen_match_id,
                                backfill_state, last_rank, in_game_id, updated_at) VALUES
             ('s', 'made-up-1-01', 'oc1', 'Made Up One', 'OC', 1, 'OC1_900000001',
              '{"done":false,"cursor":100,"limit":500}', '{"tier":"DIAMOND","rank":"I","lp":40}', 77, 1000),
             ('s', 'made-up-2-01', 'oc1', 'Made Up Two', 'OC', 0, NULL, NULL, NULL, NULL, 2000),
             ('s', 'made-up-3-01', 'kr', NULL, NULL, 0, NULL, '{"done":true}', NULL, NULL, 3000);"#,
    )
    .expect("players");
    for (i, m) in seeded.iter().enumerate() {
        let meta = matches::extract(&m.body).expect("meta");
        conn.execute(
            "INSERT INTO matches (match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size, archived_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                m.id,
                if m.id.starts_with("KR_") { "asia" } else { "sea" },
                meta.patch,
                meta.queue_id,
                meta.game_end_ms,
                zstd::encode_all(m.body.as_slice(), ZSTD_LEVEL).expect("zstd"),
                m.body.len() as i64,
                1000 + i as i64,
            ],
        )
        .expect("match");
        if let Some(timeline) = &m.timeline {
            conn.execute(
                "INSERT INTO timelines (match_id, body_zstd) VALUES (?1, ?2)",
                params![
                    m.id,
                    zstd::encode_all(timeline.as_slice(), ZSTD_LEVEL).expect("zstd")
                ],
            )
            .expect("timeline");
        }
        for f in facts::extract(&m.body).expect("facts") {
            let runes = f.runes.as_ref().map(|r| {
                serde_json::json!({"primaryStyle": r.primary_style, "keystone": r.keystone, "subStyle": r.sub_style,
                                   "perks": r.perks, "statPerks": r.stat_perks})
                .to_string()
            });
            conn.execute(
                "INSERT INTO match_facts (match_id, key_scope, puuid, team_id, position, champion_id, win, kills,
                   deaths, assists, items, runes, summoners, facts_version)
                 VALUES (?1, 's', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1)",
                params![
                    m.id,
                    f.puuid,
                    f.team_id,
                    f.position,
                    f.champion_id,
                    f.win,
                    f.kills,
                    f.deaths,
                    f.assists,
                    f.items_json(),
                    runes,
                    f.summoners_json()
                ],
            )
            .expect("fact");
        }
    }
    seeded
}

/// Every V0002 column of the archive and its players.
const ARCHIVE_KEPT: [(&str, usize); 4] = [
    (
        "SELECT key_scope, puuid, platform, game_name, tag_line, tracked, last_seen_match_id, backfill_state,
                last_rank, in_game_id, updated_at FROM players ORDER BY puuid",
        3,
    ),
    (
        "SELECT match_id, region, patch, queue_id, game_end_ms, body_zstd, body_size, archived_at
           FROM matches ORDER BY match_id",
        3,
    ),
    ("SELECT match_id, body_zstd FROM timelines ORDER BY match_id", 2),
    (
        "SELECT match_id, key_scope, puuid, team_id, position, champion_id, win, kills, deaths, assists, items,
                runes, summoners, facts_version FROM match_facts ORDER BY match_id, puuid",
        30,
    ),
];

/// The stored match and timeline bodies decompress to what was seeded.
fn assert_bodies(c: &Connection, seeded: &[SeededMatch]) {
    let body = |table: &str, id: &str| -> Option<Vec<u8>> {
        c.query_row(
            &format!("SELECT body_zstd FROM {table} WHERE match_id = ?1"),
            [id],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .optional()
        .expect("body")
        .map(|b| zstd::decode_all(b.as_slice()).expect("zstd"))
    };
    for m in seeded {
        assert_eq!(body("matches", m.id).as_ref(), Some(&m.body), "{}", m.id);
        assert_eq!(body("timelines", m.id), m.timeline, "{}", m.id);
    }
}

fn table_ddl(c: &Connection, table: &str) -> String {
    c.query_row("SELECT sql FROM sqlite_master WHERE name = ?1", [table], |r| {
        r.get(0)
    })
    .expect(table)
}

fn row_count(c: &Connection, table: &str) -> i64 {
    c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .expect(table)
}

/// A fact row as `match_facts` should hold it after a re-extraction.
fn stored_fact(match_id: &str, f: &Fact) -> Vec<Value> {
    vec![
        match_id.to_string().into(),
        f.puuid.clone().into(),
        f.team_id.into(),
        f.position.clone().into(),
        f.champion_id.into(),
        f.win.into(),
        f.kills.into(),
        f.deaths.into(),
        f.assists.into(),
        f.items_json().into(),
        f.runes_json().into(),
        f.summoners_json().into(),
        f.cs.into(),
        f.gold.into(),
        f.damage.into(),
        f.vision.into(),
        facts::FACTS_VERSION.into(),
        Value::Null,
    ]
}

/// MIG-01: an archive written at V0002 upgrades through every later migration
/// with its players, matches, timelines and facts as they were. V0004 and
/// V0005 replace V0002's ladder and champion tables, which nothing had written
/// (ADR-054, ADR-056), so their rows do not survive; the ladder is proven from
/// V0005 below.
#[tokio::test]
async fn an_archive_from_v0002_upgrades_and_keeps_its_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    let (seeded, before) = {
        let mut conn = Connection::open(&path).expect("open");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(2))
            .run(&mut conn)
            .expect("to V0002");
        let seeded = seed_archive(&conn);
        conn.execute_batch(
            "INSERT INTO ladder_crawls (id, platform, queue, phase, tier_floor, started_at, finished_at, stats)
               VALUES ('c1', 'oc1', 'RANKED_SOLO_5x5', 'done', 'DIAMOND', 1, 2, '{}');
             INSERT INTO ladder_entries (crawl_id, key_scope, puuid, tier, division, lp, wins, losses)
               VALUES ('c1', 's', 'made-up-1-01', 'DIAMOND', 'I', 40, 10, 5);
             INSERT INTO crawl_match_ids (crawl_id, match_id) VALUES ('c1', 'OC1_900000001');
             INSERT INTO champion_stats (patch, queue_id, champion_id, position, games, wins, bans)
               VALUES ('16.14', 420, 1, 'MIDDLE', 2, 1, 0);
             INSERT INTO champion_matchups (patch, queue_id, position, champion_id, vs_champion_id, games, wins)
               VALUES ('16.14', 420, 'MIDDLE', 1, 2, 2, 1);
             INSERT INTO champion_builds (patch, queue_id, champion_id, position, build_hash, items, games, wins)
               VALUES ('16.14', 420, 1, 'MIDDLE', 'h', '[3157]', 2, 1);",
        )
        .expect("ladder and champions");
        let before = snapshot(&conn, &ARCHIVE_KEPT);
        (Arc::new(seeded), before)
    };
    let db = Db::open(&path, 1).expect("upgrade");
    let bodies = Arc::clone(&seeded);
    db.read(move |c| {
        assert_eq!(snapshot(c, &ARCHIVE_KEPT), before);
        assert_bodies(c, &bodies);
        // V0003, V0005, V0019 and V0023 add columns and fill none of them.
        for (sql, expected, columns) in [
            (
                "SELECT game_duration, remake, facts_version, packed_at, offloaded_at FROM matches",
                3,
                5,
            ),
            ("SELECT cs, gold, damage, vision, tier FROM match_facts", 30, 5),
            ("SELECT packed_at, offloaded_at FROM timelines", 2, 2),
        ] {
            assert_eq!(rows(c, sql), vec![vec![Value::Null; columns]; expected], "{sql}");
        }
        assert!(rows(c, "SELECT 1 FROM pragma_foreign_key_list('timelines')").is_empty());
        assert!(table_ddl(c, "match_facts").trim_end().ends_with("WITHOUT ROWID"));
        for (table, column) in [
            ("ladder_crawls", "key_scope"),
            ("ladder_entries", "league_points"),
            ("crawl_match_ids", "match_id"),
            ("champion_stats", "side"),
            ("champion_matchups", "side"),
            ("champion_builds", "side"),
        ] {
            assert!(table_ddl(c, table).contains(column), "{table} has no {column}");
            assert_eq!(row_count(c, table), 0, "{table}");
        }
        // No slice existed, so no backfill had anything to count.
        for table in [
            "analytics_match_totals",
            "champion_ban_totals",
            "analytics_unsplit",
            "champion_stats_totals",
            "analytics_floor_totals",
            "champion_ban_floor_totals",
        ] {
            assert_eq!(row_count(c, table), 0, "{table}");
        }
        Ok::<_, DbError>(())
    })
    .await
    .expect("read");

    // What facts:reextract then does with the stored bodies.
    let bodies = Arc::clone(&seeded);
    db.write(move |c| {
        for m in bodies.iter() {
            let blob: Vec<u8> =
                c.query_row("SELECT body_zstd FROM matches WHERE match_id = ?1", [m.id], |r| {
                    r.get(0)
                })?;
            let body = zstd::decode_all(blob.as_slice()).expect("zstd");
            matches::write_derived(c, m.id, "s", &matches::derive(&body).expect("derive"))?;
        }
        Ok::<_, DbError>(())
    })
    .await
    .expect("re-extract");
    let mut expected: Vec<Vec<Value>> = seeded
        .iter()
        .flat_map(|m| {
            let facts = facts::extract(&m.body).expect("facts");
            assert!(facts.iter().any(|f| f.runes.is_some()), "{}", m.id);
            facts.into_iter().map(|f| stored_fact(m.id, &f))
        })
        .collect();
    // By match id, then puuid: the order the rows are read in.
    expected.sort_by_key(|r| format!("{:?} {:?}", r[0], r[1]));
    let got = db
        .read(|c| {
            Ok::<_, DbError>(rows(
                c,
                "SELECT match_id, puuid, team_id, position, champion_id, win, kills, deaths, assists, items, runes,
                        summoners, cs, gold, damage, vision, facts_version, tier
                   FROM match_facts ORDER BY match_id, puuid",
            ))
        })
        .await
        .expect("facts");
    assert_eq!(expected.len(), 30);
    assert_eq!(got, expected);
    assert!(
        matches!(&got[0][10], Value::Text(runes) if runes.starts_with('[')),
        "runes are the positional array: {:?}",
        got[0][10]
    );
}

/// MIG-01: a ladder and its analytics written from V0005, the first schema that
/// has them in the shape the app wrote, upgrade with every source row kept and
/// the derived tables holding what V0015 to V0026 define.
#[tokio::test]
async fn a_ladder_from_v0005_upgrades_and_keeps_its_rows() {
    const LADDER_KEPT: [(&str, usize); 6] = [
        (
            "SELECT id, key_scope, platform, queue, tier_floor, status, phase, started_at, finished_at,
                    pages_fetched, entries_seen, players_discovered, backfills_enqueued, match_ids_seen,
                    matches_queued, legs_failed FROM ladder_crawls ORDER BY id",
            2,
        ),
        (
            "SELECT key_scope, platform, queue, puuid, tier, division, league_points, wins, losses, veteran,
                    inactive, fresh_blood, hot_streak, first_seen_crawl_id, last_seen_crawl_id, updated_at
               FROM ladder_entries ORDER BY platform, puuid",
            3,
        ),
        ("SELECT crawl_id, leg, cursor FROM crawl_legs ORDER BY leg", 2),
        (
            "SELECT crawl_id, match_id FROM crawl_match_ids ORDER BY match_id",
            2,
        ),
        (
            "SELECT match_id, team_id, pick_turn, champion_id FROM match_bans ORDER BY match_id, team_id, pick_turn",
            28,
        ),
        (
            "SELECT match_id, game_duration, remake, facts_version FROM matches ORDER BY match_id",
            3,
        ),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("riot-proxy.db");
    let (seeded, archive, ladder) = {
        let mut conn = Connection::open(&path).expect("open");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(5))
            .run(&mut conn)
            .expect("to V0005");
        let seeded = seed_archive(&conn);
        for m in &seeded {
            let extras = facts::extras(&m.body).expect("extras");
            let meta = matches::extract(&m.body).expect("meta");
            conn.execute(
                "UPDATE matches SET game_duration = ?2, remake = ?3, facts_version = 3 WHERE match_id = ?1",
                params![m.id, meta.game_duration_s, extras.remake],
            )
            .expect("remake");
            facts::write_bans(&conn, m.id, &extras.bans).expect("bans");
        }
        conn.execute_batch(
            "INSERT INTO ladder_crawls (id, key_scope, platform, queue, tier_floor, status, phase, started_at,
               finished_at, pages_fetched, entries_seen, players_discovered, backfills_enqueued, match_ids_seen,
               matches_queued, legs_failed) VALUES
               ('c1', 's', 'oc1', 'RANKED_SOLO_5x5', 'DIAMOND', 'completed', 'archive', 1, 2, 3, 4, 5, 6, 7, 8, 9),
               ('c2', 's', 'oc1', 'RANKED_SOLO_5x5', 'MASTER', 'running', 'collect', 10, NULL, 1, 2, 1, 0, 2, 0, 0);
             INSERT INTO ladder_entries (key_scope, platform, queue, puuid, tier, division, league_points, wins,
               losses, veteran, inactive, fresh_blood, hot_streak, first_seen_crawl_id, last_seen_crawl_id,
               updated_at) VALUES
               ('s', 'oc1', 'RANKED_SOLO_5x5', 'made-up-1-01', 'MASTER', 'I', 120, 50, 40, 1, 0, 0, 1, 'c1', 'c2', 11),
               ('s', 'oc1', 'RANKED_SOLO_5x5', 'made-up-2-01', 'DIAMOND', 'II', 20, 10, 9, 0, 1, 1, 0, 'c1', 'c1', 12),
               ('s', 'kr', 'RANKED_SOLO_5x5', 'made-up-3-01', 'GOLD', 'IV', 0, 1, 2, 0, 0, 0, 0, 'c0', 'c0', 13);
             INSERT INTO crawl_legs (crawl_id, leg, cursor) VALUES
               ('c2', 'ladder:collect:0', NULL), ('c2', 'ladder:walk:DIAMOND:I', 3);
             INSERT INTO crawl_match_ids (crawl_id, match_id) VALUES
               ('c2', 'OC1_900000001'), ('c2', 'OC1_900000002');
             INSERT INTO analytics_slices (key_scope, platform, queue, tier, patch, remake, matches, computed_at)
               VALUES ('s', 'oc1', 'RANKED_SOLO_5x5', 'MASTER', '16.14', 0, 1, 5000),
                      ('s', 'oc1', 'RANKED_SOLO_5x5', 'MASTER', '16.19', 0, 1, 5000),
                      ('s', 'oc1', 'RANKED_SOLO_5x5', 'DIAMOND', '16.19', 0, 1, 5000),
                      ('s', 'kr', 'RANKED_SOLO_5x5', 'MASTER', '16.19', 1, 1, 5000);
             INSERT INTO champion_stats (key_scope, platform, queue, tier, patch, champion_id, role, remake, games,
               wins, matches_picked, stated_games, kills, deaths, assists, cs, gold, damage, vision, duration_s,
               computed_at) VALUES
               ('s', 'oc1', 'RANKED_SOLO_5x5', 'MASTER', '16.19', 1, 'MIDDLE', 0, 3, 2, 3, 3, 1, 2, 3, 4, 5, 6, 7, 8, 5000),
               ('s', 'oc1', 'RANKED_SOLO_5x5', 'DIAMOND', '16.19', 1, 'MIDDLE', 0, 2, 1, 2, 2, 10, 20, 30, 40, 50, 60,
                70, 80, 4000);
             INSERT INTO champion_bans (key_scope, platform, queue, tier, patch, champion_id, remake, bans, computed_at)
               VALUES ('s', 'oc1', 'RANKED_SOLO_5x5', 'MASTER', '16.19', 555, 0, 1, 5000);
             INSERT INTO champion_matchups (key_scope, platform, queue, patch, champion_id, role, opponent_id, remake,
               games, wins, computed_at) VALUES ('s', 'oc1', 'RANKED_SOLO_5x5', '16.19', 1, 'MIDDLE', 2, 0, 3, 2, 5000);
             INSERT INTO champion_items (key_scope, platform, queue, patch, champion_id, role, item_id, remake,
               games, wins, computed_at) VALUES ('s', 'oc1', 'RANKED_SOLO_5x5', '16.19', 1, 'MIDDLE', 3157, 0, 3, 2, 5000);
             INSERT INTO champion_runes (key_scope, platform, queue, patch, champion_id, role, keystone_id,
               sub_style_id, remake, games, wins, computed_at)
               VALUES ('s', 'oc1', 'RANKED_SOLO_5x5', '16.19', 1, 'MIDDLE', 8112, 8300, 0, 3, 2, 5000);
             INSERT INTO champion_spells (key_scope, platform, queue, patch, champion_id, role, spell_a, spell_b,
               remake, games, wins, computed_at)
               VALUES ('s', 'oc1', 'RANKED_SOLO_5x5', '16.19', 1, 'MIDDLE', 4, 14, 0, 3, 2, 5000);",
        )
        .expect("ladder and analytics");
        embedded::migrations::runner()
            .set_grouped(true)
            .set_target(refinery::Target::Version(18))
            .run(&mut conn)
            .expect("to V0018");
        // Match 1: one MASTER, one UNKNOWN, one participant unstamped, the rest
        // DIAMOND. Match 2 all EMERALD, the remake all GOLD.
        conn.execute_batch(
            "INSERT INTO match_tiers (match_id, key_scope, puuid, platform, queue, tier, stamped_at)
             SELECT match_id, key_scope, puuid,
                    CASE WHEN match_id LIKE 'KR%' THEN 'kr' ELSE 'oc1' END, 'RANKED_SOLO_5x5',
                    CASE WHEN puuid = 'made-up-1-01' THEN 'MASTER' WHEN puuid = 'made-up-1-09' THEN 'UNKNOWN'
                         WHEN match_id = 'OC1_900000001' THEN 'DIAMOND' WHEN match_id = 'OC1_900000002' THEN 'EMERALD'
                         ELSE 'GOLD' END,
                    6000
               FROM match_facts WHERE puuid <> 'made-up-1-10';
             INSERT INTO champion_builds (key_scope, platform, queue, patch, champion_id, role, remake, core, tier,
               side, games, wins, computed_at)
               VALUES ('s', 'oc1', 'RANKED_SOLO_5x5', '16.19', 1, 'MIDDLE', 0, '[6655,3157]', 'MASTER', 'blue', 2, 1, 5000);
             INSERT INTO champion_build_parts (key_scope, platform, queue, patch, champion_id, role, remake, core,
               part, value, tier, side, games, wins, computed_at)
               VALUES ('s', 'oc1', 'RANKED_SOLO_5x5', '16.19', 1, 'MIDDLE', 0, '[6655,3157]', 'boots', '3020',
                       'MASTER', 'blue', 2, 1, 5000);",
        )
        .expect("stamps and builds");
        let archive = snapshot(&conn, &ARCHIVE_KEPT);
        let ladder = snapshot(&conn, &LADDER_KEPT);
        (seeded, archive, ladder)
    };
    let db = Db::open(&path, 1).expect("upgrade");
    assert!(!names(&db, "table").await.contains(&"match_tiers".to_string()));
    db.read(move |c| {
        assert_eq!(snapshot(c, &ARCHIVE_KEPT), archive);
        assert_eq!(snapshot(c, &LADDER_KEPT), ladder);
        assert_bodies(c, &seeded);
        // The columns V0008, V0030 and V0032 added, at their defaults.
        assert_eq!(
            texts(
                c,
                "SELECT concat_ws(' ', id, coalesce(apex_capped, 'NULL'), players_skipped, matches_skipped,
                        coalesce(match_limit, 'NULL')) FROM ladder_crawls ORDER BY id"
            ),
            ["c1 NULL 0 0 NULL", "c2 NULL 0 0 NULL"]
        );
        assert_eq!(
            rows(c, "SELECT collected_games, collected_at FROM ladder_entries"),
            vec![vec![Value::Null; 2]; 3]
        );
        // V0019: the stamps are on the facts.
        assert_eq!(
            texts(
                c,
                "SELECT concat_ws(' ', match_id, coalesce(tier, 'NULL'), count(*)) FROM match_facts
                  GROUP BY match_id, tier ORDER BY match_id, tier"
            ),
            [
                "KR_900000003 GOLD 10",
                "OC1_900000001 NULL 1",
                "OC1_900000001 DIAMOND 7",
                "OC1_900000001 MASTER 1",
                "OC1_900000001 UNKNOWN 1",
                "OC1_900000002 EMERALD 10",
            ]
        );
        // V0015: each match once, at the slice's recompute time.
        assert_eq!(
            texts(
                c,
                "SELECT concat_ws(' ', platform, patch, remake, matches, computed_at) FROM analytics_match_totals
                  ORDER BY platform, patch"
            ),
            ["kr 16.19 1 1 5000", "oc1 16.14 0 1 5000", "oc1 16.19 0 1 5000"]
        );
        assert_eq!(
            texts(
                c,
                "SELECT concat_ws(' ', platform, patch, remake, group_concat(champion_id, ','), sum(bans),
                        min(computed_at), max(computed_at))
                   FROM (SELECT * FROM champion_ban_totals ORDER BY platform, patch, champion_id)
                  GROUP BY platform, patch, remake ORDER BY platform, patch"
            ),
            [
                "kr 16.19 1 61,72,107,120,143,157,163,202 8 5000 5000",
                "oc1 16.14 0 56,82,107,119,122,421,555,777,805,950 10 5000 5000",
                "oc1 16.19 0 7,17,25,56,64,78,555,876,893 9 5000 5000",
            ]
        );
        // V0017: nothing to split from, and the ladder is listed for a rebuild.
        for table in [
            "champion_stats",
            "champion_matchups",
            "champion_items",
            "champion_runes",
            "champion_spells",
        ] {
            let tier = if table == "champion_stats" { "''" } else { "tier" };
            assert_eq!(
                texts(c, &format!("SELECT DISTINCT concat_ws('/', {tier}, side) FROM {table}")),
                ["/"],
                "{table}"
            );
        }
        assert_eq!(
            texts(
                c,
                "SELECT concat_ws(' ', key_scope, platform, queue) FROM analytics_unsplit"
            ),
            ["s oc1 RANKED_SOLO_5x5"]
        );
        // V0020 and V0021: WITHOUT ROWID, every row kept.
        for (table, expected) in [
            ("match_facts", 30),
            ("match_bans", 28),
            ("analytics_slices", 4),
            ("champion_stats", 2),
            ("champion_bans", 1),
            ("champion_matchups", 1),
            ("champion_items", 1),
            ("champion_runes", 1),
            ("champion_spells", 1),
            ("champion_builds", 1),
            ("champion_build_parts", 1),
        ] {
            assert!(table_ddl(c, table).trim_end().ends_with("WITHOUT ROWID"), "{table}");
            assert_eq!(row_count(c, table), expected, "{table}");
        }
        assert_eq!(
            texts(
                c,
                "SELECT concat_ws(' ', tier, games, wins, matches_picked, stated_games, kills, deaths, assists, cs,
                        gold, damage, vision, duration_s, computed_at) FROM champion_stats ORDER BY tier"
            ),
            [
                "DIAMOND 2 1 2 2 10 20 30 40 50 60 70 80 4000",
                "MASTER 3 2 3 3 1 2 3 4 5 6 7 8 5000",
            ]
        );
        assert_eq!(
            texts(
                c,
                "SELECT concat_ws(' ', core, part, value, games, wins, computed_at) FROM champion_build_parts"
            ),
            ["[6655,3157] boots 3020 2 1 5000"]
        );
        // V0025: summed over tier.
        assert_eq!(
            texts(
                c,
                "SELECT concat_ws(' ', platform, patch, champion_id, games, wins, matches_picked, stated_games, kills,
                        deaths, assists, cs, gold, damage, vision, duration_s, computed_at) FROM champion_stats_totals"
            ),
            ["oc1 16.19 1 5 3 5 5 11 22 33 44 55 66 77 88 5000"]
        );
        // V0026: a match once in each floor up to its best stamped player:
        // MASTER, EMERALD and GOLD.
        assert_eq!(
            texts(
                c,
                "SELECT concat_ws(' ', platform, patch, remake, group_concat(floor_tier, ','), sum(matches),
                        max(matches))
                   FROM (SELECT * FROM analytics_floor_totals ORDER BY platform, patch, floor_tier)
                  GROUP BY platform, patch, remake ORDER BY platform, patch"
            ),
            [
                "kr 16.19 1 BRONZE,GOLD,IRON,SILVER 4 1",
                "oc1 16.14 0 BRONZE,DIAMOND,EMERALD,GOLD,IRON,MASTER,PLATINUM,SILVER 8 1",
                "oc1 16.19 0 BRONZE,EMERALD,GOLD,IRON,PLATINUM,SILVER 6 1",
            ]
        );
        assert_eq!(
            texts(
                c,
                "SELECT concat_ws(' ', platform, patch, floors, count(*), min(bans), max(bans))
                   FROM (SELECT platform, patch, champion_id, count(*) AS floors, min(bans) AS bans
                           FROM champion_ban_floor_totals GROUP BY platform, patch, champion_id)
                  GROUP BY platform, patch, floors ORDER BY platform, patch"
            ),
            ["kr 16.19 4 8 1 1", "oc1 16.14 8 10 1 1", "oc1 16.19 6 9 1 1"]
        );
        Ok::<_, DbError>(())
    })
    .await
    .expect("read");
}
