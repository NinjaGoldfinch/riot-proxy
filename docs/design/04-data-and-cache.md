# 04 — Data & cache

## What lives where

```mermaid
flowchart LR
    subgraph mem["Process memory (lost on restart, rebuilt cheaply)"]
        l1["L1 cache · moka<br/>every TTL'd endpoint<br/>negative entries"]
        sfm["single-flight map"]
        buckets["limiter buckets"]
    end

    subgraph sqlite["riot-proxy.db (one file, WAL)"]
        cache_t["cache<br/>L2 · expensive tiers only"]
        limiter_t["limiter_state<br/>checkpoint"]
        jobs_t["jobs<br/>durable queue · claimed in place,<br/>no in-memory copy"]
        consumers["consumers<br/>keys · scopes · quotas"]
        players["players<br/>tracked + backfill state"]
        matches["matches<br/>zstd blob · immutable"]
        timelines["timelines<br/>on by default"]
        facts["match_facts<br/>per participant"]
        analytics["champion_stats<br/>matchups · builds"]
        ladder["ladder_* <br/>crawls · entries"]
        history["metrics_history<br/>capped ring"]
    end

    subgraph disk["data/ddragon/"]
        dd["patch JSON + images<br/>served static"]
    end

    l1 -.->|write-behind| cache_t
    cache_t -.->|warm on boot| l1
    buckets -.->|every 10 s + shutdown| limiter_t
```

## SQLite configuration

Set once on open, from `db/mod.rs`:

```sql
PRAGMA journal_mode = WAL;         -- readers never block the writer
PRAGMA synchronous = NORMAL;       -- durable across process crash; OS crash may lose last txn — acceptable, everything here is re-derivable from Riot
PRAGMA busy_timeout = 5000;
PRAGMA foreign_keys = ON;
PRAGMA cache_size = -65536;        -- 64 MB page cache
PRAGMA mmap_size = 268435456;      -- 256 MB, read path
PRAGMA temp_store = MEMORY;
PRAGMA wal_autocheckpoint = 1000;
PRAGMA journal_size_limit = 268435456;  -- writer only (DSK-08): WAL_SIZE_LIMIT_MB, -1 when 0
```

`journal_size_limit` is a per-connection pager setting, so only the writer sets it: it is the connection that commits frames, resets the WAL and runs every checkpoint. SQLite cuts the `-wal` file back to the limit on the first commit after each reset. It never refuses or delays a write, and it cannot shrink a WAL a reader still pins; the file shrinks after the reader ends (ADR-225). `WAL_SIZE_LIMIT_MB=0` is `-1` (no limit), never SQLite's `0`, which cuts the file to nothing after each reset.

Connection policy:

- **One writer connection** on a dedicated thread. All `INSERT/UPDATE/DELETE` go through an `mpsc` channel of closures — serialised by construction, so there is never a `SQLITE_BUSY` on write. The thread stamps when each job starts and ends, and a progress handler (every 1000 VM instructions) and commit hook stamp while SQLite executes; `Db::writer_status` reads the stamps without queueing, for `/readyz`, and every job is timed into `sqlite_write_seconds` (WR-02, ADR-180). A write that stores what a request fetched is handed to `Db::write_behind` and runs on its own task through this same queue, so the request never waits for the writer (AVL-02, ADR-210, §Cache tiers).
- **Reader pool** of `n_cores` connections for the HTTP path. WAL means they see a consistent snapshot without blocking. A read borrows a connection with its semaphore permit and hands both back from inside the blocking closure, connection first, so a caller that stops waiting (`try_join!`, a client gone) can't leave a permit without a connection. `/readyz` and `sqlite_readers_free` show the idle count (ADR-113).
- `spawn_blocking` at the boundary; no SQLite call inside an async fn.

The daily `maintenance` job runs `VACUUM INTO 'backups/riot-proxy-YYYY-MM-DD.db'`, `PRAGMA optimize` and `PRAGMA wal_checkpoint(TRUNCATE)` — that **is** the backup strategy, replacing `pg-backup` + cron. Keep `BACKUP_KEEP` (14), delete older; 0 takes none, and a backup the disk has no room for is skipped rather than attempted (ADR-136). (Daily, as design/06, design/07 and the plan have it; ADR-057.)

**Planner statistics.** The writer runs `PRAGMA optimize = 0x10002` when it opens, before each analytics rebuild and in the daily `maintenance`. It runs `ANALYZE` on each table never analysed or grown about tenfold since, within SQLite's own time limit (under a second for a 2-million-row `match_facts`). Readers load the new statistics on their next read. Queries are still written to plan well without statistics, because a new database has none (ADR-101, ADR-102).

## Schema (v2 DDL)

Ported from `src/db/schema.ts` with Postgres-isms removed. `key_scope` semantics are unchanged: any row holding an encrypted ID carries it. `KEY_SCOPE` can pin the scope instead of deriving it from the key (STG-01, ADR-200), so staging reads a copy of production's rows.

