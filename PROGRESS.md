# Progress

Legend: [ ] todo · [~] in progress (branch name) · [x] merged (#PR)

## P0 — Foundations
- [x] P0-00 bootstrap (direct to `main`, no PR — see notes)
- [x] P0-01 workspace, toolchain, CI (#1)
- [x] P0-02 config (#2)
- [x] P0-03 logging + metrics + request ids (#3)
- [x] P0-04 SQLite layer (#4)
- [x] P0-05 HTTP skeleton + health (#5)
- [x] P0-06 CLI (#6)
- [x] P0-07 dev tooling (#7)
Exit check: **passed** (2026-09-23, `main` @ `6d7f2f8`)
```
$ rm -rf data && RIOT_API_KEY=<placeholder> cargo run -- serve
  migrated V1__init → "database ready" path=./data/riot-proxy.db
  "bootstrap admin consumer created"
  bootstrap admin key (shown once): rpx_<redacted>          ← stderr, once
  "listening" addr=0.0.0.0:8080
$ curl localhost:8080/healthz        → {"ok":true} [200]
$ curl localhost:8080/metrics        → [200] # TYPE proxy_archived_matches_total counter …
$ kill -TERM <pid>                   → "SIGTERM" → "draining" → "stopped", exit 0
$ cargo run -- key create --name test → Consumer created … API KEY rpx_<redacted> (36 chars)
CI run 35857621010 on main: fmt ✓ clippy ✓ test ✓ build-musl ✓
  target/x86_64-unknown-linux-musl/release/riot-proxy: 14,517,536 bytes, "static-pie linked", stripped  (< 20 MB)
  docker image riot-proxy:ci: 14.6 MB; container healthcheck ✓, /healthz ✓, /readyz ✓, SIGTERM exit 0; docker compose up → /healthz ✓
```
The musl binary was checked in CI, not on the dev box (no `musl-gcc` there; ADR-006/013).

## P1 — Riot client
- [x] P1-01 routing (#10)
- [x] P1-02 endpoint registry (#11)
- [x] P1-03 HTTP client (#12)
- [x] P1-04 rate-limit header parsing (#13)
- [x] P1-05 dev subcommand (#14)
- [x] P1-06 exhaustive host-resolution test for the exit check (#15)
- [x] P1-07 fix: `.env` parsing compatible with v1/node dotenv (#16)
Exit check: **passed** (2026-09-24, `main` @ `ddf9853`, real development key from `.env`)
```
$ just riot account/by-riot-id europe Faker KR1
  → /riot/account/v1/accounts/by-riot-id/Faker/KR1 → NotFound (404)
    The key is accepted (no 401/403), but the Riot ID in the plan's example does not exist.
$ just riot account/by-riot-id europe 'Hide on bush' KR1
  200 /riot/account/v1/accounts/by-riot-id/Hide%20on%20bush/KR1 (461 ms)
  {"puuid":"NkQRxdiN…","gameName":"Hide on bush","tagLine":"KR1"}        ← Riot's raw JSON
$ just riot account/by-riot-id sea 'Hide on bush' KR1
  200 … (sea → asia account host, live)
$ cargo test every_endpoint_group_resolves_to_the_right_host
  ok: 16 endpoints / nine groups × na1, euw1, kr, oc1, vn2 → correct host
```
Found and fixed on the way: `.env` parsing rejected v1-style unquoted values (#16, ADR-020).

## P2 — Rate limiter
- [x] P2-01 port v1 limiter tests first (#19)
- [x] P2-02 windows and scopes (#20)
- [x] P2-03 acquire (single priority) (#21)
- [x] P2-04 observe + freeze (#22)
- [x] P2-05 priorities (#23)
- [x] P2-06 checkpoint/restore (#24)
- [x] P2-07 property test + soak (#25)
Exit check: **passed** (2026-09-25, `main` @ `98f4599`)
```
$ cargo test limiter
  ok. 70 passed; 0 failed; 0 ignored   (lib: ported v1 suite, bucket, headers, persist, proptest)
  ok. 1 passed                          (tests/limiter_restart.rs … restart never over-commits, etc.)
  riot::limiter::proptest::never_over_commits_a_window ... ok   (1 000 cases; fails on a planted off-by-one)
$ cargo test --release --test limiter_soak -- --ignored --nocapture
  admitted 100 in 60s; worst 1 s = 20/20, worst 120 s = 100/100, worst tight 2 s = 6/7   (50 tasks)
docs/design/05-rate-limiter.md: "As built (P2)" section lists every deviation with its ADR.
```

## P3 — Cache, single-flight, fetcher
- [x] P3-01 cache keys + key_scope (#27)
- [x] P3-02 L1 (moka) (#28)
- [x] P3-03 L2 (SQLite write-behind + warm) (#29)
- [x] P3-04 single-flight (#30)
- [x] P3-05 fetcher (#31)
- [x] P3-06 replay harness (#32)
Exit check: **passed** (2026-09-25, `main` @ `9af51a0`)
```
$ cargo test --test fetcher_states        → 17 passed
  every X-Cache value asserted against wiremock:
  HIT ×4, MISS ×4, STALE ×3, HIT-NEG ×1, ARCHIVE ×2, BYPASS ×1   (six values: ADR-022, ADR-031)
  incl. stale-on-5xx, SWR refresh at bulk priority, typed/service 429 retries, RATE_LIMITED hint
$ CI=true cargo test --test replay        → 2 passed (snapshots unchanged)
  cold_summoner_lookup   (10 real exchanges, 2 passes)
  typed_application_429  (synthetic, freeze ≈1 s then MISS)
```
The plan's exit check says `NEG`; per ADR-022 the value is `HIT-NEG`.

## P4 — Public surface
- [x] P4-01 auth (#34)
- [x] P4-02 consumer quota (#35)
- [x] P4-03 OpenAPI scaffolding (#36)
- [x] P4-04 `/v1/riot/*` passthrough (#37)
- [x] P4-05 `/v1/lol/*` typed routes (#38)
- [x] P4-06 dev UI + dashboard shells `[parallel-ok]` (#39)
Exit check (2026-10-04): **passed.** The `spec` and `compare-openapi.py` half passed at P4 (zero missing `/v1/riot/*` and `/v1/lol/*` operation ids, analytics deferred to P7-04 per ADR-037). The owner confirmed in a browser that `/docs` renders Scalar on `v2.0.0-rc.1`, with the info header, response-header table, bearer auth and every tag group (players, riot, lol, static, ws, ops, admin, models).

## P5 — Archive and composites
- [x] P5-01 archive schema (#40)
- [x] P5-02 match archive (#41)
- [x] P5-03 facts extraction (#42)
- [x] P5-04 players + composites (#43; snapshots reviewed by owner)
- [x] P5-05 admin routes (data) (#44)

Exit check (2026-09-30): **passed.**
The real binary ran against Riot with a fresh `DATA_DIR`, making one live call.
```
GET /v1/lol/matches/asia/KR_8393343196   → 200, X-Cache: MISS     (78939 bytes)
SIGTERM, restart serve (same DATA_DIR)
GET /v1/lol/matches/asia/KR_8393343196   → 200, X-Cache: ARCHIVE  (78939 bytes)
cmp: byte-identical (sha256 71b146e59a3b2818…); no RGAPI- in the server log
```
The response shape of `/v1/players/by-riot-id/{gameName}/{tagLine}/profile` matches v1's `ProfileBody` (snapshot `players_routes__players_profile.snap`), reviewed and approved by the owner on #43. The plan's path `/v1/lol/match/{id}` is served as v1's `/v1/lol/matches/{region}/{matchId}`.

## P6 — Scheduler, jobs, realtime
- [x] P6-01 WebSocket hub spike (may run any time after P0) (#46)
- [x] P6-02 events (#47)
- [x] P6-03 durable jobs core (#48)
- [x] P6-04 ticks (#49)
- [x] P6-05 poll handlers (#50)
- [x] P6-06 archive + backfill handlers (#51)
- [x] P6-07 WS auth + wiring (#52)
- [x] P6-08 admin routes (jobs) (#53)

Exit check (2026-09-30, `main` @ `bc15e98` + the exit-check test): **passed.**
`tests/p6_exit.rs` runs the real `serve` pipeline in-process against wiremock (`ServeOptions::riot_base_url`); "kill" aborts the task, so nothing shuts down gracefully. Run with `cargo test --test it p6_exit:: -- --ignored --nocapture`.
```
1. game.started on /v1/ws 9.9 s after the spectator flip: {"championId":134,"gameId":77,"platform":"kr","puuid":"NkQRx…","queueId":420}
2. killed serve: backfill cursor 100 of 150, backfill row still running (1), 100 archive:match rows
3. restarted: backfill resumed at 100 and completed (depth 150); page one read 1×; archive:match rows 150, distinct 150, done 150; matches archived 150
```
The player was tracked through `POST /v1/admin/tracked-players`, which queued the walk, and `game.started` was read on a socket subscribed to `player:<puuid>` with an admin key. It arrived within one `TRACK_POLL_LIVE_S` (10 s) tick. The restart's `recover()` re-queued the running backfill, and the walk resumed from its saved cursor.

## P7 — Data Dragon, ladder, analytics, dashboard
- [x] P7-01 Data Dragon sync + static serving (#55)
- [x] P7-02 ladder enumerate (#56; **+ v1's ladder schema, `POST /v1/admin/ladder/crawl` and `/options`, owner decisions, ADR-054**)
- [x] P7-03 ladder collect + archive (#57; **+ `GET /v1/admin/ladder/crawls`, `DELETE …/crawls/{id}`, and v1's names job, tick and `POST /v1/admin/players/names/backfill`, owner decisions at P7-02**)
- [x] P7-04 analytics (#58; **+ v1's three `/v1/lol/analytics/*` routes, deferred from P4-05 by the owner, ADR-037; v1's analytics schema and remakes kept apart, owner decisions, ADR-056**)
- [x] P7-05 maintenance (#59)
- [x] P7-06 dashboard wiring (#60; screenshots in `docs/img/p7-06-*.png`)

Exit check (2026-10-03, `main` @ `0a3e4bf` + the exit-check test): **passed.**
`tests/p7_exit.rs` runs the real `serve` in-process against a wiremock ladder of 30 players (`LADDER_QUEUES=RANKED_SOLO_5x5 LADDER_TIER_FLOOR=MASTER`), 12 matches each shared by 10 of them. The crawl is started with `POST /v1/admin/ladder/crawl` and watched on `/v1/ws` (`ladder` and `metrics` topics). Run with `cargo test --test it p7_exit:: -- --ignored --nocapture`.
```
crawl: "completed" in 78.8ms
ladder events: crawl.phase collect → archive → completed, ladder.crawl.completed, analytics.updated
match fetches: [1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]
counters: entries 30 players 30 walked 30 match ids 12 queued 12
dashboard: archivedMatches 12 knownPlayers 30 ladder.entries 30 lastCompleted "completed" analytics "completed" topChampions 5 snapshots 1
```
Each match was fetched once from Riot, although every one of them is reachable from ten players' histories. The live `metrics.snapshot` on `/v1/ws` and `GET /v1/admin/metrics` both show the finished crawl, and `/dashboard` answers 200. Screenshots of the dashboard rendering live data in a browser are in `docs/img/p7-06-*.png` (#60).

## P8 — Contract, migration, packaging
- [x] P8-01 port acceptance suite (#62; mock Riot, live opt-in, required `acceptance` CI job; 29/29, ADR-059)
- [x] P8-02 `migrate-v1` subcommand (#63; 1 837 matches/s in release, ADR-060)
- [x] P8-03 built-in TLS (#64; rustls-acme TLS-ALPN-01, 308 redirect, private ops endpoints, ADR-061)
- [x] P8-04 Postgres feature flag, compile-only (#65; `Store` seam, claim routed through `SqliteStore`, ADR-062)
- [x] P8-05 release pipeline (#66; three binaries + GHCR image on `v*`, README for v2, ADR-063; `v2.0.0-rc.0` dry run published: three binaries + sha256sums + image digest)
- [x] P8-06 cut-over runbook (#67; `docs/CUTOVER.md`, ADR-064; owner sign-off pending)
- [x] P8 exit prep (#68; 2.0.0-rc.1, `/docs` in CI's compose check, the release job attaches binaries only)

Exit check (2026-10-04, `main` @ `031acff`, CI run 37127324010 and release run 37127332578): **passed.**
- **Acceptance suite green against v2 with a mock upstream:** CI job `acceptance` (v1's suite, mock Riot, `serve` from this commit):
  ```
  Test Files  5 passed (5)
       Tests  29 passed (29)
  ```
- **`migrate-v1` imports a v1 dump fixture:** `tests/migrate_v1.rs` in CI's `test` job:
  ```
  test the_v1_archive_and_players_arrive_and_consumers_do_not ... ok
  test the_cli_imports_the_text_form_and_the_custom_dump_when_pg_restore_exists ... ok
  ```
  Locally (Postgres 17), a plain `pg_dump --data-only -t matches -t players` of the fixture imports as `imported 19 matches, 1 timelines, 12 players`, one malformed body skipped (ADR-064).
- **`docker compose up` on a clean VM serves `/docs`:** CI's `build-musl` job, on a fresh GitHub-hosted runner, builds the image from `docker-compose.yml`, waits for `/healthz`, then `curl -fsS localhost:8080/docs | grep -qi "<html"` and `/openapi.json` carries `"openapi"`. Both passed.
- **GitHub release `v2.0.0-rc.1`** (pre-release), https://github.com/NinjaGoldfinch/riot-proxy/releases/tag/v2.0.0-rc.1:
  ```
  riot-proxy-darwin-arm64  15225824  5197abf25d782d1484baf9de40ba07319ea783ae4643bc405df584f686ac806a
  riot-proxy-linux-amd64   17954912  237da9a7034c8413a45ccf059ed740dcd7482e2392deca1f2411632930a03af3  (static-pie, < 20 MiB)
  riot-proxy-linux-arm64   15238512  46dce345af9d03c8d7d982575528da6418002f8faeffd3030565a39607a3c78a
  sha256sums
  image ghcr.io/ninjagoldfinch/riot-proxy:2.0.0-rc.1
        @sha256:9309b10b0dd2553ca7552881d71c85ac378c6e7540aa121f0ed9c054f7678980  (amd64 + arm64, anonymous pull 200)
  ```
  Each binary's `--version` was checked against the tag in the run; the amd64 image passed its own healthcheck. `:2` is not pushed for a pre-release (404), as designed (ADR-063).

Owner items still open from P8: P8-06 runbook sign-off. (P8-03's real-domain TLS check was dropped with the feature in RC-03.)

## RC — fixes before 2.0.0 (owner requests after rc.1)
- [x] RC-01 no default platform (#70; player + admin routes require it, analytics sums every platform without it, ADR-065)
- [x] RC-02 account-v1 without a region (#71; region-less `/v1/riot/accounts/*` routes, every internal lookup picks asia → americas → europe by limiter room and 429s, one shared cache entry, ADR-066)
- [x] RC release `v2.0.0-rc.2` (#73; RC-01 + RC-02)
- [x] RC-03 remove built-in TLS (#74; plain HTTP only; `TLS=true` refuses to boot; musl binary 17.9 → 16.6 MB, ADR-067)
- [x] RC-04 `TRUST_PROXY` (#75; default off: the admin allowlist uses the TCP peer, `X-Forwarded-For` only behind a trusted proxy, ADR-068)
- [x] RC release `v2.0.0-rc.3` (#76; RC-03 + RC-04)
- [x] Release `v2.0.0`: the first stable release, with everything on main since rc.3 (owner request 2026-10-10)
- [x] Release `v2.1.0`: BLD-06, TL-02 and OPS-06 since 2.0.0 (owner request 2026-10-11)
- [x] Release `v2.2.0`: DSK-01 to DSK-06 since 2.1.0, cut from DSK-05 (e684251) on `release/2.2.0` so DSK-07's V0021 waits for DSK-05's `facts:reextract` on production (ADR-141); DSK-07 ships in the next release (owner request 2026-10-13)
- [x] Release `v2.3.0`: DSK-07, HOST-01 and ME-01 since 2.2.0, from main; deployed after DSK-05's `facts:reextract` finished on production (ADR-141) (owner request 2026-10-13)
- [x] Release `v2.4.0`: OBJ-01..03 since 2.3.0 (raw bodies to object storage in packs; offload off until `ARCHIVE_OBJECT_URL` is set), from main (owner request 2026-10-14)
- [x] Release `v2.4.1`: the offload trigger re-arms after an absorbed enqueue (#202), chart tables stay open on redraw (#201), the key sheet shows the server's 403 reason (#203), ADM-01 recorded (#204) (owner request 2026-10-14)
- [x] Release `v2.5.0`: OBJ-04 index snapshots, `packs reindex` / `restore-index` / `snapshot` and the R2 replica units (#206, #209), PERF-00 spec (#207), PERF-01 analytics reads seek on their keys (#208) (owner request 2026-10-14)
- [x] Release `v2.6.0`: PERF-02 `champion_stats_totals` (#212), PERF-03 analytics responses cached per aggregate generation and `ANALYTICS_CACHE_ENTRIES` (#213), OBJ-04 safe reclaim and restore-drill docs (#211) (owner request 2026-10-15)
- [x] Release `v2.7.0`: FLT-03 `minTier` tier ranges (V0026, #217), FLT-04 builds against a lane opponent (V0027, #218), FLT-05 the *vs* picker (#219), dashboard dropdowns (#215) (owner request 2026-10-19)
- [x] Release `v2.7.1`: WR-01 a crawl's activity view seeks its indexes (V0028, #229) (owner request 2026-10-20)
- [x] Release `v2.7.2`: WR-02 `/readyz` reports writer progress, `sqlite_write_*` metrics (#231, ADR-180) (owner request 2026-10-21)
- [x] Release `v2.8.0`: THR-03 incremental analytics, `aggregate:delta` (V0029, #233, ADR-182) (owner request 2026-10-21)
- [x] Release `v2.9.0`: THR-07 delta batch size carried between runs (#235, ADR-183), TL-03 boot catch-up after a crawl's collect (#236, ADR-184), THR-04 collect cursor (V0030, #237, ADR-185) (owner request 2026-10-27)
- [x] Release `v2.10.0`: the code review's fixes REV-01 to REV-08 (#239 to #246, ADR-186 to ADR-193), and deploys through CI: `/readyz` reports `version` (DEP-01, #247, ADR-194), the deploy tarball (DEP-02, #248, ADR-195), `deploy.yml` (DEP-03, #249, ADR-196); no migrations (owner request 2026-11-03)
- [x] Release `v2.11.0`: staging and its gate (DEP-04 #251, DEP-05 #252, STG-01..04 #254-#256 #258, ADR-197 to ADR-202, ADR-204); `/status` and `/status/ratelimits` (STS-00..03, #257 #259-#263, ADR-203, ADR-205 to ADR-207); the restart series and its review fixes (AVL-00..16, #264-#266 #268-#278 #285-#287, ADR-208 to ADR-215); `me1` a platform (ME-02, #267, ADR-216); the status poller and `GET /v1/lol/status`, `totalMatches` (SITE-12..14 and SITE-17..20, #280-#283 #288-#291, ADR-217 to ADR-220); test flakes (CI-06 #279, CI-07 #284); migrations V0032 to V0034 (owner request 2026-11-21)
- [x] Release `v2.12.0`: outbound events to `EVENTS_URL` (STS-04, #294, ADR-223); the showcase's free rotation reads Riot's `sr` (SITE-21, #293, ADR-217 amended); no migrations (owner request 2026-11-21)

## OPS — dev environment on Proxmox (owner request 2026-10-05)
- [x] OPS-01 `:edge` image on every push to `main` (#79, ADR-069)
- [x] OPS-02 Proxmox dev VM (#80; `deploy/proxmox/`, CI job `ops`, ADR-070)
- [x] OPS-03 `create-vm.sh --generate-key`: a unique login keypair per VM (#82, ADR-072)
- [x] OPS-04 faster CI: `build-musl` packages its own binary, the source `Dockerfile` builds in a cached `docker` job, caches saved from `main` only (#93, ADR-079)
- [x] OPS-05 each image's GHCR description lists the commits since the image before it (`:edge` and releases), via `scripts/image-description.sh` and index-level annotations; release notes list the PRs (#129, ADR-107)
- [x] OPS-06 `JOB_KIND_LIMITS` (default `aggregate:analytics=1`): the most jobs of a kind that doesn't call Riot running at once, enforced in the claim; `--job-concurrency`; the queue view's `heldKinds`/`held`; a 2-vCPU sizing note in design/07 (#162, owner issue 2026-10-11, ADR-134)

## DEV — dev explorer (owner request 2026-10-05)
- [x] DEV-01 dev explorer at `/dev` (#81; replaces v1's dev UI, forms from the OpenAPI document, never in production, design/10, ADR-071)
- [x] DEV-02 player tab: closable windows, matches paged 10/25/50 with queue/type filters, page summary, inline scoreboard, history and backfill card (#84, ADR-073)
- [x] DEV-03 per-player archive endpoints (`/v1/admin/players/{puuid}/archive[/matches]`), exact backfill counts and an "Archive (all stored)" match source in `/dev`, jsdom page tests in CI (#86, ADR-074)
- [x] DEV-04 scoreboard layout: match header row (patch, length, X-Cache, raw, ×), aligned team tables, right-aligned numbers, side and team totals; match list shows the result, CS and length cleanly (#87, ADR-075)
- [x] DEV-05 Data Dragon images mirrored on first request at `/ddragon/{v}/img/{kind}/{file}`: champion, profile icon, item, spell (#89, ADR-076)
- [x] DEV-06 `/dev/showcase`: example frontend shell, Showcase in the page bar, read-route coverage guard, home view (ladder, status, rotation, top champions) (#95, design/11, ADR-080)
- [x] DEV-07 showcase player view: profile header, rank cards, live-game banner, match history with queue tabs and load more, champion pool, mastery (#98, design/11, ADR-082)
- [x] DEV-08 showcase match detail (scoreboard, gold-difference graph) and champion view (rates by tier, builds, matchups) (#99, design/11, ADR-083)
- [x] DEV-09 Reset tab in `/dev`: `GET`/`POST /dev/reset` (admin, dev only) wipes all fetched data and keeps consumers and the limiter checkpoint (#91, ADR-077)
- [x] DEV-10 page bar across `/dashboard` and `/dev` (Dashboard · Dev explorer · API docs · Metrics), rendered from config so it links only to pages that exist (#92, ADR-078)
- [x] DEV-11 lookup backfill walks the whole history: `LOOKUP_BACKFILL_LIMIT` defaults to and caps at `u32::MAX` (#94, ADR-081)
- [x] DEV-12 showcase layout tested in headless Chromium (playwright-core) at three widths with real Data Dragon-sized images; icons fixed to their CSS size, match cards, scoreboards, headers and chips fixed on narrow screens (#100, design/11, ADR-084)
- [x] DEV-13 dashboard crawl activity: `GET /v1/admin/jobs/queue` (running, up next in claim order, ready/delayed) and `GET /v1/admin/ladder/crawls/{id}` (stage progress with pace and ETA, legs in flight, running/next/failed jobs, jobs ahead, platform downloads); history rows open into it; dashboard jsdom and Chromium layout tests (#101, design/06, ADR-087)
- [x] DEV-14 rune icons mirrored at `/ddragon/{v}/img/perk-images/…` from runesReforged.json; showcase scoreboard and match cards show keystone + secondary style and the champion level as a badge on the portrait; champion builds show rune icons (#103, design/07, design/11, ADR-086)
- [x] DEV-15 fetched timelines are archived whatever `ARCHIVE_TIMELINES` says; the flag only makes archive jobs fetch them (#102, ADR-085)
- [x] DEV-16 dashboard Recompute now: queue `aggregate:analytics` for a picked ladder from the Analytics recompute panel (#104, design/06, ADR-088)
- [x] DEV-17 dashboard Ladder tab cleanup: one card per running crawl (stage bars and totals, the rest in a details fold), past crawls only below and paged by ten, job queue and analytics recompute folded, start form folded unless idle (#105, design/06, ADR-091)
- [x] DEV-18 manual analytics recompute runs first: the route queues `aggregate:analytics` at priority 0 and lifts a rebuild already queued for the ladder, so the next free worker runs it on the matches archived so far (#106, design/06, ADR-090)
- [x] DEV-19 `/dev/jobs`: live job activity (in-memory traces of what each worker's job does: steps, Riot calls, rate-limit waits, outcome) through `GET /v1/admin/jobs/activity` and `/v1/admin/jobs/{id}/activity`, and a page with the workers, the queue, and a closable tab per job that follows it (#108, design/06, design/10, ADR-092)
- [x] DEV-20 dashboard job queue groups alike jobs: one row per kind and platform with its count (a collect row gives the player range), up next reads the next 100 ready jobs (#112, design/06, ADR-093)
- [x] DEV-21 analytics over every patch: `patch=all` sums every aggregated patch on the three analytics routes, `GET /v1/lol/analytics/patches` lists a ladder's patches with their games, and the showcase reads every patch by default with a patch picker (Top champions, champion page) and a region picker (champion page); the API default stays the newest patch (#113, design/11, ADR-094)
- [x] DEV-22 the dev reset stops running jobs first: `Queue::halt` holds the workers and aborts what they run, the reset wipes (jobs included) and lets them go; the response adds `stoppedJobs` (#115, design/06, design/10, ADR-096)
- [x] DEV-23 timelines on by default: `ARCHIVE_TIMELINES` defaults to `true`, so ladder crawls, polls and backfills fetch each archived match's timeline; `false` turns it off (#118, design/04, design/07, ADR-098)
- [x] DEV-24 the showcase and the `/dev` explorer revalidate every call (`cache: 'no-cache'`), so a recompute shows at once instead of after the analytics routes' `max-age=300` (#119, design/10, design/11, ADR-099)
- [x] DEV-25 the champion page's patch picker counts that champion's games: `GET /v1/lol/analytics/patches` takes `championId` and then lists only the patches it was played on, with its games (#120, design/11, ADR-100)
- [x] DEV-26 the matchups rebuild reads each laned fact once (lane head count from a window), so SQLite no longer loops over the whole ladder for every fact: an oc1 recompute's matchups step took 43.8 s (#121, ADR-101)
- [x] DEV-27 the writer keeps the planner's statistics fresh: `PRAGMA optimize` at open, before each analytics rebuild and in the daily maintenance (#123, design/04, design/06, ADR-102)
- [x] DEV-28 analytics count every archived game: every participant of the platform's matches, at the newer of their ladder tier and their last league lookup (new `player_ranks`, recorded from every `league.entriesByPuuid` read), else `UNKNOWN`; matchups from both sides; the showcase shows UNKNOWN last (#127, design/04, design/11, ADR-105)
- [x] DEV-29 a completed crawl looks up the ranks of archived players no ladder or lookup placed: `ranks:lookup` per (platform, queue), up to `RANK_LOOKUP_LIMIT` (50,000) most-games-first, skipping anyone looked up within `RANK_LOOKUP_RECHECK_S` (7 days, new `rank_lookups`), then a recompute, so the champion page's UNKNOWN row shrinks to unranked players (#134, design/04, design/06, design/07, ADR-111)
- [x] DEV-30 the showcase closes up empty item slots: filled slots first (inventory, trinket, role quest slot), empty boxes last, on match cards and the scoreboard (#135, design/11, ADR-112)
- [x] DEV-31 the showcase's item grid puts the trinket in cell 4 and the boots in cell 8 (a bot laner's role quest boots, else the inventory's `Boots`-tagged item); other roles' role quest rewards are not shown (#140, design/11, ADR-116)

## SCH — scheduler fairness and an elastic pool (owner requests 2026-10-08/09)
- [x] SCH-01 rate-limit-aware job claims: one lane per limiter scope plus the job's main endpoint, claims skip a region only when its app limit is full (a capped endpoint blocks only jobs that use it), spread over free regions, rate-limited jobs yield their worker and re-queue without using an attempt (IMPLEMENTATION.md §Post-release — SCH) (#107, ADR-089)
- [ ] SCH-02 elastic worker pool: base `JOB_CONCURRENCY` workers, extra workers spun up while all are busy up to `JOB_MAX_WORKERS`, idle extras exit, `JOB_MAX_PER_GROUP` caps the workers one crawl or one player can hold (IMPLEMENTATION.md §Post-release — SCH)

## THR — crawl and analytics throughput (owner plan 2026-10-09)
Baseline before THR-06a (one kr crawl to MASTER on the dev VM): not yet recorded. Since DEV-23 a crawl fetches timelines by default (ADR-098); record which setting the baseline used.
- [x] THR-06a idle bulk ceiling: `BULK_IDLE_CEILING` replaces `BULK_USAGE_CEILING` for a scope with no interactive request in `BULK_IDLE_AFTER_S` (IMPLEMENTATION.md §Post-release — THR) — #152
- [ ] THR-01 batch fetching: `archive:batch` fetches a crawl's ids `ARCHIVE_BATCH_CONCURRENCY` at a time, so the limiter paces them, not the worker count (IMPLEMENTATION.md §Post-release — THR)
- [x] THR-02 stored tiers: `match_tiers` (V0016) stamped for every solo/flex participant when the match is archived (ADR-105's tier then, never restamped), `UNKNOWN` stamps placed by a later ladder or lookup rank on matches that ended within `TIER_LATE_STAMP_DAYS` (14), `tiers:backfill` at boot and inline before each rebuild, the rebuild joins `match_tiers` (#153, design/04, design/06, design/07, ADR-127)
- [x] THR-03 incremental analytics: `aggregate:delta` adds uncounted matches in short transactions, a stamp bit per rebuild step (V0029) and late tier stamps taken back by a trigger's retract rows; batches sized to `AGGREGATE_DELTA_TARGET_MS`, `AGGREGATE_DELTA_S` tick; the rebuild stays as a repair tool (plan `docs/thr/THR-03-plan.md`, design/04, design/06, design/07, ADR-182) — #233
- [x] THR-07 a delta run starts at the batch size the ladder's last run ended on (IMPLEMENTATION.md §Post-release — THR, ADR-183) — #235
- [x] THR-04 collect cursor: a crawl skips ladder players whose wins + losses equal their cursor (V0030 `ladder_entries.collected_games`/`collected_at`, `ladder_crawls.players_skipped`) and asks the rest only for games since their last collect (`startTime`, `LADDER_COLLECT_OVERLAP_S` 7 200, no depth limit); a stale cursor walks as a first sight (plan `docs/thr/THR-04-plan.md`, design/04, design/06, design/07, ADR-185) — #237
- [ ] THR-05 wider coverage: LAD-02's discover ordered by match count, run alongside archive, tiers stamped for discovered players (IMPLEMENTATION.md §Post-release — THR)
- [ ] THR-06b timeline sampling for crawl matches (IMPLEMENTATION.md §Post-release — THR)
- [ ] THR-06c several matches per write transaction, if measured writer wait justifies it (IMPLEMENTATION.md §Post-release — THR)
- [ ] THR-06d zstd dictionary for match bodies, if an offline trial shows a quarter or more saved (IMPLEMENTATION.md §Post-release — THR)

## LAD — Master players past Riot's 10,000 cap (owner request 2026-10-09)
- [x] LAD-01 say when an apex league is cut off at Riot's cap: `apex_capped` on the crawl (V0008, set in the apex leg's write transaction for a list of `RIOT_APEX_LIST_CAP` or more), `apexCapped` on the crawl routes and the stats snapshot, "Master: top 10,000 only (Riot API limit)" next to the player count on the dashboard crawl card and under the showcase ladder (#117, design/06, design/11, ADR-097)
- [ ] LAD-02 find the Master players the cap leaves out: a `discover` stage that looks up the ranks of archived match participants not on the ladder (IMPLEMENTATION.md §Post-release — LAD)
- [x] LAD-03 re-run the cap checks from `/dev`: `POST /v1/admin/ladder/probe` checks `masterleagues` against `RIOT_APEX_LIST_CAP`, pages league-exp-v4 (`league.expEntries`, new in the registry) and compares the two, and checks that the paged route refuses MASTER. Each check is confirmed / not-seen / changed / error, shown on a new Ladder tab on `/dev` (#114, design/10, ADR-095)

## SITE — requests from ninjagoldfinch.lol (owner request 2026-10-09)
The site's backfill question (item 3) needs no task: the unbounded lookup backfill stays (ADR-081, owner confirmed 2026-10-09); SITE-04 documents it.
- [x] SITE-01 report when each part was last fetched from Riot: `cache.fetched_at` (V0009) beside `content_at`, `fetchedAgeSeconds` on the profile, `matchIdsFetchedAgeSeconds` on the match page, `X-Cache-Fetched-Age` on passthroughs and composites (none from the archive) (#125, design/04, ADR-103)
- [x] SITE-02 `champion` filter on the match page: Riot's newest 20 ids archived first, then the archive paged for that champion (`archive::player::champion_match_ids`), exact `hasMore`, `archive.complete` from the backfill's `doneAt`, `type` refused with it; the showcase's pool rows filter the history (#126, design/11, ADR-104)
- [x] SITE-03 `gameVersion` described as the game build, plus `ddragonVersion`: the newest Data Dragon version in the mirrored `versions.json` with the build's `major.minor` (`Mirror::versions`, `static::ddragon_version_for`), absent when there is none (#131, ADR-108)
- [x] SITE-04 declare response headers in the OpenAPI document (one `components.headers` entry each, referenced from every response that sends it); an Images section on `/ddragon`; `BackfillNotice.limit` explains `4294967295` (#132, ADR-109)
- [x] SITE-05 partial schemas for Riot's account, summoner, league and mastery payloads: the portal's DTOs (`routes::riot_schemas`), required only where the portal and every recording agree, on `ProfileBody`'s parts and the matching passthrough 200s (#133, ADR-110)
- [x] SITE-06 `roleBoundItem` in `PlayerSummary`, next to `item6`: the role quest slot (a bot laner's boots, another role's quest reward), verbatim, absent when Riot didn't send it; the showcase shows it after the inventory (#130, design/11, ADR-106)
- [x] SITE-07 the `/ddragon` image routes in the OpenAPI document (`kind` an enum, the rune `icon` with raw or encoded slashes, `security: [{}]`, empty-bodied 404/502); any patch in Riot's list served, its data file fetched once on demand; `immutable` for a year (#143, ADR-119)
- [x] SITE-08 without `tier`, one row per champion over every tier (`tier: null`): pick and ban rates over every match in the slice from new totals (`analytics_match_totals`, `champion_ban_totals`, V0015, backfilled), averages weighted by games, `limit`/`minGames` on summed rows; the detail's `stats` summed and a new `byTier`; the showcase reads `byTier` (#148, design/04, design/11, ADR-123)
- [x] SITE-09 a player's platform from their account: `account.regionByPuuid` (account-v1 active region, cached as an account), `GET /v1/riot/accounts/region/by-puuid/{puuid}`, `platform` optional on the profile routes (ADR-124) (#149)
- [x] SITE-10 the showcase without a platform picker; champion builds from the search box (#151, design/11, ADR-125)
- [x] SITE-11 no games floor in the API: `minGames` defaults to 0 on the champions, champion detail and builds routes; `AGGREGATE_MIN_GAMES` removed (a leftover setting is ignored); the floor is the caller's (#154, ADR-128)

## BLD — set builds on the champion page (owner request 2026-10-09)
- [x] BLD-01 per-player build facts from the timeline: `match_builds` (purchase order minus undos, finished items, boots, starter, skill order) filled by `builds:extract` before each recompute (#142, ADR-117)
- [x] BLD-02 aggregate set builds: `champion_builds` keyed by the first two finished items, with `champion_build_parts` for the 3rd–5th items, starter, boots, skill order, runes and spells; only players with 2+ finished items count; `analytics::builds` / `build_parts` read them (#145, ADR-120)
- [x] BLD-03 `GET /v1/lol/analytics/champions/{championId}/builds` (the most-played role without `role`, 3 options a step) and the showcase's build tabs, with today's lists as the fallback (#146, design/11, ADR-121)
- [x] BLD-04 one player's build on the match page (starter, boots, finished items with times, skill grid, shop visits), worked out in the browser from the timeline (`playerBuild`, held to BLD-01's golden file); design/11 gets notes for a frontend (#147, ADR-122)
- [x] BLD-05 Viego's possession isn't counted as his skill points: for Viego, a level-up in the ms of his own `ITEM_DESTROYED` is dropped (`extract` takes the match's champions, `playerBuild` the player's); `BUILDS_VERSION` 2; the skill grid grows past 18 points; golden fixture OC1_712417978 (#158, ADR-131)
- [x] BLD-06 Udyr's skill order ranks R with Q, W and E (`"RWEQ"`); `BUILDS_VERSION` 3; golden fixture OC1_706102889 (Udyr, 21 points at level 20) (#160, ADR-132)

## MU — matchups worth reading (owner request 2026-10-09)
- [ ] MU-01 show how much a matchup's win rate can be trusted: `winRateLow` (Wilson 95% lower bound), `sort=confidence`, small samples dimmed in the showcase (IMPLEMENTATION.md §Post-release — MU)
- [ ] MU-02 win rate against what the two champions would be expected to do: `delta` from each champion's lane baseline, a *vs expected* column in the showcase; after DEV-28 (IMPLEMENTATION.md §Post-release — MU)

## INC — the riot-proxy-dev outage of 2026-10-09 (ninjagoldfinch.lol report)
- [x] INC-01 a cancelled read keeps its reader connection: the pool connection and its permit move into the blocking closure and go back together; `/readyz` and a gauge report free readers (#139, ADR-113)
- [x] INC-02 `:edge` only moves forwards: a run whose commit is no longer the head of `main` pushes `:sha-<short>` only (#137, ADR-114)
- [x] INC-03 `riot-proxy-update` waits for the new container to turn healthy and otherwise rolls back to `riot-proxy:previous`, naming both revisions (#138, ADR-115)

## TL — a match and its timeline archived together (owner request 2026-10-10)
- [x] TL-01 whatever stores a match queues its timeline, and a timeline its match, as a priority-0 `archive:match`; timelines no longer need their match first (V0013); a boot catch-up queues the archive's missing halves (#144, ADR-118)
- [x] TL-02 `timelines:backfill`: the missing timelines of archived ranked matches in the newest `TIMELINE_BACKFILL_PATCHES` patches (default 0, off), newest first, one job per region at priority 40 000; 404s marked in `timeline_gaps` (V0018); progress at `GET /v1/admin/timelines/backfill` (#161, ADR-133)
- [x] TL-03 the boot catch-up of missing halves queues after a crawl's collect (priority 20 004) and from a reader, 500 to a write (IMPLEMENTATION.md §Post-release — TL, ADR-184) — #236

## FLT — builds and matchups by rank, opponent and side (owner request 2026-10-10)
Order: THR-02 → FLT-01 → FLT-02 → FLT-03 → FLT-04 → FLT-05, then PAIR.
- [x] FLT-01 `tier` and `side` keys on matchups and every build table, `side` on `champion_stats` (V0017), the row's own player's stamped tier and side; reads sum over them, output unchanged; rows from before V0017 kept with tier and side `''` until one rebuild over every patch of their ladder (`analytics_unsplit`, queued at boot) (#155, design/04, ADR-129)
- [x] FLT-02 `tier` and `side` on the matchups, builds and detail routes; `side=green` and the like are 400; the ETag shape marker is `tier-side`; the champion page's tier picker and *Both · Blue · Red* toggle drive the By tier, Builds and Matchups cards, each naming its slice (#157, design/11, ADR-130)
- [x] FLT-03 `minTier` ranges on the champions, detail, matchups and builds routes (`/patches` ignores it, as it ignores `tier`), with per-floor match and ban totals (V0026); *Master+*, *Diamond+*, *Emerald+* in the picker (#217, design/04, design/11, ADR-170, plan in docs/flt/FLT-03-plan.md)
- [x] FLT-04 builds against a lane opponent: `champion_matchup_builds` and `_parts` (V0027), `opponentId` on the builds route, `winRateLow` on every build; checked on production in v2.7.0 (#218, design/04, design/11, ADR-171, plan in docs/flt/FLT-04-plan.md)
- [x] FLT-05 the *vs* picker on the champion page's build tabs, filled in place from the matchups; each matchup's *Lane* cell links to the builds against that opponent there; the pick in the hash only (`#/champion/{id}/builds/vs/{opponentId}[/{LANE}]`); builds under `SMALL_SAMPLE` (10) games dimmed, with or without an opponent (#219, design/11, ADR-172, plan in docs/flt/FLT-05-plan.md)

## DSK — less disk for the derived data (owner alert 2026-10-13)
The VPS (38 GB) hit 97 %: `riot-proxy.db` 20.26 GB (timelines 12.7 GiB, matches 2.6 GiB, derived tables and their indexes ≈ 3.5 GiB, 1.13 M stale pending `archive:match` rows ≈ 0.4 GiB) plus a 9.9 GiB daily backup. Freed pages stay in the file (no `auto_vacuum`, no room for a `VACUUM`), so each task below defers growth until the raw bodies move off the box and the file is copied compact (design/07 §Reclaiming space). Specs in IMPLEMENTATION.md §Post-release — DSK.
- [x] DSK-01 disk gauges `sqlite_db_bytes`, `sqlite_wal_bytes`, `sqlite_freelist_bytes`, `data_dir_free_bytes`, sampled with the metrics history; `GET /v1/admin/stats` reports the file, WAL, page geometry, free list and free disk; design/07 §Reclaiming space (#164, ADR-135)
- [x] DSK-02 `BACKUP_KEEP` (0 = no on-box backup); the backup step skips itself when free disk is under 1.2 × the file and never fails the rest of `maintenance` (#168, ADR-136)
- [x] DSK-03 `DELETE /v1/admin/jobs?kind&state&minPriority&dryRun`: pending or failed jobs purged in chunks; used to drop the stale crawl backlog (#165, ADR-137)
- [x] DSK-04 `match_facts.tier` replaces `match_tiers` (V0019); `facts:reextract` leaves the tier alone (#166, ADR-138)
- [x] DSK-05 rune pages stored as a positional array, `FACTS_VERSION` 4; the boot catch-up rewrites old rows (#169, ADR-139)
- [x] DSK-06 `WITHOUT ROWID` for `match_builds`, `match_bans` and every analytics table (V0020; after DSK-04) (#167, ADR-140)
- [ ] DSK-10 `DISK_MIN_FREE_MB` (default 10240, 0 = off): the scheduler's claim skips bulk work (crawl collection, crawl/catch-up `archive:match`, `ladder:archive`, `ranks:lookup`, `timelines:backfill`) while free space is low, until threshold + 2 GiB; `diskLow` on `/v1/admin/stats`; `DataDirFreeLow` and `WalLarge` alerts (ADR-226; PR number to fill in)
- [x] DSK-07 `match_facts` `WITHOUT ROWID` without `facts_champ` (V0021); after DSK-06, deployed once DSK-05's rewrite has finished (#170, ADR-141)
- [x] DSK-08 `WAL_SIZE_LIMIT_MB` (`journal_size_limit` on the writer), maintenance TRUNCATE retried and reported as `walTruncated`, archive byte sums read in chunks (PR number set at merge, ADR-225)
- Deferred: puuid → integer player id (the next lever, every table and query); timeline sampling and the zstd dictionary belong to the raw-data work (THR-06b/d).

## HOST — production on Onidel (owner request 2026-10-13)
Before (OVH VPS, 2026-10-13 01:00 UTC): 38 GB disk at 77 %, `riot-proxy.db` 20 GB of which raw bodies 16 GB (230,715 matches at 10.7 KB, 216,475 timelines at 62.3 KB), 1,126,303 jobs pending. After (`ngf-prod-syd1`): `quick_check` ok, `/readyz` ok with 6 of 6 SQLite readers free, backup 21.6 GB in R2 `ngf-backups`, about 44 GB of 115 GB used.
- [x] HOST-01 production moved from the OVH VPS to Onidel Sydney (ONI-4, `ngf-prod-syd1`) with the site and its tunnel; off-box backups to R2 `ngf-backups` every 6 h with 14-day expiry; the old box wiped and renamed `ngf-mon-syd1` for monitoring (#172, ADR-142, design/12 §As executed)

## ME — Middle East match ids (owner report 2026-10-13)

- [x] ME-01 `ME1_` match ids archive from `europe` (#175, ADR-143)
- [x] ME-02 me1 as a platform (owner confirmed the host 2026-11-09) (feat/ME-02-me1-platform, #267, ADR-216); see IMPLEMENTATION.md §Post-release — AVL, finding 2
- [x] OBJ-00 design/12 revised with the owner's answers: Onidel 250 GB primary, R2 replica, 14-day window, `object_store`, bodies packed with a `body_locations` index (ADR-146)
- [x] OBJ-01 object store client and config: `archive::objects` over `object_store`, `ARCHIVE_OBJECT_*` with redaction and production checks (#196, ADR-162)
- [x] OBJ-02 pack format, `body_locations` and reads: `archive::pack`, V0023, reads by byte range, `archive::offload` write and free steps, stats and dashboard counts (#197, ADR-163)
- [x] OBJ-03 `archive:offload`: packs when a kind has a full pack, at boot and after maintenance; frees past `ARCHIVE_BODY_LOCAL_DAYS`; V0024; gauges (#198, ADR-164)
- [x] OBJ-04 reclaim runbook, hourly R2 replica unit and timer, bucket lifecycle rules, daily `archive:index-snapshot`, `packs reindex` / `restore-index` / `snapshot` (#206, ADR-165); done-when (`sqlite_db_bytes` < 8 GB) waits for the reclaim on the VPS. Replica live on production 2026-10-14 (328 objects, metadata checked). Restore drill passed 2026-10-15: the 2026-10-14 backup from `ngf-backups` served a body from R2 with `X-Cache: ARCHIVE`; `packs restore-index` (snapshot of 2026-10-14, 351 packs, plus 2 newer) rebuilt `body_locations` and `body_packs` identical to production's up to `01M4X7KC4YNFC8WNFQTNMJWFR1`
- [ ] OBJ-05 drop `body_zstd`
- [ ] OBJ-06 deletes, compaction and orphan sweep

## ADM — a better admin dashboard (owner request 2026-10-13)
`/dashboard` is v1's page ported verbatim: it shows no disk, backups, traffic, errors or build, polls while hidden, and every snapshot scans `matches` and `jobs`. The series samples the aggregates, adds the missing readings as JSON and rebuilds the page as one embedded file reached through `admin.ninjagoldfinch.lol` behind Cloudflare Access. Specs in IMPLEMENTATION.md §Post-release — ADM; design/13.
- [x] ADM-00 series spec, design/13 (Proposed), the ADM-01 runbook in design/12 (#177, ADR-144)
- [x] ADM-01 owner runbook: `admin.ninjagoldfinch.lol` behind Access (One-time PIN); WAF rule blocking `/metrics`, `/dashboard*`, `/dev*`, `/v1/admin*` (and `/docs`) on `api.`; `ADMIN_IP_ALLOWLIST` removed. Executed by the owner 2026-10-14 (design/12 §Admin hostname behind Access)
- [x] ADM-02 sampled aggregates behind the snapshot and `/v1/admin/stats` (fast 15 s, slow with each history point), `sampledAt`; V0022 `jobs_state_kind` index (#178, ADR-145)
- [x] ADM-03 `GET /v1/admin/info` (build, uptime, features, redacted config) and build identity (`build.rs`, `GIT_SHA` in every workflow) (#180, ADR-147)
- [x] ADM-04 runtime gauges in the snapshot (cache store, gates, inflight, quotas, SQLite readers, disk, interactive waiters) and history (disk, request totals); `cache_l2_dropped_total` (#181, ADR-148)
- [x] ADM-05 recent requests (500) and errors (200) in memory, `GET /v1/admin/recent`; snapshot `requests` and `upstream` by label (#182, ADR-149)
- [x] ADM-06 backups and the last maintenance run, `GET /v1/admin/backups`; `POST /v1/admin/maintenance/run` (#183, ADR-150)
- [x] ADM-07 opt-in `ADMIN_CORS_ORIGINS` on `/v1/admin/*`, `/v1/ws`, `/healthz`, `/readyz` (#184, ADR-151)
- [x] ADM-08 new dashboard shell (`src/ui/admin.html`): rail, health strip, key sheet, socket, Overview tiles; v1's `dashboard.html` deleted; `/dashboard` with ETag (#185, ADR-152)
- [x] ADM-09 Overview charts (SVG helper, 24 h history extended by snapshots, recent errors) and the Traffic tab (by route with p50/p95, Riot calls, live recent requests) (#186, ADR-153)
- [x] ADM-10 Limiter (a card per scope, meters, countdowns, live usage) and Cache (tiers, hit ratio, probe, counted and confirmed purge; `dryRun` on `/v1/admin/cache/purge`) tabs (#187, ADR-154)
- [x] ADM-11 Jobs tab: queues, workers, finished, up next grouped (ADR-093), failed with retry, by kind, a bulk purge gated on a dry run, a job's trace at `#jobs/<id>` (#188, ADR-155)
- [x] ADM-12 Ladder tab: crawl cards with stages, past crawls paged at `#ladder/<id>`, start form, recompute fold, refresh on `crawl.phase` (#189, ADR-156)
- [x] ADM-13 Archive & Storage tab: tiles, the data disk as a stacked bar with 85/95 % warnings, backups (36 h flag, last run, run now), timeline backfill, analytics actions (#190, ADR-157)
- [x] ADM-14 Consumers & Players tab: quota use, create (key shown once), revoke, re-check by hash, tracked players; `?tracked=true` on `/v1/admin/tracked-players` (#191, ADR-158)
- [x] ADM-15 Events (2,000-frame ring, name filters, search, pause, JSON view, unseen badge) and About (build, features, readiness, searchable redacted config) tabs (#192, ADR-159)
- [x] ADM-16 keyboard: `/` palette, `?` help, `1`–`0` tabs, `t` theme, focus trapped in dialogs; accessible-name audits in jsdom and Chromium (#193, ADR-160)
- [x] ADM-17 `/dashboard/config.json` removed, `/dev/jobs` → 302 `/dashboard#jobs`, the old jobs page deleted; design/13 Accepted (#194, ADR-161)
- [ ] ADM-18 optional: Access JWT as admin login (ask the owner first)

## PERF — a fast first champions read (owner request 2026-10-14)
ninjagoldfinch.lol's `/champions` data took 3.9 s, all of it the proxy's analytics reads (ADR-166).
- [x] PERF-00 series spec: tasks, measurements, design/04 §Analytics reads (#207, ADR-166)
- [x] PERF-01 reads that seek on their keys (#208, ADR-167)
- [x] PERF-02 `champion_stats_totals`, summed over tier, for tierless reads (#212, ADR-168)
- [x] PERF-03 analytics responses cached per aggregate generation, warmed after each rebuild (#213, ADR-169)

## CI — a faster pull request (owner request 2026-10-19)

- [x] CI-01 the source `Dockerfile` builds on `main` and on PRs that can change it (#221, ADR-173)
- [x] CI-02 tests in parallel with nextest; coverage in its own job (#222, ADR-174)
- [x] CI-03 the DOM and browser suites in their own `ui` job (#223, ADR-175)
- [x] CI-04 one integration-test binary (#224, ADR-176)
- [x] CI-05 less debug info in dev and test builds (#225, ADR-177)
- [x] CI-06 `sqlite_writes_are_timed_and_the_queue_is_a_gauge` waits for the writer's own bookkeeping before it asserts: it failed in CI run 42563140692 (2026-11-09) and in 170 of 508 runs under load, none of 496 after (#279, `test/CI-06-write-metrics-scrape-race`)
- [x] CI-07 the `ticks` tests wait for the tick loops, not for the rows to look settled: three tests failed in 29 of 300 runs under load, the 17 tick tests none in 100 iterations after; widened 2026-11-17: the maintenance boot tests poll for an expected row and the forced-refresh test's Riot answer alone (2.4 s) outlasts the 2.25 s it asserts; a unit test pins the two `busy` guards; the tick, boot and forced-refresh tests failed 12 of 40 stress iterations under load at `9ca718a`, none after (ADR-214 amended, `test/CI-07-ticks-test-flakes`, #284)

## DOC — the documentation set (owner request 2026-10-19)

- [x] DOC-01 the documentation set under `docs/` (#227, ADR-178) (71 pages, `docs/README.md` index), `docs/api/openapi.json`, the `docs/_meta/tools/` checks, the `docs` CI job and the OpenAPI step in `test` (ADR-178). Not a required check until the owner adds `docs`. Follow-ups: rename one of the two `champions` handlers so the generated `operationId` is unique; commit the live `riot-proxy.service`, `/etc/riot-proxy/env` (redacted) and the `riot-proxy-offsite` timer into `deploy/` to close the top items in `docs/_meta/gaps.md`.

## WR — a writer that is not starved (owner request 2026-10-19)
`/readyz` reported `sqlite: false` on production while the dashboard's crawls tab was open (IMPLEMENTATION.md §Post-release — WR).
- [x] WR-01 a crawl's activity view seeks its indexes: exact ladder kinds, V0028 `jobs_crawl_matches` (#229, ADR-179)
- [x] WR-02 `/readyz` reports writer progress (stamps, CPU clock) instead of queueing behind a write; `sqlite_write_seconds`, `sqlite_write_wait_seconds`, `sqlite_write_queue` (#231, ADR-180)
- [ ] ~~WR-03 shutdown inside systemd's stop timeout~~: superseded by AVL-04 and tracked there (ADR-208)

## PAIR — team pairings (owner request 2026-10-10, outline)
- [ ] PAIR-01 `champion_pairs`: every ally role per player, keyed by tier and side (IMPLEMENTATION.md §Post-release — PAIR)
- [ ] PAIR-02 the pairings route with `allyRole`, `winRateLow` and `delta` (IMPLEMENTATION.md §Post-release — PAIR)
- [ ] PAIR-03 the showcase's *Best with* card (IMPLEMENTATION.md §Post-release — PAIR)

## REV — fixes from the code review (owner request 2026-11-03)
The review's findings, one task each, most severe first.
- [x] REV-01 an unrouted request's `?token=` is redacted from the 404 message, which is logged and kept in the error ring (#239, ADR-186)
- [x] REV-02 a single-flight call frees its slot from its own task, so a call every caller left does not hand its stale result to the next (#240, ADR-187)
- [x] REV-03 the purge glob matches in linear time and the writer only deletes by key (#241, ADR-188)
- [x] REV-04 a job a dead process interrupted on its last attempt is failed at boot instead of re-queued, so it cannot crash-loop the service (#242, ADR-189)
- [x] REV-05 a Riot 200 a job cannot parse is retried, never read as an empty list, rank or game (#243, ADR-190)
- [x] REV-06 a body archived again is packed again unless its bytes are unchanged, so a body whose pack went bad heals instead of being freed back onto it (#244, ADR-191)
- [x] REV-07 the crawl tick fails a running crawl that no live job can finish, so one lost leg no longer holds its ladder for good (#245, ADR-192)
- [x] REV-08 every uploaded pack is read back and hashed before it is recorded, so `free` never drops bodies onto a pack the bucket holds wrong (#246, ADR-193)

## DEP — deploys through CI (owner request 2026-11-03)
Production deploys move to the shared pipeline in `NinjaGoldfinch/ninja-actions` (`deploy/` action, `ninja-deploy` on the host), as ninja-monitor's did: a release is uploaded to `/srv/riot-proxy/releases/`, activated behind the owner's approval on the `prod` environment, health-checked on `/readyz` and rolled back automatically if it fails. Every release goes to staging first, and production takes only a version that passed there (DEP-05).
- [x] DEP-01 `/readyz` reports the running `version`, so a deploy waits for the new binary rather than the old one (#247, ADR-194)
- [x] DEP-02 a release also ships `riot-proxy-x86_64-linux.tar.gz` (the binary and `version.json`, listed in `sha256sums`), the form `ninja-deploy` uploads (#248, ADR-195)
- [x] DEP-03 `deploy.yml`: a release to `prod` through `ninja-actions/deploy@v1`, on the Proxmox runner, behind the owner's approval; the upgrade and rollback docs follow it (#249, ADR-196). Host adopted 2026-11-04: `/srv/riot-proxy` from v2.9.0, `/usr/local/bin/riot-proxy` a link to `current`, `HEALTH_WAIT=600` (a restart took 4 m 58 s to `/readyz` 200)
- [x] DEP-04 the release waits for the Linux builds only and the macOS binary is attached when built, so GitHub's macOS capacity cannot hold a release back (#251, ADR-197)
- [x] DEP-05 every release deploys to staging (`ngf-mon-syd1`) and is smoke-tested there without calling Riot; `staging/smoke` on the tag's commit; prod requires `staging/smoke` or `prod/deployed`, sets `prod/deployed`, `break_glass` for emergencies (owner rule 2026-11-05: nothing reaches production unless it passed on staging; #252, ADR-198)

## STG — staging seeded from production (owner request 2026-11-05)
Staging is seeded from production's daily backup and reads production's packs from the bucket, read-only; its development key is used only for live calls.
- [x] STG-01 `KEY_SCOPE` pins the key scope, so staging reads production's players, facts and analytics across development-key renewals (#254, ADR-200)
- [x] STG-02 `ARCHIVE_OBJECT_READ_ONLY`: staging reads production's packed bodies from the R2 replica and never writes the bucket: no offload, no index snapshot, no body freed, writes refused (#255, ADR-201)
- [x] STG-03 `LADDER_CRAWL_MATCH_LIMIT`: a platform's crawls queue no more matches once it holds that many, archived or queued; skipped matches and the cap on the crawl row, the cap in the ladder options; staging runs 10000 (#256, V0032, ADR-202)
- [x] STG-04 `deploy/staging-seed.sh`: seed or reseed staging from production's newest backup, scrubbed of its keys, queue and caches, after checking the env file, the binary, the backup's age and the disk (#258, ADR-204)

## STS — a status endpoint and outbound events (owner request 2026-11-05)
`GET /status` in the shared ninjagoldfinch status contract for the owner's status bot, the rate-limit table at `GET /status/ratelimits`, background checks, and plain JSON events on state changes (IMPLEMENTATION.md §Post-release — STS, design/14, ADR-203).
- [x] STS-00 series spec: design/14, the plan section, ADR-203 (#257)
- [x] STS-01 build identity: `version` (`dev` off a release tag), `commit`, `built_at`; the startup log line (#259; `build_info::{status_version, short_commit, built_at_rfc3339}` are what STS-02's `/status` reads)
- [x] STS-02 `consumer_requests_total` and `GET /status` with its local-or-admin gate and `STATUS_ALLOW_CIDR`; `checks` empty until STS-02b (#260, ADR-205)
- [x] STS-02b the checks (`riot_api`, `riot_key`, `cache`, `storage`) behind `/status` (split from STS-02, ADR-205; the first of `STATUS_CHECK_PLATFORMS` stands in for the removed `DEFAULT_PLATFORM`, owner, ADR-206) (#261)
- [x] STS-03 the rate-limit table and `GET /status/ratelimits`, admin key only; `riot_app_limit_remaining_pct_<scope>` and `riot_retry_after_s` in `/status` (#263, ADR-207)
- [x] STS-04 outbound events to `EVENTS_URL`: `status::outbound` (the handle, the transition tracker, one delivery worker); `riot_key_rejected` from the client's verdict, `riot_rate_limited` also on a 429 that freezes a scope over 10 s; `EVENTS_URL` redacted (#294, ADR-223). Exit check 2026-11-21: a dev build with a placeholder key against Riot, `STATUS_CHECK_PLATFORMS=oc1`, a 5 s interval and a local listener as `EVENTS_URL`: one `riot_key_rejected` (`{status: 401, method: status.platformData, scope: oc1}`, no `X-Riot-Token`) over five rounds, `riot_key: down`; the log named the listener's host only

## RL — a 429 with a type we do not know (production finding 2026-11-20)
Production (2.11.0) got 429s with `X-Rate-Limit-Type: server` and a `Retry-After` on timeline reads of EUW1 matches. The limiter knew the portal's three types and froze nothing; the fetcher took any type with a `Retry-After` for a freeze and called again at once, up to 8 times (IMPLEMENTATION.md §Post-release — RL, ADR-224).
- [~] RL-01 a 429 of a type we do not know, with a `Retry-After`, freezes the scope as a `service`-typed one does: `RateLimitType::Unknown`, a `warn` and never the accountable-429 error; without a `Retry-After` it is still the untyped backoff, and `proxy_rl_429_total`'s `type` is still the header's value (owner decision 2026-11-21, option (a); #296, `fix/RL-01-unknown-429-type`; ADR-224)

## AVL — available through restarts and busy writers (owner report 2026-11-08)
A production restart on 2026-11-08 logged `listening` and accepted nothing for minutes while the boot tier check walked the archive for `ME1_` matches it cannot stamp (ME-02); profiles then waited behind a 243 s job write, and a SIGTERM in the gap ended in SIGKILL at 90 s (IMPLEMENTATION.md §Post-release — AVL, ADR-208). Order: 00, 01, 02, 06, 04, 03, 07, 05.
- [x] AVL-00 series spec: the plan section, ADR-208, design/03 boot order and design/06 shutdown; `scripts/restart-bench.sh` for staging (#264, ADR-208)
- [~] AVL-01 accept before catching up: `app::serve` starts right after bind; `recover`, the catch-ups and the workers follow in one boot task that honours SIGTERM (#265, ADR-209; the staging bench run, `listening` to the first `/healthz` 200 under 1 s, follows the merge under DEP-05's staging-first rule, owner decision 2026-11-09)
- [x] AVL-02 request-path writes are write-behind: the fetcher's archive writes and the profile routes' `players::upsert` no longer wait for the writer (#266, `feat/AVL-02-write-behind-request-writes`, ADR-210)
- [x] AVL-11 `await_store` is the caller's own wait: the upstream leg always hands the body off and ends the call, `Archive::store_behind` returns a `Stored` handle, and a fetch waits on it only when it asked, whether it led the call, joined it or found the body unstored; at the write-behind's bound a job makes its write itself (review of #266; #276, `fix/AVL-11-await-store-handle`; ADR-210 amended)
- [x] AVL-06 boot checks and the sampler cost nothing when there is nothing to do: a ranked match whose prefix is no platform stamped `UNKNOWN`, a bounded tier check and backfill query, `stale_matches` as `EXISTS`, no 60-second `SCAN matches` (#268, feat/AVL-06-bounded-boot-checks, ADR-213). Per-prefix sweep cursor `tiers_sweep` (V0033; next free V0034), `ARCHIVE_STATS_INTERVAL_S` (3600). Any change that leaves ranked facts with `tier` NULL resets the cursors (ADR-213 §The reset rule)
- [x] AVL-09 the stored copy in time (follows AVL-03): with a positive copy stored, `fetch_or_stored` waits for the fetch `CLIENT_WAIT_BUDGET_MS` plus 250 ms and then serves the copy as `STALE`, where it waited about 76 s for a hung Riot or slept through a limiter freeze with a bulk refresh it had joined; the upstream leg goes on and fills the cache; nothing stored is unchanged. A forced refresh (`?refresh=true`) is bounded at 20 s (`FORCED_REFRESH_WAIT`, review of #274), so a Refresh press answers with the copies inside the site's 30 s while a slow but answering Riot still wins (review of #270; #274, `fix/AVL-09-stored-copy-in-time`; ADR-212 amended)
- [x] AVL-14 a profile part with nothing stored gives up at 20 s with `UPSTREAM_ERROR` instead of holding the profile for the whole fetch (owner decision of 2026-11-17; the ordinary wait when `CLIENT_WAIT_BUDGET_MS` makes that longer); the timeout re-reads the copy and fails the read when it was purged during the wait (owner decision of 2026-11-17); the review's fetcher and route tests and docs, the 20 s injectable for tests (review of #274 and #285; ADR-212 amended; `fix/AVL-14-stored-copy-review`, #285)
- [x] AVL-04 shutdown inside 90 s: after the job grace the writer's running statement is interrupted and its row re-queued (supersedes WR-03) (#271, fix/AVL-04-shutdown-inside-90s, ADR-211)
- [x] AVL-10 a claim queued behind the job write a stop interrupts is dropped, and a claim that runs for a worker that is gone is not made or is put back, so up to 7 ready jobs are no longer left `running` with an attempt counted (review of #271; #275, `fix/AVL-10-queued-claims-at-shutdown`; ADR-211 amended). The worker's claim is a job write; `Db::write_for_caller` is the write with an undo
- [x] AVL-03 stale beats none for `/v1/players/*`: an expired copy served `STALE` when the refresh fails; league entries in L2, the `refreshing` field and composite `X-Cache: STALE` (owner approved 2026-11-09) (#270, feat/AVL-03-stale-beats-none, ADR-212)
- [x] AVL-08 only what a player page reads is kept past its hard TTL: `Endpoint::keep_expired` (seven endpoints) decides it in L1 (`L1::put_kept`, `CacheEntry::kept_until`) and in L2 (`l2::Kept`, the endpoints' key ranges; no migration); `warm` streams newest first and stops at `CACHE_L1_MAX_MB`; every other endpoint is as before AVL-03 (review of #270; #273, `fix/AVL-08-stale-keep-per-endpoint`; ADR-212 amended). `warm` and `sweep` take the `Kept`; `Maintenance::keeping_cache` must be given it, as `serve` does
- [x] AVL-07 ticks remember their last run, so `maintenance`, `names:backfill` and `ddragon:sync` do not fire on every restart; per-ladder crawl and rebuild ticks read the crawl log and `analytics_runs`, timelines one loop per region (#269, feat/AVL-07-ticks-remember-last-run, ADR-214)
- [x] AVL-13 a `maintenance` run that wrote no backup is not the tick's last run when `BACKUP_KEEP` is above 0: the tick counts from the older of its newest `done` row and the newest backup file's modification time, due at once with none on disk; `BACKUP_KEEP=0` unchanged (review of #269; #278, `fix/AVL-13-maintenance-backup-anchor`; ADR-214 amended). The staging check runs with `BACKUP_KEEP=1` for its length and a placeholder named for today's UTC backup, 23 h old, since staging's `BACKUP_KEEP=0` passes no backup directory (review of #278). `Ticks::start_with_backups` takes the backup directory
- [x] AVL-15 the maintenance tick warns about an unreadable `backups/` instead of reading it as empty, and takes its directory from the job; a boot without a backup under a day old runs maintenance, accepted and documented (owner decision of 2026-11-17) (review of #278; ADR-214 amended; `fix/AVL-15-maintenance-tick-review`, #286). Review of #286: an unlistable directory still fails the queued run at its retention listing, so nothing is trimmed until it is readable (pinned by a test; whether the trims should go on is the owner's open question)
- [x] AVL-05 long writes in bounded, resumable transactions: `aggregate:analytics` per step and patch, `maintenance`'s trim in chunks (#272, feat/AVL-05-bounded-rebuild, ADR-215)
- [x] AVL-12 two rebuild faults: the every-patch prune reads the patches it keeps from `matches` in its own statement, so a patch the delta first counted after the rebuild began keeps its rows; a recompute lifts a `running` rebuild's priority (priority only), so its next turn is claimed at 0 (review of #272; #277, `fix/AVL-12-rebuild-prune-and-recompute`; ADR-215 and ADR-090 amended). Review of #277: only the recompute lifts a running row; the match archive's missing-half promotion lifts pending rows only again, so a crawl download keeps its priority when it stores its own match. `prune_patches` takes no list
- [x] AVL-16 the recompute against a running rebuild: adding-a-job names both lift entry points and which may lift a running row, runbook §19 says when the 202 comes and how to see the lift; route, scheduler and prune-race tests (review of #277; #287, `test/AVL-16-recompute-docs-and-tests`)

## SITE (2) — the front page's status card and games pill (ninjagoldfinch.lol request 2026-11-10)
The site asked for RP-1 to RP-5 (`docs/notes/status-card.md` there); the owner added a status poller on a timer (`STATUS_POLL_INTERVAL_S`; every 5 min as first asked) (IMPLEMENTATION.md §Post-release — SITE (2), ADR-217). RP-4 (`me1`) is ME-02 (#267) and needs only a release.
- [x] SITE (2) series spec: the plan section, ADR-217 (#280)
- [x] SITE-12 `totalMatches` on `ChampionStatsResponse`: the slice's matches, each once, the rows' `pickRate` denominator (`Rates::matches_at` of the request's tier: the totals, the floor's totals with `minTier`, the tier's slice with `tier`; 0 with no patch); `totalGames` described as the returned rows' games; `STATS_SHAPE` `tier-side-range-opponent-matches`; the showcase's Top champions header shows matches (RP-5; #281, `feat/SITE-12-total-matches`; ADR-218)
- [x] SITE-19 `totalMatches` review follow-ups: stale `src/routes/analytics.rs` citations re-pointed, the example ETag recomputed for SITE-12's marker from a running server, the review's assertions and a jsdom singular/plural case (review of #281; #290, `docs/SITE-19-total-matches-review`)
- [x] SITE-13 every platform's status read on a timer (`STATUS_POLL_INTERVAL_S` 300) into the cache and `platform_status`; `status` TTL 300 s / 600 s; recordings to `STATUS_RECORDINGS_DIR` (owner, 2026-11-10) (#282, feat/SITE-13-status-poller, ADR-219; stacked on #280)
- [x] SITE-17 status poller review fixes: its own call and a 60 s deadline per read, rows stored as reads end; polls are not traffic and one poll never rejects the key, a round of nothing but refusals does, once (owner decisions of 2026-11-17); default platforms without `ph2`, `th2`, `tw2` (owner decision of 2026-11-17); no cache read; 240 s (owner decision of 2026-11-17); 30 s limiter wait (owner decision of 2026-11-17); recordings directory checked at start, key a `Secret`; state changes logged (review of #282 and #288; ADR-219 amended; `fix/SITE-17-status-poller-review`, #288)
- [x] SITE-14 `GET /v1/lol/status`: every polled platform's counts, worst severity, maintenance in progress and fetch age from `platform_status` (RP-1; after SITE-13; ADR-220) (#283, feat/SITE-14-status-summary; stacked on #282)
- [x] SITE-18 status summary review fixes: an entry older than two poll intervals and a 60 s grace is unavailable (owner decisions of 2026-11-17); the poller off is 404 (owner decision of 2026-11-17); schemas renamed `PlatformStatusSummary`, `PlatformStatusEntry`, `IncidentSeverity` (owner decision of 2026-11-17); charset content type; a non-object body is `unexpected body` (review of #283 and #289; ADR-220 amended; `fix/SITE-18-status-summary-review`, #289)
- [ ] SITE-15 closed incidents and maintenances kept 7 days as `recentlyClosed` (RP-3; after SITE-14; ADR-221); **blocked: do not start.** Its row is rewritten first (the review of #280, 4.5; the owner approves the text) and what one failed read does to an entry's counts is decided
- [~] SITE-16 schemas for the status and rotations bodies: `PlatformDataDto`, `StatusDto`, `ContentDto`, `UpdateDto` and `ChampionInfo` in `routes::riot_schemas`, on the two passthrough 200s (`RIOT_BODIES`); required only where the portal (read again 2026-11-21) and every recording agree; three status bodies and one rotations body from production checked in as bodies only, in this task's pull request (owner decision 2026-11-21); `StatusDto`'s `maintenance_status` and `incident_severity` optional and nullable, since no maintenance entry is recorded; legal values in descriptions, not `enum`s (RP-2; #297, `feat/SITE-16-status-rotations-schemas`; ADR-222)
- [x] SITE-21 the showcase's free rotation reads Riot's `sr`: Riot's body as recorded on production 2026-11-20 is `{"sr":[…],"newplayer":[…]}`, not v1's `freeChampionIds`, so the card read nothing and showed *No rotation published.*; v1's field kept as a fallback; the DOM fake and the acceptance mock answer Riot's shape (owner request 2026-11-21; #293, `fix/SITE-21-showcase-rotation`; ADR-217 amended)
- [x] SITE-20 the SITE (2) spec corrected after its review: the platform triage, the poller-off answer, skips and staleness, SITE-16 made buildable; SITE-15's rewrite waits for the owner, the stacked-task rule (review of #280; #291, `docs/SITE-20-site2-spec-review`; ADR-217 amended)

## MIG — migration safety (owner request 2026-12-28)

- [x] MIG-01 The database migration rule (CLAUDE.md, `docs/REVIEW_RULES.md`), saved migration checksums with their test, and upgrade tests with realistic rows (PR number set at merge, ADR-227)

## Owner review at the P0 gate — resolved 2026-09-24 (ADR-014)
- CORS deferred (off, as v1). License MIT. New metrics use design names without the `proxy_` prefix. Bootstrap-to-stderr and the `NODE_ENV` fallback are confirmed.

## Notes for the next task
- **After SITE-16 (ADR-222):** a passthrough 200 gets a Riot DTO by a struct in `routes::riot_schemas` (the portal's name and fields) and a row in `routes::docs::RIOT_BODIES`; a top-level DTO no route body refers to also goes in `ApiDoc`'s `components(schemas(…))`. `tests/openapi.rs` checks every `.json` in `tests/fixtures/replay/status-platform-data/` and `champion-rotations/` against its route's schema, so a new recording (one with a maintenance entry is the one missing) needs no code. If it fails on a maintenance entry, `StatusDto`'s required list is what to revisit: it rests on incidents alone.
- **After RL-01 (ADR-224):** `RateLimitHeaders::limit_type` is `Some` for any `X-Rate-Limit-Type` value (`RateLimitType::Unknown` outside the portal's three), so "typed" means "the header is there" to the limiter, to `RiotClient::send_as` and to the fetcher alike. A new reader of 429s matches on the parsed type, not on the raw header. What `server` means is not in our sources: nothing may rely on it beyond "not one of the three".
- **SITE-15 (after SITE-14, ADR-220):** `GET /v1/lol/status`'s entries are built in `src/status/poll/summary.rs` (`entry`, `summarize`, `PlatformStatusEntry`, with its unit tests there); the route, its OpenAPI text and the poller-off 404 (`NOT_FOUND`, SITE-18) are in `src/routes/lol.rs`. `recentlyClosed[]` is a new `PlatformStatusEntry` field: add it `#[schema(required = true)]` like the others, decide whether an unavailable entry still lists it (the counts are `null` there, ADR-220), and update `tests/lol_status.rs`' whole-body assertion, the OpenAPI snapshot, `docs/api/openapi.json`, `tests/dom/fake-api.mjs`' `PLATFORMS` and the showcase's `platformChip`. `entry` now takes `max_age_s` (SITE-18), so SITE-15 must also decide whether a stale entry lists `recentlyClosed`. `src/routes/docs.rs`' `STATUS_SUMMARY` rule gives the route's 200 `X-Cache` and `X-Cache-Fetched-Age` but no `X-Cache-Age`, and `headers_for` gives its 404 neither `X-Cache` nor `Retry-After`.
- **SITE (2) (series spec, ADR-217):** ADR numbers are reserved per task, whatever order they merge in: ADR-218 SITE-12, ADR-219 SITE-13, ADR-220 SITE-14, ADR-221 SITE-15, ADR-222 SITE-16. Order: SITE-12 and SITE-13 in parallel; 14 after 13; SITE-17, SITE-18 and SITE-19 (the reviews of #282, #283 and #281) after 13, 14 and 12; SITE-20 (the review of #280) after 17 and 18; 15 after 14, 17 and 18, and after its row is rewritten; 16 when the owner has checked in a status recording and a rotations recording (SITE-20). Owner decisions (2026-11-10): the poller feeds the response cache and `status` becomes soft 300 s / hard 600 s; closed entries kept 7 days; the poller saves recordings; one release after SITE-14. Nothing relies on whether `lol-status-v4` counts against the app limit (unsourced). The portal's `ChampionInfo` (`newplayer`, `sr`) disagrees with v1's example (`freeChampionIds…`): SITE-16 asks the owner if the recording does too. The owner merges every PR; agents stop at CI green.
- **AVL (after AVL-03, ADR-212):** a positive cache entry outlives its hard TTL by `cache::l1::EXPIRED_KEEP` (24 h) as `Lookup::Expired`, in L1 and in L2's warm/sweep; a negative one does not. `Fetcher::fetch` treats `Expired` as a miss (the passthrough rule is v1's); `Fetcher::fetch_or_stored` (every `/v1/players/*` part) serves any positive copy as `STALE` when the fetch fails for any reason but a 404. A composite's `Tally` sends `X-Cache: STALE` and `refreshing: true` when any part was `STALE`, and `stale_warning` names the part. `league.entriesByPuuid` is in L2. A new match on `Lookup` must handle `Expired`.
- **AVL (after AVL-01, ADR-209):** `serve_with` builds the state, binds and spawns `app::serve`, then runs `boot_catch_up` (`recover`, lanes, the catch-up checks) in a `select!` against the shared shutdown future; the workers, ticks and history sampler start only after it returns. `/readyz` is 200 from `listening` on, before the workers start. Tests hold the catch-up with `ServeOptions::catch_up_hold` and stop `serve` with `ServeOptions::shutdown` (a `Notify`, not a signal: `tests/shutdown.rs` SIGTERMs the shared test binary); `tests/boot.rs` is the harness. `cli::run` drops the runtime with a 10 s `BLOCKING_GRACE`, so an abandoned catch-up read no longer holds the process open; AVL-04's writer interrupt is still needed for long job writes.
- **AVL (series spec AVL-00, ADR-208):** ADR numbers are reserved per task, whatever order they merge in: ADR-208 the spec, ADR-209 AVL-01, ADR-210 AVL-02, ADR-211 AVL-04, ADR-212 AVL-03, ADR-213 AVL-06, ADR-214 AVL-07, ADR-215 AVL-05; ADR-216 is ME-02 (`me1` as a platform, the fix for the `ME1_` matches the boot tier check keeps finding). Order of work: 00, 01, 02, 06, 04, 03, 07, 05, each off `origin/main`. Every staging acceptance is a run of `scripts/restart-bench.sh` on `ngf-mon-syd1` (never production), its output pasted into the PR. Owner decisions (2026-11-09): AVL-03 adds `refreshing: boolean` to `ProfileBody` and `MatchPage` and composite `X-Cache: STALE`, the stale parts also in `warnings`; league entries are persisted to L2 (design/04's "TTL ≥ 1 h" rule gains "or its absence makes a player page unavailable"); production's `HEALTH_WAIT` goes from 600 toward 120 once AVL-01 and AVL-04 are on production (owner action, AVL-04's row). The owner merges every PR; agents stop at CI green.
- **After STS-04 (ADR-223):** `status::outbound::start(&state)` turns events on; the handle is `UpstreamWatch::events()` (the no-op `outbound::NONE` until set), so anything that sees the Riot client can emit. A new event is a `Kind` (name and severity), a `Tracker` pair if it is a transition, and a design/14 row: the `detail` shapes are the owner's (2026-11-21). The tracker lives in the handle, so every `Checker` built on one state shares it. Tests drive delivery with a scripted `Post` in paused time; the HTTP client is tested in real time (paused time fires its timeout while it waits on the mock's socket).
- **STS-04 (after STS-03, ADR-207):** the rate-limit table is `UpstreamWatch::rate_limits()` (`status::ratelimits::RateLimitTable`), recorded in `RiotClient::send_as` for every answer with a status, probes included. `status::retry_after_s(&state)` is `riot_retry_after_s` (the limiter's longest freeze, rounded up): STS-04 fires `riot_rate_limited` when it goes above 10 and `riot_rate_limit_cleared` when it returns to 0 (design/14 §Outbound events). `http::auth::require_status_admin` is the admin-only, quota-free gate. Refresh the OpenAPI snapshot with `INSTA_UPDATE=always cargo test --test it openapi`, never by committing a `.snap.new`.
- **STS-03/04 (after STS-02b, ADR-206):** `status::checks::Checker::round(now)` runs one round and is what tests drive (`Checker::new(&state)`); `serve` spawns it. `UpstreamWatch::key()` holds the last 2xx/401/403 as a `KeyVerdict {accepted, status, method, scope, at_ms}`, which is `riot_key_rejected`'s detail; STS-04's tracker can hook `UpstreamWatch::answered`. `Limiter::longest_freeze()` plus `checks::ceil_secs` is `riot_retry_after_s` for STS-03's metric. A probe goes through `RiotClient::send_probe`, which leaves out the scope's traffic stamp and nothing else, so STS-03's rate-limit table sees it.
- **THR-04 collect cursor (ADR-185):** a crawl skips a ladder player whose wins + losses equal `ladder_entries.collected_games` and asks the rest for games since `collected_at` less `LADDER_COLLECT_OVERLAP_S`, uncapped; a first sight (or a cursor older than `TIER_LATE_STAMP_DAYS`) is v1's newest-`LADDER_BACKFILL_LIMIT` walk. THR-05's discovered players get their cursor on their first collect through the same path, as long as discover upserts their `ladder_entries` row before the next crawl's collect. `startTime` compares the game's end (checked 2026-10-27, ADR-185).
- **ADM (dashboard):** ADM-00 to ADM-17 are done (ADM-01 by the owner, 2026-10-14); ADM-18 (Access JWT login) is optional and waits for the owner. `admin.html` is 159,886 bytes of its 163,840-byte (160 KB) budget (2026-10-26): a new tab needs the budget raised first. Tabs register in `TABS` in `src/ui/admin.html`; DOM tests build pages with `tests/dom/admin-harness.mjs` against `fake-admin.mjs`.
- **Names backfill:** `names:backfill` and `POST /v1/admin/players/names/backfill` (v1's job that fills Riot IDs from archived matches) landed with P7-03 (#57): `src/jobs/names.rs`, a daily tick, queued when a crawl ends, tests in `tests/ladder.rs`.
- **Events** keep v1's names plus `crawl.phase` (ADR-045): P7-04 publishes `analytics.updated`; P7-02/03 publish `crawl.phase` and `ladder.crawl.completed`; the dashboard's names already match.
- Routes: follow `src/routes/riot.rs`, which uses `http::validate::*` for v1 rules and `routes::passthrough::{respond, options}`. Add read routers to `routes::docs::api_router`'s `read` group so they get auth+quota. `tests/common::app_with(env, wiremock_uri)` gives a full app. v1's `/v1/lol` bodies are raw passthrough too (`PassthroughResponse`), so P4-05's "typed" part is request validation.
- OpenAPI: add routes to `routes::docs::api_router()` as `OpenApiRouter`s with `#[utoipa::path]` handlers. `just`/CI check: `cargo run -- spec > /tmp/spec.json && scripts/compare-openapi.py docs/contract/v1-openapi.json /tmp/spec.json --prefix /v1/riot/ --prefix /v1/lol/` (16 missing at P4-03). The `tests/snapshots/it__openapi__openapi_document.snap` changes with every documented route; review it.
- Disk: `target/` reached ~26 GB with debug, release and feature builds and hit the session's disk allowance. `rm -rf target/release target/debug/incremental` frees ~10 GB.
- Auth: protect routers with `.route_layer(axum::middleware::from_fn_with_state(state.clone(), http::auth::require_read))` (or `require_admin`); handlers take `Extension<Arc<http::auth::Consumer>>` (has `quota_per_min` for P4-02). `AppState.auth: Arc<Auth>`; admin revoke calls `auth.invalidate(hash)` (done in P5-05).
- Replay: `tests/replay.rs` + `tests/fixtures/replay/` (README documents re-recording). Since P5-02, pass-2 matches in `replay__replay_cold_summoner_lookup.snap` are `ARCHIVE`.
- Fetcher: `state.fetcher.fetch(RiotRequest, FetchOptions{priority, bypass}) -> Result<FetchResult{body, x_cache, cache_age}, FetchError{api, x_cache}>`. Routes (P4-04) must set `X-Cache`/`X-Cache-Age`, including on HIT-NEG errors. `?refresh=true` → `bypass`, admin only (P4). The `Archive` trait's SQLite implementation is `archive::SqliteArchive` (P5-02); `archive::matches::{get, put, filter_unarchived, get_timeline, put_timeline}` for jobs.
- Single-flight: `singleflight::SingleFlight<K,T,E>::run(key, || async {..}) -> Flight{value, did_work}`; `E: From<WorkFailed> + Clone`. The work is spawned, so put the cache write *inside* the work closure.
- Cache: `cache::ResponseCache::new(L1, Some(L2Writer::spawn(db)))` with `get`, `put(key, ep, body, &ttls)`, `put_negative(key, ep, ttl)`, `shutdown()`. **P3-05 must wire into `serve`:** `l2::warm` + `l2::sweep` at boot, `cache.shutdown()` after the drain. `crate::clock::Clock` converts Instant↔unix ms.
- L1: `cache::l1::{L1::from_config, get → Lookup::{Fresh,Stale,Miss}, put(key, body, &ttls), put_negative, insert_entry (for L2 warm), invalidate_where}`. Entries hold tokio `Instant`s; P3-03 must convert to and from unix ms, e.g. with `riot::limiter::persist::Clock`.
- Cache keys: `cache::keys::{KeyScope::from_key(&cfg.riot_api_key), cache_key(&scope, &req), derived_key, scoped_purge_pattern}`, in design 04's readable shape (owner, ADR-027). `RiotRequest.params` holds the encoded path params. No `neg:` prefix: L1 entries carry their status.
- `AppState` now has `limiter: Arc<Limiter>` and `limiter_restored`; `serve` restores, checkpoints every 10 s and on shutdown (`riot::limiter::persist`). `/readyz` body is `{ok, sqlite, limiter}`.
- Limiter: **sliding-log windows** (owner, ADR-023), not design/05's fixed counters. The API is in `src/riot/limiter/mod.rs` (todo!() bodies). `tests.rs` holds 24 ported cases, `#[ignore = "P2-0x"]` by task; un-ignore them as each task lands. Use `tokio::time::Instant` everywhere so `start_paused` tests work. `bucket::Window` (sliding log: `try_take`, `rollback`, `next_free`, `sync`, `prune`), `ScopeState::reconfigure`, `ScopeEntry {app, app_known, methods, frozen_until}`; `Limiter::lock()` is a std `Mutex` and must never be held across an await.
- Dev CLI: `just riot account/by-riot-id europe 'Hide on bush' KR1`. A real dev key is in `./.env` (gitignored; dev keys expire every 24 h).
- Headers: `riot::limiter::headers::{RateLimitHeaders::from_headers, parse_limits, parse_counts, RateLimitType, BOOTSTRAP_APP_LIMITS}`. The client still reports the 429 type as a raw string; P2-04 can convert with `RateLimitType::parse`.
- Service-429 backoff (owner, ADR-021): use **v1's numbers**, 500 ms × 2ⁿ capped at 8 s, ±20 %, 3 tries, implemented in the fetcher (P3-05), not the client.
- Client: `RiotClient::new(&cfg)` / `with_base_url(&cfg, mock_uri)`; `RiotRequest::new(ep, target, &params)?.query(k, Some(v))?`; `client.send(&req) -> Result<RiotResponse, RiotError>` (errors carry `headers`). v1's retry policy lives in the fetcher (ADR-031).
- Endpoints: `riot::endpoints::{ENDPOINTS, Endpoint::by_id, Endpoint::path(&[..]), target_for_platform/region, TtlPolicy::from_config(&cfg).ttls(ep)}`. When the fetcher is wired (P3-05), `serve` should log `ineffective_overrides()` at warn.
- `X-Cache` for negative hits is **`HIT-NEG`** (owner, ADR-022), not design/03's `NEG`. That includes the P3 exit check list.
- Routing: `riot::routing::{Platform, Region}` with `region()`, `account_region()` (sea→asia), `host()`, `parse()` → `BAD_REGION`, and `Platform::from_match_id`. Config's `default_platform` and `ladder_platforms` are typed.
- v1 reference is `NinjaGoldfinch/riot-proxy-deprecated` (cloned at `../riot-proxy-v1`, commit `c86e631`), not `ninja-recorder-deprecated` as §1 of the plan says.
- Repo is **public** (owner decision), not private.
- Toolchain pinned to 1.98.1 (`rust-toolchain.toml`); CI installs it with `rustup toolchain install`.
- rusqlite is held at **0.39** for refinery 0.9 compatibility (ADR-005). Don't bump it without checking refinery's range.
- reqwest 0.13: the feature is `rustls`, not `rustls-tls`. Every reqwest client must use `tls_certs_only(...)` (webpki roots, or empty for plain HTTP), or it fails to build in `FROM scratch` (ADR-007/013).
- `metrics-exporter-prometheus` has default features off (no built-in HTTP listener); P0-03 renders `/metrics` from our own axum route.
- Config: `riot_proxy::config::Config::load(ConfigArgs)`; `ConfigArgs` is a `clap::Args` to `#[command(flatten)]` into `serve` in P0-06. `LOG_LEVEL` is a tracing filter string and `log_format` is already resolved (tty → pretty) for P0-03. Platforms are typed and validated at boot (P1-01). `LADDER_QUEUES`/`LADDER_TIER_FLOOR` are validated at boot since P7-02 (ADR-054).
- Telemetry: `telemetry::init_tracing(&config)`, `telemetry::metrics_handle()` (idempotent), `telemetry::spawn_upkeep(handle)` and `telemetry::metrics_router(handle)` for P0-05 to merge. `http::request_id::request_id` goes on as the **outermost** `axum::middleware::from_fn` layer. Metric names are constants in `src/metrics.rs`; use those, not string literals.
- DB: `db::Db::open(path, readers)` (blocking) or `Db::open_async`; `db.write(|c: &mut Connection| …)` and `db.read(|c: &Connection| …)`, generic over the error type (`E: From<DbError>`). Migrations are `src/db/migrations/V000N__name.sql` (refinery naming, ADR-010); P5-01 adds `V0002__archive.sql`. `Config.database` gives the path (`Database::Sqlite(path)`).
- Error envelope (owner decision): `{error:{code,message,requestId,retryAfter?}}`. Return `http::ApiError` from handlers; `requestId` is filled in automatically (ADR-011).
- App: `app::router(AppState{config,db}, metrics_handle)` and `app::serve(listener, router, app::shutdown_signal()?)`. The CLI lives in `src/cli/` (`serve`, `migrate`, `key create|list|revoke`, `healthcheck`, `spec`); `main.rs` just calls `cli::run()`. Consumer storage is `src/consumers.rs` (`create`, `list`, `revoke`, `bootstrap_admin`, `hash_key`), which P4-01 auth should reuse. Integration-test fixtures are in `tests/common/mod.rs`; `tests/cli.rs` drives the real binary.
- Logs go to **stdout** (JSON). The bootstrap key banner goes to **stderr**.
- The crate is lib + bin (`src/lib.rs`), so `tests/*.rs` can import modules.
- The musl build needs `musl-gcc`, which isn't on the dev box (no sudo), so it's verified in CI only.
- CI (owner decision): required status checks are the job names `fmt`, `clippy`, `test`, `build-musl` (not the workflow name `ci`, which GitHub never reports as a check). Since P0-07, `build-musl` also builds and smoke-tests the Docker image and `docker compose up` (ADR-013).
- No docker on the dev box; image behaviour is verified in CI only. `just` is installed at `~/.local/bin/just`.
- `acceptance/` is v1's suite verbatim (plus its `vitest.acceptance.config.ts`); it hits the real Riot API and is ported in P8-01.