```sql
-- Consumers & auth ─────────────────────────────────────────────────────────
CREATE TABLE consumers (
  id            TEXT PRIMARY KEY,                 -- ulid
  name          TEXT NOT NULL UNIQUE,
  key_sha256    BLOB NOT NULL UNIQUE,             -- plaintext printed once, never stored
  scopes        TEXT NOT NULL,                    -- JSON array: ["read"] | ["read","admin"]
  quota_per_min INTEGER NOT NULL DEFAULT 600,
  created_at    INTEGER NOT NULL,                 -- unix ms everywhere
  revoked_at    INTEGER
);

-- Players ───────────────────────────────────────────────────────────────────
CREATE TABLE players (
  key_scope       TEXT NOT NULL,
  puuid           TEXT NOT NULL,
  platform        TEXT NOT NULL,
  game_name       TEXT, tag_line TEXT,
  tracked         INTEGER NOT NULL DEFAULT 0,
  last_seen_match_id TEXT,                        -- poll:matches cursor (v1 #46)
  backfill_state  TEXT,                           -- JSON: {done, cursor, limit}  (v1 #44)
  last_rank       TEXT,                           -- JSON snapshot for rank.changed diffs
  in_game_id      INTEGER,                        -- for game.started/ended transitions
  updated_at      INTEGER NOT NULL,
  PRIMARY KEY (key_scope, puuid)
);
CREATE INDEX players_tracked ON players(tracked) WHERE tracked = 1;

-- Archive (immutable, survives key rotation — match ids are not encrypted) ──
CREATE TABLE matches (
  match_id     TEXT PRIMARY KEY,                  -- e.g. OC1_123456789
  region       TEXT NOT NULL,
  patch        TEXT NOT NULL,                     -- "14.18"
  queue_id     INTEGER NOT NULL,
  game_end_ms  INTEGER NOT NULL,
  body_zstd    BLOB NOT NULL,                     -- match-v5 payload, zstd; X'' once offloaded (design/12)
  body_size    INTEGER NOT NULL,                  -- uncompressed, for stats
  archived_at  INTEGER NOT NULL,
  game_duration INTEGER,                          -- seconds; added by V0003 (ADR-043)
  packed_at    INTEGER,                           -- V0023: in a verified pack (design/12, ADR-163)
  offloaded_at INTEGER                            -- V0023: local copy freed
);
CREATE INDEX matches_patch_queue ON matches(patch, queue_id);
CREATE INDEX matches_end        ON matches(game_end_ms);
CREATE INDEX matches_to_pack    ON matches(archived_at, packed_at) WHERE packed_at IS NULL;
CREATE INDEX matches_to_free    ON matches(archived_at, packed_at, offloaded_at)
  WHERE packed_at IS NOT NULL AND offloaded_at IS NULL;

CREATE TABLE timelines (                          -- every fetched timeline, before its match if need be
  match_id  TEXT PRIMARY KEY,                     -- no FK since V0013 (TL-01, ADR-118)
  body_zstd BLOB NOT NULL,                        -- X'' once offloaded
  packed_at    INTEGER,                           -- V0023, as on matches
  offloaded_at INTEGER
);
CREATE INDEX timelines_to_pack ON timelines(match_id, packed_at) WHERE packed_at IS NULL;
CREATE INDEX timelines_to_free ON timelines(match_id, packed_at, offloaded_at)
  WHERE packed_at IS NOT NULL AND offloaded_at IS NULL;

-- Bodies packed into object storage (V0023, design/12 §SQLite, ADR-163) ─────
CREATE TABLE body_packs (                         -- one row per pack object
  pack_id    TEXT PRIMARY KEY,                    -- ULID; key packs/<kind>s/<yyyy>/<mm>/<pack_id>.pack
  kind       TEXT NOT NULL,                       -- match | timeline
  bytes      INTEGER NOT NULL,
  bodies     INTEGER NOT NULL,
  live_bytes INTEGER NOT NULL,                    -- bytes of bodies still located here
  sha256     BLOB NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE body_locations (                     -- where each packed body is
  match_id TEXT NOT NULL,
  kind     TEXT NOT NULL,
  pack_id  TEXT NOT NULL REFERENCES body_packs(pack_id),
  offset   INTEGER NOT NULL,
  len      INTEGER NOT NULL,
  sha256   BLOB NOT NULL,                         -- of the body's zstd bytes
  PRIMARY KEY (match_id, kind)
) WITHOUT ROWID;
CREATE INDEX body_locations_pack ON body_locations(pack_id);

CREATE TABLE timeline_gaps (                      -- timelines Riot won't serve (TL-02, ADR-133)
  match_id  TEXT PRIMARY KEY,                     -- no FK, like timelines
  reason    TEXT NOT NULL,                        -- "not_found": a 404; timelines:backfill never asks again
  marked_at INTEGER NOT NULL
);

CREATE TABLE match_facts (                        -- one row per participant; derived from matches, bar `tier`
  match_id     TEXT NOT NULL REFERENCES matches(match_id) ON DELETE CASCADE,
  key_scope    TEXT NOT NULL,
  puuid        TEXT NOT NULL,
  team_id      INTEGER NOT NULL,
  position     TEXT,
  champion_id  INTEGER NOT NULL,
  win          INTEGER NOT NULL,
  kills INTEGER, deaths INTEGER, assists INTEGER,
  items        TEXT,                              -- JSON [int]
  runes        TEXT,                              -- JSON [primaryStyle, keystone, subStyle, [perks], [stat perks]|null] (V4, ADR-139)
  summoners    TEXT,                              -- JSON [int,int]
  facts_version INTEGER NOT NULL,                 -- bump to trigger facts:reextract
  cs           INTEGER,                           -- lane + jungle minions; V0003 (ADR-043)
  gold INTEGER, damage INTEGER, vision INTEGER,   -- V0005 (ADR-056)
  tier         TEXT,                              -- V0019 (DSK-04, ADR-138): the player's tier when their solo/flex
                                                  -- match was archived (ADR-127): newer of ladder_entries and
                                                  -- player_ranks then, else 'UNKNOWN' (also for an id whose prefix is
                                                  -- no platform, ADR-213); NULL until stamped (tiers:backfill).
                                                  -- Never restamped; a later rank places an UNKNOWN one on a match that
                                                  -- ended within TIER_LATE_STAMP_DAYS. facts:reextract stamps only a
                                                  -- fact it adds (ADR-213), never rewrites one.
  PRIMARY KEY (match_id, puuid)
) WITHOUT ROWID;                                  -- V0021 (DSK-07, ADR-141): the key is stored once
-- V0005 (ADR-056): matches.remake (Riot's gameEndedInEarlySurrender) and
-- matches.facts_version (indexed; facts:reextract walks what is below current).
CREATE TABLE match_bans (                         -- info.teams[].bans, -1 left out
  match_id TEXT REFERENCES matches(match_id) ON DELETE CASCADE,
  team_id INTEGER, pick_turn INTEGER, champion_id INTEGER,
  PRIMARY KEY (match_id, team_id, pick_turn)
) WITHOUT ROWID;                                  -- V0020 (DSK-06, ADR-140): the key is the row; no second copy
CREATE TABLE match_builds (                       -- V0012 (ADR-117): from the timeline + item.json
  match_id TEXT NOT NULL REFERENCES matches(match_id) ON DELETE CASCADE,
  key_scope TEXT NOT NULL,                        -- the scope that owns the match's facts
  puuid TEXT NOT NULL,
  starter TEXT NOT NULL,                          -- JSON: bought before 60 s, no trinket, sorted
  boots INTEGER,                                  -- first boots bought, tier 2 or an upgrade
  items TEXT NOT NULL,                            -- JSON: finished items in purchase order, ≤ 6
  skills TEXT NOT NULL,                           -- first 15 level-ups, "QWEQQRQ…"
  skill_order TEXT,                               -- Q, W, E in max order, "QWE"; Udyr adds R (BLD-06)
  builds_version INTEGER NOT NULL,                -- builds:extract rewrites rows below BUILDS_VERSION
  PRIMARY KEY (match_id, key_scope, puuid)
) WITHOUT ROWID;                                  -- V0020 (DSK-06, ADR-140)
CREATE INDEX facts_player ON match_facts(key_scope, puuid, match_id);  -- holds the key's columns: no growth WITHOUT ROWID
-- facts_champ (champion_id alone) was dropped by V0021: no reader, and it would carry the key per entry (ADR-141)
CREATE TABLE tiers_sweep (                        -- V0033 (AVL-06, ADR-213): tiers:backfill's cursor per id prefix
  prefix   TEXT PRIMARY KEY,                      -- a match id's part before '_', as spelled ('EUW1')
  swept_to TEXT NOT NULL,                         -- highest id of the prefix a sweep has passed; '' = never
  swept_at INTEGER NOT NULL                       -- unix ms
) WITHOUT ROWID;                                  -- every id up to swept_to was stamped when the sweep passed and
                                                  -- every later write of facts stamps them, so the boot check and
                                                  -- the sweep read only past the cursors. A change that leaves
                                                  -- ranked facts NULL again resets them (rows deleted or '').

-- Analytics (recomputed; safe to TRUNCATE) ── v1's shape, ADR-056 ───────────
-- Every table here is WITHOUT ROWID since V0020 (DSK-06, ADR-140): the key is
-- most of the row, so a rowid table held it twice. Rebuilt by DELETE + INSERT;
-- since THR-03 (ADR-182) also counted a batch at a time by aggregate:delta,
-- whose upserts add to the rows (§Analytics: incremental counting).
-- Every table is keyed by (key_scope, platform, queue, …, patch) and carries
-- remake (0/1) as a key, so a read excludes remakes (default) or sums both.
-- Every participant of the platform's archived matches counts (ADR-105), at
-- the tier stamped on the fact when the match was archived (ADR-127, ADR-138).
-- The per-participant tables (stats, matchups, items, runes, spells, builds,
-- build parts) are keyed by the row's own player's tier and side as well
-- (V0017, ADR-129): side is 'blue' (team 100) or 'red' (team 200). Their rows
-- are disjoint across tiers and sides, so a read that names neither sums them
-- exactly. Both go last in the key, after the columns the reads filter on.
-- Rows V0017 couldn't split carry tier and side '' until their ladder's next
-- rebuild, which covers every patch while the ladder is in analytics_unsplit.
CREATE TABLE analytics_slices (                   -- distinct matches per tier: pick/ban-rate denominator
  key_scope, platform, queue, tier, patch, remake, matches, computed_at,
  PRIMARY KEY (key_scope, platform, queue, tier, patch, remake)
);
-- A match with players in several tiers is in each tier's slice and bans, so
-- a row summed over every tier (no `tier` asked for) takes its denominators
-- from the V0015 totals, which count it once (ADR-123).
CREATE TABLE analytics_match_totals (             -- V0015: distinct matches, every tier
  key_scope, platform, queue, patch, remake, matches, computed_at,
  PRIMARY KEY (key_scope, platform, queue, patch, remake)
);
CREATE TABLE champion_stats (                     -- per tier, role and side
  key_scope, platform, queue, tier, patch, champion_id, role, remake, side,
  games, wins, matches_picked, stated_games, kills, deaths, assists, cs, gold, damage, vision,
  duration_s, computed_at,
  PRIMARY KEY (key_scope, platform, queue, tier, patch, champion_id, role, remake, side)
);                                                -- no secondary index since V0025 dropped champion_stats_slice
CREATE TABLE champion_stats_totals (              -- V0025 (ADR-168): champion_stats summed over tier, for tierless reads
  key_scope, platform, queue, patch, champion_id, role, remake, side,
  games, wins, matches_picked, stated_games, kills, deaths, assists, cs, gold, damage, vision,
  duration_s, computed_at,                        -- computed_at: the newest tier's
  PRIMARY KEY (key_scope, platform, queue, patch, champion_id, role, remake, side)
);
CREATE TABLE champion_bans (key_scope, platform, queue, tier, patch, champion_id, remake, bans, computed_at, …);
CREATE TABLE champion_ban_totals (                -- V0015: matches banned in, every tier
  key_scope, platform, queue, patch, champion_id, remake, bans, computed_at,
  PRIMARY KEY (key_scope, platform, queue, patch, champion_id, remake)
);
-- A tier range (`minTier`, FLT-03) can't sum the per-tier slices or bans
-- either, for the same reason: a match with players in Master and
-- Grandmaster is in both. V0026 (ADR-170) counts each match once per floor:
-- in every floor at or below its highest stamped tier, never for UNKNOWN.
-- floor_tier is a tier's name; it sits before patch, as tier does in the
-- slices, so a read (one floor, by equality) seeks through the patch.
CREATE TABLE analytics_floor_totals (             -- V0026: distinct matches with a player at or above floor_tier
  key_scope, platform, queue, floor_tier, patch, remake, matches, computed_at,
  PRIMARY KEY (key_scope, platform, queue, floor_tier, patch, remake)
);
CREATE TABLE champion_ban_floor_totals (          -- V0026: of those matches, the ones each champion was banned in
  key_scope, platform, queue, floor_tier, patch, champion_id, remake, bans, computed_at,
  PRIMARY KEY (key_scope, platform, queue, floor_tier, patch, champion_id, remake)
);
CREATE TABLE champion_matchups (                  -- one row per (lane, opponent); tier and side are
  key_scope, platform, queue, patch, champion_id, role, opponent_id, remake,  -- champion_id's player's
  tier, side, games, wins, computed_at,
  PRIMARY KEY (key_scope, platform, queue, patch, champion_id, role, opponent_id, remake, tier, side)
);
CREATE TABLE champion_items  (… champion_id, role, item_id, remake, tier, side, games, wins, computed_at);
CREATE TABLE champion_runes  (… champion_id, role, keystone_id, sub_style_id, remake, tier, side, games, wins, computed_at);
CREATE TABLE champion_spells (… champion_id, role, spell_a, spell_b, remake, tier, side, games, wins, computed_at);  -- spell_a <= spell_b
CREATE TABLE champion_builds (                    -- V0014 (ADR-120): set builds, from match_builds
  key_scope, platform, queue, patch, champion_id, role, remake,
  core,                                           -- JSON: the first two finished items, "[a,b]"
  tier, side, games, wins, computed_at,
  PRIMARY KEY (key_scope, platform, queue, patch, champion_id, role, remake, core, tier, side)
);
CREATE TABLE champion_build_parts (               -- what a build's players chose besides its core
  key_scope, platform, queue, patch, champion_id, role, remake, core,
  part,                                           -- item3 | item4 | item5 | starter | boots | skill_order | runes | spells
  value,                                          -- item id; starter JSON; "QWE"; "keystone:subStyle"; "a:b", a <= b
  tier, side, games, wins, computed_at,
  PRIMARY KEY (key_scope, platform, queue, patch, champion_id, role, remake, core, part, value, tier, side)
);
CREATE TABLE champion_matchup_builds (            -- V0027 (ADR-171): set builds against one lane opponent,
  key_scope, platform, queue, patch, champion_id, -- one-on-one lanes as champion_matchups counts them;
  role, opponent_id, remake, core,                -- role is a lane, never ''
  tier, side, games, wins, computed_at,
  PRIMARY KEY (key_scope, platform, queue, patch, champion_id, role, opponent_id, remake, core, tier, side)
);
CREATE TABLE champion_matchup_build_parts (       -- item3 | boots | runes | spells only
  key_scope, platform, queue, patch, champion_id, role, opponent_id, remake, core, part, value,
  tier, side, games, wins, computed_at,
  PRIMARY KEY (key_scope, platform, queue, patch, champion_id, role, opponent_id, remake, core, part, value, tier, side)
);
CREATE TABLE analytics_unsplit (                  -- V0017: ladders whose next rebuild covers every patch
  key_scope, platform, queue, PRIMARY KEY (key_scope, platform, queue)
);
-- V0029 (THR-03, ADR-182): which rebuild steps count each match. bits: 1
-- champions, 2 matchups, 4 items, 8 runes, 16 spells, 32 sets; 63 counted.
-- Written at 0 with the match's facts; a step sets its bit for the matches it
-- read, in its own transaction; a delta batch sets all six with its counts.
CREATE TABLE analytics_counted (
  match_id TEXT REFERENCES matches(match_id) ON DELETE CASCADE, key_scope TEXT, bits INTEGER,
  PRIMARY KEY (match_id, key_scope)
) WITHOUT ROWID;
CREATE INDEX analytics_uncounted ON analytics_counted (key_scope, match_id) WHERE bits <> 63;
CREATE TABLE analytics_retract (                  -- a step's count of a player whose tier moved since
  match_id TEXT REFERENCES matches(match_id) ON DELETE CASCADE, key_scope TEXT, puuid TEXT,
  step INTEGER, tier TEXT,                        -- the step's bit; the tier it counted them at
  PRIMARY KEY (match_id, key_scope, puuid, step)
) WITHOUT ROWID;                                  -- written by the trigger match_facts_tier_moved
CREATE TABLE analytics_stamped (                  -- ladders whose stamps agree with their tables
  key_scope, platform, queue,
  stamped_at INTEGER,                             -- start of the last full rebuild that stamped it
  dirty_at INTEGER,                               -- a counted match's inputs rewritten since; no delta
  PRIMARY KEY (key_scope, platform, queue)
) WITHOUT ROWID;

-- Ladder ──────────────────────────────────────────────────────────────────── (v1's shape, ADR-054)
CREATE TABLE ladder_crawls (                      -- the run log
  id TEXT PRIMARY KEY, key_scope TEXT NOT NULL, platform TEXT NOT NULL, queue TEXT NOT NULL,
  tier_floor TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'running',         -- running | completed | failed | cancelled
  phase TEXT NOT NULL DEFAULT 'enumerate',        -- enumerate | collect | archive
  started_at INTEGER NOT NULL, finished_at INTEGER,
  pages_fetched INTEGER, entries_seen INTEGER, players_discovered INTEGER,   -- v1's counters,
  backfills_enqueued INTEGER, match_ids_seen INTEGER, matches_queued INTEGER, -- all NOT NULL DEFAULT 0
  legs_failed INTEGER NOT NULL DEFAULT 0,
  apex_capped TEXT,                               -- V0008 (LAD-01)
  players_skipped INTEGER NOT NULL DEFAULT 0      -- V0030 (THR-04): left out, wins + losses unchanged
);
CREATE UNIQUE INDEX ladder_crawls_live ON ladder_crawls (key_scope, platform, queue) WHERE status = 'running';
CREATE TABLE ladder_entries (                     -- the ladder: latest state, outlives crawl rows
  key_scope TEXT, platform TEXT, queue TEXT, puuid TEXT,
  tier TEXT, division TEXT, league_points INTEGER, wins INTEGER, losses INTEGER,
  veteran INTEGER, inactive INTEGER, fresh_blood INTEGER, hot_streak INTEGER,
  first_seen_crawl_id TEXT, last_seen_crawl_id TEXT, updated_at INTEGER,
  collected_games INTEGER, collected_at INTEGER,  -- V0030 (THR-04, ADR-185): the collect cursor, wins + losses
                                                  -- and when the last finished match-id walk began
  PRIMARY KEY (key_scope, platform, queue, puuid)
);
CREATE TABLE crawl_legs (                         -- a crawl's outstanding jobs
  crawl_id TEXT REFERENCES ladder_crawls(id) ON DELETE CASCADE,
  leg TEXT, cursor INTEGER,                       -- cursor: a walk's next page
  PRIMARY KEY (crawl_id, leg)
);
CREATE TABLE crawl_match_ids (                    -- the "collect" set
  crawl_id TEXT REFERENCES ladder_crawls(id) ON DELETE CASCADE,
  match_id TEXT, PRIMARY KEY (crawl_id, match_id)
);
CREATE TABLE player_ranks (                       -- every league.entriesByPuuid read from Riot (ADR-105)
  key_scope TEXT, platform TEXT, queue TEXT, puuid TEXT,   -- queue: league-v4 queueType
  tier TEXT, division TEXT, league_points INTEGER, fetched_at INTEGER,
  PRIMARY KEY (key_scope, platform, queue, puuid)
);                                                -- a lookup replaces the player's rows on that platform
-- match_tiers (V0016) held the stamps until V0019 folded them into match_facts.tier (DSK-04, ADR-138).
CREATE TABLE rank_lookups (                       -- when each player was last looked up, ranked or not (ADR-111)
  key_scope TEXT, platform TEXT, puuid TEXT, looked_up_at INTEGER,
  PRIMARY KEY (key_scope, platform, puuid)
);
CREATE TABLE rank_lookup_queue (                  -- ranks:lookup's list: players analytics count under UNKNOWN
  key_scope TEXT, platform TEXT, queue TEXT, puuid TEXT, games INTEGER,
  PRIMARY KEY (key_scope, platform, queue, puuid)
);                                                -- most games first; a lookup takes its row

-- Operational ───────────────────────────────────────────────────────────────
CREATE TABLE cache (                              -- L2, expensive tiers only
  key          TEXT PRIMARY KEY,                  -- already includes key_scope
  body         BLOB NOT NULL,
  status       INTEGER NOT NULL,                  -- 200 or 404 (negative)
  content_at   INTEGER NOT NULL,                  -- for X-Cache-Age (content, not fetch)
  fetched_at   INTEGER,                           -- for X-Cache-Fetched-Age (SITE-01, V0009); NULL reads content_at
  soft_expires INTEGER NOT NULL,
  hard_expires INTEGER NOT NULL
);
CREATE INDEX cache_hard ON cache(hard_expires);

CREATE TABLE limiter_state (
  scope       TEXT PRIMARY KEY,                   -- "app:euw1" | "method:euw1:match.byId" | …
  windows     TEXT NOT NULL,                      -- JSON [{limit, seconds, count, reset_at}]
  frozen_until INTEGER,
  updated_at  INTEGER NOT NULL
);

CREATE TABLE jobs (
  id          TEXT PRIMARY KEY,                   -- ulid
  kind        TEXT NOT NULL,                      -- "archive:match" …
  dedupe_key  TEXT,                               -- UNIQUE while pending/running
  priority    INTEGER NOT NULL,                   -- lower runs first; see 06
  payload     TEXT NOT NULL,                      -- JSON
  state       TEXT NOT NULL DEFAULT 'pending',    -- pending | running | done | failed
  attempts    INTEGER NOT NULL DEFAULT 0,
  run_after   INTEGER NOT NULL,                   -- backoff
  claimed_at  INTEGER, finished_at INTEGER, error TEXT
);
CREATE UNIQUE INDEX jobs_dedupe ON jobs(kind, dedupe_key) WHERE state IN ('pending','running');
CREATE INDEX jobs_claim ON jobs(state, run_after, priority) WHERE state = 'pending';
-- V0022 (ADM-02): covers every count over jobs (the snapshot's queues,
-- /v1/admin/jobs/stats, jobs_pending{kind}), so they never read payloads.
CREATE INDEX jobs_state_kind ON jobs(state, kind, run_after, finished_at);
-- V0028 (WR-01, ADR-179): the crawl view's count of a platform's crawl-found
-- downloads; NOCASE so its case-insensitive LIKE prefix seeks.
CREATE INDEX jobs_crawl_matches ON jobs(priority, dedupe_key COLLATE NOCASE, state, run_after, finished_at)
  WHERE kind = 'archive:match';

CREATE TABLE metrics_history (                    -- 1440 rows ≈ 24 h at 60 s; maintenance trims
  at INTEGER PRIMARY KEY, point TEXT NOT NULL      -- JSON snapshot
);

CREATE TABLE platform_status (                    -- V0034 (SITE-13, ADR-219): the status poller's last answer per platform
  platform   TEXT PRIMARY KEY,                     -- 'oc1'
  body       TEXT,                                 -- the last 200's lol-status-v4 body (JSON); kept through a failure
  fetched_at INTEGER,                              -- unix ms of the last 200
  failed_at  INTEGER,                              -- unix ms of the last failure; kept through a 200
  error      TEXT                                  -- why the last failure failed
);
```

Migrations are embedded in the binary (`sqlx::migrate!("./src/db/migrations")` or `refinery`) and applied on boot — no `migrate` container, no separate step. `riot-proxy migrate` exists as a subcommand for the paranoid.

## Cache tiers

| Tier | Holds | TTL policy | Survives restart |
|---|---|---|---|
| **Archive** | match, timeline | forever | yes (SQLite) |
| **L2** | account, summoner, league entries, ladder pages, mastery | soft/hard as v1; a 200 of an endpoint a player page reads kept 24 h past hard TTL (AVL-03, AVL-08) | yes (SQLite `cache`) |
| **L1** | everything above plus spectator, rotations, status, match-id lists | soft/hard as v1 (status: 300 s / 600 s, SITE-13); a 200 of an endpoint a player page reads kept 24 h past hard TTL (AVL-03, AVL-08) | no — rebuilt from L2 on boot or from Riot on first miss |
| **Negative** | spectator 404 (30 s), account 404 (300 s) | fixed | no |
| **Analytics responses** | the five `/v1/lol/analytics/*` routes' 200 bytes and `ETag` (PERF-03, ADR-169) | none: dropped when a rebuild commits, an `aggregate:delta` run ends (THR-03) or the Data Dragon version moves; LRU of `ANALYTICS_CACHE_ENTRIES` (512) | no — the next rebuild or delta warms the sites' slices |

**A match and its timeline are archived together** (TL-01, ADR-118). Whatever stores one, a read or a job, queues an `archive:match` for the other in the next write: a stored match queues its timeline (unless `ARCHIVE_TIMELINES=false`), and a stored timeline queues its match. The job runs at priority 0, so it is next once the lane has bulk room, and it costs the caller nothing: the caller's request makes one Riot call, and the other half goes through the bulk ceiling (05). If a walk already queued that match, its job is moved up to 0 and asked to fetch the timeline, not queued twice. At boot, every archived match without a timeline and every timeline without its match is queued at `CATCH_UP` (20 004, TL-03, ADR-184): after a crawl's collect and before its downloads, so a restart doesn't hold the crawls while thousands of missing halves drain through each region's app limit, as it did at 100. The ids are found on a reader and queued 500 to a write. A match is skipped if its finished job already asked for the timeline, so one Riot won't serve is not requested again on every restart; it is retried once a `done` row is pruned after seven days (`failed` rows are kept).

L2 membership is a per-endpoint flag in `riot/endpoints.rs` (`persist: true`). The rule: persist it if `TTL ≥ 1 h` **or** it costs more than one upstream call to rebuild **or** its absence makes a player page unavailable. Anything else with a TTL under a few minutes is cheaper to refetch than to write. League entries (300 s) are persisted under the third clause (AVL-03, ADR-212, owner 2026-11-09): without them a player's ranks are gone after a restart until Riot answers again. The price is one L2 write for every league-entries fetch that reaches Riot, a profile's or a job's: a crawl's `ranks:lookup` jobs write one row per ladder player they look up and `poll:rank` one per tracked player per poll, not "one per active player every 5 min" as first written (corrected by AVL-08).

Write-behind: `l1.put()` also pushes `(key, entry)` onto an `mpsc`; a task batches inserts into the writer every 2 s or 500 entries. A crash loses at most 2 s of L2 writes, which is nothing.

**Request-path writes are write-behind too** (AVL-02, ADR-210). A write that stores what a request fetched never holds up the response that returns it: a match or timeline body (`Archive::store_behind`), a player's ranks from a league lookup, and the `players` row a profile or a match page records. Each runs on its own task through `Db::write_behind`, which still goes through `Db::write`, so it joins the one writer's FIFO queue and waits there behind a long job write instead of the caller. Until a body is stored, the archive serves it from memory, so a repeat read is `ARCHIVE` as before and costs no Riot call. Detached writes are bounded at 4,096 in flight or 256 MiB of bodies; past that a new one is dropped and counted (`sqlite_detached_writes_dropped_total`), and a dropped body is fetched again by the next request for it. Jobs (`FetchOptions::JOB`) and the champion page, which read the archive next, still wait for their writes (`await_store`). That wait is the caller's own (AVL-11): the call to Riot always ends when Riot answers and hands the body off, `store_behind` returns a handle that resolves when the write has landed, and only a caller that asked waits on it, whether it started the call, joined it or was served a body still waiting to be stored. A request that shares a job's call therefore never waits for the writer, and at the bound a job makes its write itself instead of losing it. Shutdown waits for every detached write after the limiter checkpoint and before the L2 flush.

Two ages per entry (SITE-01, ADR-103). `content_at` is when these bytes were first seen: a refresh that returns the same bytes keeps it, so `X-Cache-Age` (and the composites' `ageSeconds`) is the age of the *content*. `fetched_at` is when Riot last answered, changed or not, so `X-Cache-Fetched-Age` (and `fetchedAgeSeconds` / `matchIdsFetchedAgeSeconds`) is the age of the *read*. A stale copy served because upstream failed keeps its own `fetched_at`. Archive reads have neither: immutable data is never read again, so they send `X-Cache-Age: 0` and no `X-Cache-Fetched-Age`.

**Stale beats none** (AVL-03, ADR-212). A positive entry of an endpoint the `/v1/players/*` composites read (`Endpoint::keep_expired`: the three account lookups, summoner, league entries, top mastery and the match id list; AVL-08) is not dropped at its hard TTL: L1 keeps it `EXPIRED_KEEP` (24 h) longer and reads it as `Lookup::Expired`, and L2 keeps its row as long. Every other endpoint's entry goes at its hard TTL, as before AVL-03: nothing could read it. An expired entry is never served on its own: a read goes upstream as on a miss, and the passthrough routes keep v1's rule (a copy inside hard TTL is served `STALE` when upstream fails, nothing older). The `/v1/players/*` composites read every part with `Fetcher::fetch_or_stored`: when the upstream leg fails for any reason but Riot's 404 (the limiter's budget, a 429, a 5xx, a timeout, an auth failure), the stored copy, up to `EXPIRED_KEEP` past its hard TTL, is served as `STALE` with its real `content_at` and `fetched_at`. With a copy stored, the fetch is waited for at most `CLIENT_WAIT_BUDGET_MS` + 250 ms (a forced `?refresh=true` read 20 s, `FORCED_REFRESH_WAIT`) and then the copy is served `STALE`; the upstream leg is the single-flight call's own task and goes on to fill the cache (AVL-09). Only a part with nothing stored fails: after its fetch fails, or after waiting 20 s for it, whichever comes first (AVL-14, owner decision of 2026-11-17; before, it waited for the whole fetch, about 76 s with Riot silent). A negative entry still goes at its TTL. Memory stays bounded by `CACHE_L1_MAX_MB`: moka evicts by weight whatever the expiry.

Boot warm (AVL-08): the rows L1 would still hold are streamed into L1, the latest-expiring first, until L1's budget (`CACHE_L1_MAX_MB`) is reached: every row inside its hard TTL off the `cache_hard` index read backwards, then the kept endpoints' 200s up to 24 h past theirs, each endpoint from its own range of the primary key (a key starts with its scope and endpoint). Then a sweep deletes every row past its hard TTL but those kept ones; the daily `maintenance` sweeps the same way. The warm runs before the socket is bound, so its cost is what it reads: bounded by the L1 budget (128 MiB by default) whatever a day's crawl left in L2. The earlier claim here, "sub-second even at tens of thousands of rows", was never measured and did not hold once every 200 was kept a day (ladder pages are tens of kilobytes each); it is withdrawn.

### TTLs (v1's, but status)

| Endpoint | Soft TTL | Hard TTL (×4, status ×2) | L2 |
|---|---|---|---|
| match / timeline | archive | — | archive |
| match id list | 120 s | 480 s | no |
| account (and its active region, SITE-09) | 24 h | 96 h | yes |
| summoner | 1 h | 4 h | yes |
| league entries | 300 s | 20 min | yes (a player page without ranks, AVL-03) |
| ladder (apex + paged) | 120 s | 8 min | yes (a full page walk is thousands of calls) |
| spectator | 30 s (+30 s neg) | 2 min | no |
| mastery | 1 h | 4 h | yes |
| rotations | 6 h | 24 h | no |
| platform status | 300 s | 600 s | no |

`CACHE_TTL_OVERRIDES=league=120,spectator=20` keeps working.

**Platform status** (owner, SITE-13, ADR-219) was v1's 60 s / 4 min. The status poller (design/14 §Status poller) reads every platform every `STATUS_POLL_INTERVAL_S` (240 s since SITE-17, inside the 300 s soft TTL) through the fetcher, past the cache read and writing through, so `GET /v1/lol/status/{platform}` is a `HIT` inside the soft TTL; a copy a late or skipped round left past it is served `STALE` and refreshed in the background, as any. Its hard TTL is soft × 2, not × 4 (`Endpoint::stale_multiplier`), so `CACHE_TTL_OVERRIDES=status=120` gives 120 s / 240 s; with `STALE_WHILE_REVALIDATE=false` hard equals soft as for every endpoint. Each platform's last answer is also kept in `platform_status` (above), which survives a restart.

### Canonical key

```
{key_scope}:{endpoint_id}:{host}:{path_params joined by ':'}[:{query hash}]
```

Same shape as v1 `src/cache/keys.ts` minus the Redis type prefix. Negative entries live in the same L1 with `status = 404` rather than under a `neg:` prefix — moka entries are typed, so the distinction is structural, not string-based.

## `key_scope` (unchanged, critical)

```rust
let key_scope = hex::encode(Sha256::digest(riot_api_key.as_bytes()))[..8].to_string();
```

Derived at boot, stored nowhere, included in every L1/L2 key and every `players`/`match_facts`/`ladder_entries` row. Rotate the key → old rows are inert, `matches` (keyed by unencrypted match id) is untouched. Re-resolve tracked players by Riot ID via `POST /v1/admin/tracked-players`, exactly as v1.

## Analytics: incremental counting (THR-03, ADR-182)

Every analytics table is a sum, a `count(*)` or a `count(DISTINCT match_id)` grouped by keys that include the patch and remake, over disjoint matches; the lane head count and `floor_top` sit inside one match. So the rows of two sets of matches add up to the rows of both, and **`aggregate:delta` counts new matches a batch at a time** with the rebuild's own statements, read from a temp copy of the batch's facts and upserted (`games = games + excluded.games`, …, `computed_at = excluded.computed_at`). Nothing stored is a top-N: every `LIMIT` is in a read. A delta's output equals a rebuild's, table by table (property-tested; plan `docs/thr/THR-03-plan.md` §1.4).

- **Stamps.** `analytics_counted.bits` holds one bit per rebuild step for each `(match, key scope)`: a match can hold facts under two key scopes. `write_derived` writes the row at 0 with the facts; a rebuild step sets its bit for every match it read, in that step's transaction (since AVL-05 one transaction per patch and step, a match being in one patch, ADR-215); a delta batch counts each match's missing steps and sets all six, in one transaction. So a delta may run between a rebuild's steps and stay exact, and a crash between batches loses nothing and counts nothing twice.
- **A rebuild in bounded transactions** (AVL-05, ADR-215). `aggregate:analytics` commits one patch's step at a time, newest patch first, after a transaction of its own that deletes the rows of patches no match has (a rebuild of every patch; the patches kept are read from `matches` by each delete, not taken from the rebuild's earlier list, so a patch the delta first counted since the rebuild began keeps its rows: AVL-12). Each transaction saves where the rebuild is in the job's payload, so a restart resumes at the next patch and step and loses at most the open transaction. Nothing finer is exact: a match spans tiers, sides and champions, and a step's bit covers all of its rows.
- **Inputs that change after counting.**
  - A tier that moves (`late_stamp`'s `UNKNOWN` → tier within `TIER_LATE_STAMP_DAYS`, `tiers::stamp`'s NULL → tier): the trigger `match_facts_tier_moved` writes an `analytics_retract` row per step that had counted the player, with the old tier (the oldest, if it moves twice). The next batch takes those counts back, from the facts at the recorded tiers, adds the match again at its tiers now, and deletes any row left counting nothing.
  - A match's first `match_builds` rows (a timeline that came later): its set-build bit is cleared, so the next delta adds only its set builds.
  - Anything else that rewrites a counted match's inputs (facts from an older `FACTS_VERSION`, builds from an older `BUILDS_VERSION`) sets the ladder's `analytics_stamped.dirty_at`: no delta for it until a full rebuild that started after that stamps it again.
- **The switch-over.** V0029's tables start empty. A ladder takes deltas only once a full rebuild has stamped it (`stamped_at` set, `dirty_at` NULL); with `AGGREGATE_DELTA_S` > 0 a rebuild of an unstamped ladder covers every patch whatever `AGGREGATE_PATCH_LIMIT` says, and boot queues one per configured ladder. Any rebuild over every patch stamps the ladder.
- **Batches.** Up to the ladder's uncounted matches at the current `FACTS_VERSION` (a stale one waits for `facts:reextract`) and those with a count to take back (each counted as two), sized from the previous batch's statement time towards `AGGREGATE_DELTA_TARGET_MS` (100), within 5 and `AGGREGATE_DELTA_BATCH` (500). A run starts at the size the ladder's last run ended on (THR-07, ADR-183), kept in memory, and at 50 after a restart: a run is often one batch, so a size reset to 50 every run never followed its time. The commit is timed apart: a WAL checkpoint lands there and says nothing about the batch.

## Analytics reads

The analytics routes read the derived tables only, never `matches` or `match_facts`. Those tables change when `aggregate:analytics` commits or an `aggregate:delta` run ends, so between those a read's answer is a constant (PERF series, ADR-166).

- **Every read seeks** (PERF-01). A read names the filters it has and nothing else. A filter left open (no platform, no tier, `patch=all`) becomes an `IN` over the values the slice actually has, read from `analytics_slices` (ADR-167). So every read is a range seek on its key, `key_scope, platform, queue[, tier], patch, …`. The `(?N IS NULL OR col = ?N)` form is not used: SQLite cannot seek on it, and with statistics it picked the non-covering `champion_stats_slice` index for a full read.
- **Reads with no tier use a tier-summed table** (PERF-02, ADR-168). `champion_stats_totals` is `champion_stats` summed over tier, rewritten in `rebuild_champions`' transaction for the same patches, from the rows just written. `/champions` without `tier`, a champion's summed row, `/patches` and the builds route's top role read it; a read that names a tier, and `byTier`, read `champion_stats`. A read across every platform and patch sums about a third of the rows (the synthetic copy), first per platform and patch in key order and then per champion, so its last sort is a few thousand rows.
- **A tier range is an `IN` over its tiers** (FLT-03, ADR-170). `minTier=DIAMOND` reads the rows of Diamond and every tier above it that the slice has, `tier IN (…)`, on `champion_stats` (never `champion_stats_totals`, which has no tier) and on the facet and build tables; its first sum keeps the key's order (`platform, tier, patch, champion`). Its summed row's pick and ban rates divide by its floor's totals (`analytics_floor_totals`, `champion_ban_floor_totals`), and each `byTier` row by its own tier's slice, as with no range. `/patches` takes no range, as it takes no tier.
- **Builds against an opponent read their own tables** (FLT-04, ADR-171). `opponentId` on the builds route reads `champion_matchup_builds` and `_parts`, keyed as `champion_matchups` up to the opponent; a role left open is an `IN` over the five lanes, so the seek reaches `opponent_id` either way. Without a role the route takes the lane with the most of those builds. `build_source` is the only way a read reaches these tables. Their rows are close to one per laned player-game (about 1.3–1.45 GiB with the parts on production's archive in October 2026, accepted).
- **`ETag`s follow the slice** (THR-03, ADR-182). A route's weak tag is built from the newest `computed_at` of the rows it returns and, since THR-03, of its slice's `analytics_match_totals` rows (key scope, queue, platform or all, patch or all, remakes as asked). A delta stamps only the rows it touches; every match it counts touches its patch's totals row, so a game added to a champion outside the rows returned, which moves the rates' denominators, still moves the tag. `/patches` sums every row of a patch, so its own stamp suffices.
- **Responses are cached by generation** (PERF-03, ADR-169). Each analytics route keeps its serialized 200 and `ETag` in memory, keyed by route, key scope, champion and every parameter as parsed, so two spellings of one query share an entry.
  - **Clearing.** A rebuild clears after its last commit and before it announces `analytics.updated`, and a failed one clears too. A delta clears once a run, after its last batch, not once a batch (THR-03): during a crawl a cached answer is at most one `AGGREGATE_DELTA_S` tick and one run old. A miss that began before a clear doesn't store what it read. An entry is good only for the Data Dragon version it was built at. `/dev/reset` clears with its wipe.
  - **Serving.** A hit, 200 or 304, runs no SQL and sends `X-Cache: HIT`; a computed one sends `MISS`; concurrent misses for one key share one read.
  - **Warming.** After each rebuild the job warms, for every ladder queue, the site's champions call at `patch=all` and with no `patch`, the showcase home's champions call for the rebuilt platform, and both patch lists. So the first visitor after a recompute is served from memory.

## Sizing

Match-v5 payloads run 80–120 KB raw and ~10–15 KB after zstd. Facts add ~1 KB/match.

| Archive | Matches | `riot-proxy.db` |
|---|---|---|
| A few tracked players, a year | ~5k | ~100 MB |
| One Master+ ladder crawl, 100 matches each (~1k players) | ~60k | ~1 GB |
| Emerald-floor crawl on one platform | ~1–2 M | ~20–30 GB |

SQLite is comfortable through the last row. Past that — or if you want cross-platform analytics on the full ladder — flip to Postgres (`--features postgres`, `DATABASE_URL=postgres://…`); the schema above is portable and the query layer is behind a trait.

## Postgres compatibility (feature flag)

Keep every query in plain SQL that both engines accept: no `RETURNING` tricks that differ, `INTEGER` unix-ms timestamps instead of `TIMESTAMPTZ`, JSON as `TEXT`. The two engine-specific spots are `INSERT … ON CONFLICT` (identical) and the job-claim statement (see [06](06-jobs-and-realtime.md#claiming)). A `Store` trait with `SqliteStore` and `PgStore` keeps the rest of the codebase engine-blind.
