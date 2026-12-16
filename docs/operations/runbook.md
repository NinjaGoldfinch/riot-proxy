# Operations runbook

Day-two procedures for riot-proxy on `ngf-prod-syd1`: service control, logs, health, key and credential rotation, cache purges, analytics recomputes, and what to do when Riot, the object store, the disk or the job queue misbehave. Every step is one command or one checkable action; messages and limits cite the code that produces them.

Fixed facts used throughout: the unit is `riot-proxy.service` running `/usr/local/bin/riot-proxy serve` as user `riot-proxy` with `EnvironmentFile=/etc/riot-proxy/env` and `WorkingDirectory=/var/lib/riot-proxy` (`docs/design/07-deployment.md:74-97`); the database is `/var/lib/riot-proxy/data/riot-proxy.db`; the proxy listens on `127.0.0.1:8080`. Admin routes need a consumer key with the `admin` scope (`src/http/auth.rs:301-313`); on the box call them over loopback, because the WAF blocks `/v1/admin*` and `/metrics` on `api.ninjagoldfinch.lol` (`PROGRESS.md:342`). Set `ADMIN_KEY` in your shell from the owner's `admin-main` key; never paste a key into a command that lands in shell history you share.

Configuration is read once at start (`Config::load`, `src/cli/mod.rs:83-89`); there is no reload signal (`grep -rn SIGHUP src/` finds nothing), so every change to `/etc/riot-proxy/env` needs a restart.

```bash
rp() { sudo systemd-run --quiet --wait --pipe --uid=riot-proxy -p EnvironmentFile=/etc/riot-proxy/env \
         /usr/local/bin/riot-proxy --data-dir /var/lib/riot-proxy/data "$@"; }   # deploy/README.md:121-122
```

`rp` runs any CLI subcommand as the service user with the service's environment, so keys never appear on a command line.

## 1. Start, stop, restart, status

1. `sudo systemctl status riot-proxy` shows the unit and its last log lines.
2. `sudo systemctl restart riot-proxy` is the normal way to apply an env change or a new binary. design/07 expects it to take under a second (`docs/design/07-deployment.md:233`); on production it took minutes before AVL-01 (§20). On SIGTERM the server logs `shutdown signal received; draining` with `grace_s=10`, finishes in-flight requests for at most 10 s (`src/app.rs:35`, `:308`), lets running jobs finish for 10 s (`src/cli/serve.rs:509`, `:620`), then writes a final limiter checkpoint, waits for the writes still running behind their requests (AVL-02; a job write still running after the job grace is interrupted before this, ADR-211, so it no longer holds them up) and flushes L2 and logs `limiter checkpoint and L2 flushed; stopped` (`src/cli/serve.rs:485-517`). The server accepts from `listening` on, before the boot catch-up (`recover`, the catch-up checks) has run; the job workers start after it, at `starting job workers`, and a SIGTERM during the catch-up stops it at once (ADR-209). Jobs still running are left `running` and re-queued at the next boot (`src/jobs/scheduler.rs:1371-1377`, `:1010`); a write such a job is still running is then interrupted, for up to 5 s, and its transaction rolled back (`job write interrupted at shutdown; its transaction rolled back`; `src/jobs/scheduler.rs:1368`, `:1385`; `src/db/mod.rs:530-551`; `src/db/writer.rs:357`), so the final checkpoint does not wait for it and a stop ends within about 25 s even during a rebuild step (ADR-211).
3. `sudo systemctl stop riot-proxy` before anything that touches the database file or runs `packs restore-index` (`deploy/README.md:123-125`).
4. `sudo systemctl start riot-proxy`, then `curl -s localhost:8080/readyz` until `"ok":true`.
5. A boot that fails on configuration prints `error: Invalid environment configuration:` followed by one `  NAME: message` line each, exits 1 (`src/config.rs:134-135`, `886-890`; `src/cli/mod.rs:83-89`), and `Restart=always` / `RestartSec=2` (`docs/design/07-deployment.md:85-86`) makes it loop: fix the env file, then restart.

## 2. Reading logs

Logs are `tracing` JSON on stdout (`LOG_FORMAT` defaults to `json` when stdout is not a TTY, `src/config.rs:845-852`), one object per line with the innermost span under `span` (`src/telemetry.rs:53-66`). See `observability.md` for the full shape.

1. Follow: `sudo journalctl -u riot-proxy -f -o cat` (`-o cat` prints the raw JSON line).
2. Filter by request id (the `X-Request-Id` echoed on every response, `src/http/request_id.rs:64`): `sudo journalctl -u riot-proxy -o cat --since -1h | grep '"request_id":"01M58N5S2EJ1TCH49N26KVGW69"'`, or with jq: `… | jq -c 'select(.span.request_id=="01M58N5S2EJ1TCH49N26KVGW69")'`.
3. Only warnings and errors: `… | jq -c 'select(.level=="WARN" or .level=="ERROR")'`.
4. One job kind: `… | jq -c 'select(.target|startswith("riot_proxy::jobs"))'`.
5. Raise detail without a restart is not possible; `LOG_LEVEL` is an `EnvFilter` directive read at boot (`src/telemetry.rs:41-42`), for example `LOG_LEVEL=riot_proxy=debug,info`.
6. CLI commands run through `rp` install no log subscriber (only `serve` calls `init_tracing`, `src/cli/serve.rs:96`); their output is what they print.

## 3. Checking health

1. `curl -s localhost:8080/healthz` → `{"ok":true}`; it touches nothing (`src/routes/health.rs:59-72`).
2. `curl -s -i localhost:8080/readyz` → `{"ok":true,"sqlite":true,"limiter":true,"keyScope":"95b708b6","sqliteReaders":6,"sqliteReadersFree":6,"writerBusy":false,"writerBusyMs":0,"writerQueued":0}` (shape `src/routes/health.rs:73-97`; production reports 6 readers, `PROGRESS.md:325`). With the writer idle, `sqlite` means it executed `BEGIN IMMEDIATE; ROLLBACK;` within 2 s; with the writer busy (`writerBusy:true`, `writerBusyMs` its running time, `writerQueued` the writes behind it), that the running write made progress in the last 5 s, from SQLite's progress stamps or the writer thread's CPU clock (`src/routes/health.rs:148-200`; ADR-180). `limiter` means the checkpoint restore has run (`:123`). A 503 carries the same body (`:124-145`), so the booleans say what is wrong. A rebuild no longer makes `sqlite` false; `sqlite:false` with `writerBusy:true` is a stalled writer (see `troubleshooting.md` §1).
3. `curl -s -H "Authorization: Bearer $ADMIN_KEY" localhost:8080/v1/admin/info | jq .` → version, `gitSha`, `builtAt`, `startedAt`, `uptimeSeconds`, `env`, `keyScope`, feature switches and the redacted configuration (`src/routes/admin.rs:2454-2493`). Compare `version` with `/usr/local/bin/riot-proxy --version` after an upgrade.
4. `… /v1/admin/stats | jq .` → archive counts, `archiveBodies{matches,timelines}{local,packed,offloaded}`, `dbFileBytes`, `walBytes`, `dbFreelistPages`, `diskFreeBytes` (`src/routes/admin.rs:890-924`).
5. `… /v1/admin/jobs/stats | jq .` → `kinds{kind→{pending,running,done,failed}}` and `totals` (`src/routes/admin.rs:1371-1395`). A growing `failed` total is the first thing to look at (§14).
6. `… /v1/admin/metrics | jq '{process,disk,sqlite,limiter,queues}'` for the dashboard's snapshot without opening the dashboard (`src/routes/admin.rs:2413-2415`).

## 4. Rotating the Riot key

The cache and most tables are scoped by `KeyScope`, the first 8 hex characters of `sha256(RIOT_API_KEY)` (`src/cache/keys.rs:31-46`): every L1/L2 key starts with it (`:81-99`) and `players`, `match_facts`, `ladder_entries`, `ladder_crawls`, `player_ranks`, `rank_lookups` and every analytics table carry a `key_scope` column (`docs/_meta/scratch/persistence.md` §2). The design states the consequence: rotate the key and the old rows are inert, `matches` and `timelines` (keyed by match id) are untouched, and tracked players are re-resolved by Riot ID through `POST /v1/admin/tracked-players` (`docs/design/04-data-and-cache.md:427-437`).

1. `sudo editor /etc/riot-proxy/env` and set the new `RIOT_API_KEY` (at least 8 characters, `src/config.rs:798-802`).
2. `sudo systemctl restart riot-proxy`.
3. `curl -s localhost:8080/readyz | jq .keyScope` shows the new scope; `/v1/admin/info` shows it too.
4. Expect: every passthrough read is a `MISS` until the new scope warms (L1 was lost at restart anyway; L2 rows under the old scope stay until their `hard_expires` sweep, `src/cache/l2.rs:398-416`, and never match); `GET /v1/admin/tracked-players` lists only the current scope (`src/routes/admin.rs:386-389`), so re-track each player by Riot ID; analytics reads for the new scope are empty until a rebuild under it: with `AGGREGATE_DELTA_S` > 0 boot queues one full rebuild per configured ladder for the unstamped scope (§19), otherwise `POST /v1/admin/analytics/recompute {"platform":"oc1"}`; and `/v1/admin/ladder/crawls` shows only the new scope (`src/routes/admin.rs:1864`).
5. If the new key belongs to the same Riot application (a renewed development key, or a production key re-issued for the same application), the PUUIDs it returns are the same, and you can keep the old rows readable instead: set `KEY_SCOPE` to the old scope (step 3's value before the change) in the same edit. `/readyz` then reports the pinned scope and the boot log a `KEY_SCOPE pins the key scope` warning naming both (ADR-200). Staging always runs this way, pinned to production's scope.
6. Watch for `RIOT KEY REJECTED` (`src/riot/client.rs:529`) in the journal for a minute; none means the key is accepted.

> **TODO (unverified):** whether `match_facts` rows written under the old scope are ever re-derived under the new one. `facts:reextract` selects on `facts_version < 4` only (`src/jobs/analytics.rs:799-884`), and the ADR-1268 note says builds join facts "on the same scope" after a rotation (`docs/DECISIONS.md:1268`); no rotation procedure for facts or analytics is recorded in the repository.

## 5. Rotating or revoking consumer keys

Keys are `rpx_` + 36 characters, stored only as `sha256` (`src/consumers.rs:12`, `:95-107`); names are unique (`src/db/migrations/V0001__init.sql:5-13`), so a rotated key needs a new name.

1. Mint: `rp key create --name site-2026-10 --scopes read --quota 600` prints the key once (`src/cli/key.rs:46-57`); or `curl -s -X POST -H "Authorization: Bearer $ADMIN_KEY" -H 'Content-Type: application/json' -d '{"name":"site-2026-10","scopes":["read"]}' localhost:8080/v1/admin/consumers` (`src/routes/admin.rs:180-219`).
2. Put it in the consumer's config: for the site, `PROXY_KEY` in `/etc/ninjagoldfinch-lol/env`, then `sudo systemctl restart ninjagoldfinch-lol` (`docs/_meta/scratch/siblings.md` §1.8).
3. Check the site still answers: `curl -s http://127.0.0.1:3000/healthz`, then one real page.
4. Revoke the old key: `rp key list` to find its id, then `curl -s -X DELETE -H "Authorization: Bearer $ADMIN_KEY" localhost:8080/v1/admin/consumers/<id>`. The route drops the key from the auth cache at once and closes that consumer's sockets with code 4401 (`src/routes/admin.rs:264-266`; `src/ws/socket.rs:40`). `rp key revoke <id-or-name>` works too but does not touch the running process's cache, so a found key stays valid for up to 60 s (`AUTH_CACHE_TTL`, `src/http/auth.rs:30`).
5. Verify: a request with the old key answers 401 `Missing or invalid API key` (`src/http/auth.rs:296-300`).

Rotating the owner's `admin-main` key is the same procedure with `--scopes read,admin`; update the dashboard's stored key afterwards.

## 6. Rotating object-storage keys

The proxy and `rclone` share the Onidel access key (`deploy/README.md:24-25`).

1. Create the new key in the Onidel console; keep the old one until step 5.
2. `sudo editor /etc/riot-proxy/env`: `ARCHIVE_OBJECT_ACCESS_KEY` and `ARCHIVE_OBJECT_SECRET_KEY` (both or neither, `src/config.rs:1206-1209`).
3. `sudo editor /etc/riot-proxy/rclone.conf`: the `[onidel]` block (`deploy/README.md:51-62`).
4. `sudo systemctl restart riot-proxy`; the journal shows `object store configured store=s3://riot-proxy-archive at https://s3.ap-southeast-2.onidel.cloud` (`src/cli/serve.rs:165-168`; `src/archive/objects.rs:142`). A bad store fails the boot with context `ARCHIVE_OBJECT_URL` (`src/cli/serve.rs:165-169`).
5. Verify a write and a read: `rp packs snapshot` writes today's index snapshot and prints its keys (`src/cli/packs.rs:55-65`); `sudo rclone --config /etc/riot-proxy/rclone.conf lsf onidel:riot-proxy-archive --max-depth 1` (`deploy/README.md:82`); and read an offloaded match as in `deploy/README.md:202`, expecting `X-Cache: ARCHIVE`. `GET /v1/admin/stats` reads SQLite only and does not prove the bucket works.
6. Delete the old key in the console.

## 7. Clearing caches

1. Dry run first: `curl -s -X POST -H "Authorization: Bearer $ADMIN_KEY" -H 'Content-Type: application/json' -d '{"pattern":"summoner.byPuuid:*","dryRun":true}' localhost:8080/v1/admin/cache/purge` → `{"ok":true,"pattern":…,"matched":n,"dryRun":true}` (`src/routes/admin.rs:838-882`). Patterns are Redis-style globs, scoped to the current key unless they already start with a scope (`src/cache/keys.rs:118-181`).
2. Without `dryRun` the call deletes from L1 and L2 (`src/routes/admin.rs:868-880`). The archive (`matches`, `timelines`) is never purged by this route (`:832-833`).
3. A restart empties L1 and re-warms it from L2 (`src/cli/serve.rs:144-157`); only the L2 endpoints (account, summoner, ladder, mastery) come back warm.
4. The analytics response cache has no purge route: it is cleared by every `aggregate:analytics` run, success or failure, and by every `aggregate:delta` run that counted something, and warmed again (`docs/DECISIONS.md:1783-1799`; `src/jobs/analytics.rs:1172-1177`); `POST /v1/admin/analytics/recompute` with `{"platform":"oc1"}` forces one.

## 8. A Riot outage or a suspended key

What you see: `error` lines `RIOT KEY REJECTED` on 401/403 (the full line names `RIOT_API_KEY` and says dev keys expire every 24 h, `src/riot/client.rs:529`; a status poll's 401/403 is `debug` `status poll refused` instead, and a poller round wholly refused logs the line once, SITE-17), `warn` `upstream 5xx` (`:544`) or `network failure contacting Riot API` (`:572`). Consumers get 502 `UPSTREAM_ERROR` `Upstream authentication failed` or `Upstream request failed` (`src/riot/client.rs:184-189`), or a cached copy inside its hard TTL with `X-Cache: STALE` (`src/fetcher.rs:929-949`); archived matches keep answering `ARCHIVE`. Alert: `RiotKeyRejected` (`ops/prometheus-alerts.yml:6-14`).

1. `curl -s localhost:8080/metrics | grep proxy_upstream_requests_total` and read the `status` label: `401`/`403` is the key, `5..`/`network` is Riot or the network.
2. For 401/403: a personal key expires every 24 h (the log line says so); get a new one from the developer portal and follow §4.
3. For 5xx/network: nothing to do in the proxy; the fetcher retries twice (250 ms, 750 ms) then serves stale or fails (`src/fetcher.rs:53-54`, `:929-949`); jobs retry with backoff (§14). Confirm the box can reach Riot: `curl -sI https://oc1.api.riotgames.com/` from the host.
4. A Riot that accepts and does not answer shows differently: no `upstream 5xx`, but `warn` `serving the stored copy: the refresh has not answered` (`waited_ms=2250`, or `20000` for a forced refresh) on profiles, and `warn` `nothing stored and the fetch has not answered; giving up` (`waited_ms=20000`) for a part with no copy (AVL-09, AVL-14).
5. When Riot recovers, `job failed` warnings stop and `proxy_jobs_total{status="completed"}` moves again.

## 9. An accountable 429

The limiter logs `error` `accountable 429: limiter accounting is out of sync; scope frozen` with `scope`, `kind`, `retry_after_s` and freezes the whole scope for Riot's `Retry-After` (`src/riot/limiter/mod.rs:409-440`). Alert: `AccountableRateLimit429` (`ops/prometheus-alerts.yml:16-24`).

1. `curl -s -H "Authorization: Bearer $ADMIN_KEY" localhost:8080/v1/admin/limits/oc1` → `{"scope","usage":[{"window":"20:1","used","limit"},{"window":"100:120",…}],"frozenMs"}` (`src/routes/admin.rs:1012-1029`); `frozenMs` counts down.
2. Wait it out: the freeze is never cleared early (`src/riot/limiter/mod.rs:315-320`), and interactive requests inside their 2 s budget get `RATE_LIMITED` with `Retry-After` meanwhile.
3. If it repeats on one scope, lower `BULK_USAGE_CEILING` (default `0.8`, `src/config.rs:927`) so bulk work leaves more headroom, restart.
4. A `service`-typed 429 is only a `warn` and is not accountable (`src/riot/limiter/mod.rs:426-430`). Nor is one of a type the limiter does not know (`unknown X-Rate-Limit-Type` with the `value`, then `429 of an unknown type with Retry-After; scope frozen`, `src/riot/limiter/mod.rs:432-438`): with a `Retry-After` it freezes the scope the same way (RL-01, ADR-224). Production saw `server` on 2026-11-20.

## 10. An object-store outage

Reads of offloaded bodies log one `warn` ending in `reading from Riot` and fall through to Riot (`src/archive/matches.rs:295`, `:306`, `:317`; `src/archive/mod.rs:216-235`). `archive:offload` returns `Retry` on any store error (`src/jobs/offload.rs:147`) and backs off `30 s × 2^attempts`, fifth failure final (`src/jobs/scheduler.rs:40-42`, `:160-171`); `archive_offload_pending{kind,step}` grows (`src/jobs/offload.rs:204-207`). Nothing is lost: a local body is freed only after its pack is uploaded and verified (`src/archive/offload.rs:89-118`).

1. `sudo rclone --config /etc/riot-proxy/rclone.conf lsf onidel:riot-proxy-archive --max-depth 1` tells the bucket from the proxy.
2. `curl -s -H "Authorization: Bearer $ADMIN_KEY" 'localhost:8080/v1/admin/jobs?kind=archive:offload&state=failed'` shows a run that gave up; retry it with `POST /v1/admin/jobs/{id}/retry` once the store is back, or wait: boot and every daily `maintenance` queue a fresh one (`src/cli/serve.rs:604-609`; `src/jobs/maintenance.rs:220-227`).
3. Reads from Riot during the outage spend Riot tokens; if the outage is long, expect `RATE_LIMITED` on cold archive reads.
4. Onidel gone for good: set `ARCHIVE_OBJECT_ENDPOINT=https://<account id>.r2.cloudflarestorage.com`, `ARCHIVE_OBJECT_REGION=auto` and the R2 keys, restart; nothing else changes (`deploy/README.md:140-142`). Then review `riot-proxy-replica.timer`, whose source is the Onidel bucket (`deploy/README.md:6`, `:15-16`).

> **TODO (unverified):** what the hourly `rclone sync` does when its Onidel source is unreachable (whether it can delete from R2); the repository does not say, so stop the timer before repointing if in doubt.

## 11. Disk full on the shared 120 GB volume

Signals: `data_dir_free_bytes` on `/metrics` (`src/db/disk.rs:73`), `diskFreeBytes` in `/v1/admin/stats`, `warn` `backup skipped: not enough disk` when free space is under 1.2 × (db + wal) (`src/jobs/maintenance.rs:36`, `:313-325`), ninja-monitor's `disk filling`. The database, its WAL, `backups/`, `ddragon/`, the site checkout and journald share the volume.

**The automatic pause (DSK-10, ADR-226).** Under `DISK_MIN_FREE_MB` free (default 10 240 MiB; 0 turns it off) the scheduler stops claiming bulk work; above that plus 2 GiB it resumes. It logs one `warn` `disk low: bulk archiving paused` on entering and one `info` `disk free again: bulk archiving resumed` on leaving, each with `free_bytes` and `threshold_bytes`, and `GET /v1/admin/stats` shows `diskLow` (the Archive tab's Disk free tile says `bulk paused`). It is fed at boot and by the sample taken with each metrics-history point (a minute by default), so it can take up to a minute to notice; when no reading is available it keeps its last state.
- **Paused:** `ladder:collect`, `archive:match` queued by a crawl or the boot catch-up, `ranks:lookup`, `timelines:backfill`, `ladder:archive`. **Still running:** interactive and depth-ranked `archive:match` (a match a client asked for still archives), polls, `ladder:crawl`/`apex`/`walk`, a looked-up player's history walk (`backfill:player` and its depth-ranked `archive:match`; `LOOKUP_BACKFILL_LIMIT` defaults to no limit), `names:backfill`, analytics, `maintenance`, `archive:offload` and any prune job. So Riot calls fall; they do not stop.
- Paused rows stay `pending`, are not purged, and `GET /v1/admin/jobs/queue` still lists them as ready. A job running when the guard trips finishes, and a `ladder:collect` in flight can still queue more `archive:match` rows, which wait.
- The state is in memory and re-read at boot. `archive:offload` frees pages inside the database file, not disk space (step 4): if the database file itself took the space, the pause lasts until you free space (steps 1–5) or lower `DISK_MIN_FREE_MB` and restart.
- To test it, set `DISK_MIN_FREE_MB` above the current free space and restart: the warn line appears once and the bulk rows wait; setting it back and restarting resumes. Alerts: `DataDirFreeLow` (under 15 GiB for 10 m) and `WalLarge` (WAL over 2 GiB for 30 m), §18.

After space is freed, the backup the guard skipped is taken by the next restart or by §16's route; until one is written, every restart runs maintenance (AVL-13, ADR-214).

1. `df -h /var/lib/riot-proxy`; `sudo du -sh /var/lib/riot-proxy/data/backups /var/lib/riot-proxy/data/ddragon /opt/ninjagoldfinch-lol`; `sudo journalctl --disk-usage`.
2. Delete old backups: `BACKUP_KEEP` (default 14, `src/config.rs:940`) prunes to the newest N; the offsite job keeps one locally (`docs/design/12-object-storage-and-hosting.md:819-820`, `:845-846` suggests `BACKUP_KEEP=1`). Remove extra `riot-proxy-YYYY-MM-DD.db` files by hand if needed; they are plain copies.
3. Stop growth: `LADDER_CRAWL_S=0` (no scheduled crawl, `src/config.rs:953`), `BULK_USAGE_CEILING=0` **and** `BULK_IDLE_CEILING=0` (the idle ceiling is raised to 0.95 when unset, `src/config.rs:995-1008`) to hold every bulk fetch while the API keeps serving; restart. Cancel a running crawl with `DELETE /v1/admin/ladder/crawls/{id}` (`src/routes/admin.rs:1886-1910`).
4. Free SQLite pages sooner: lower `ARCHIVE_BODY_LOCAL_DAYS` (default 14; `0` frees every packed body on the next offload run, `src/config.rs:947`; `docs/_meta/scratch/persistence.md` §4), restart, then `POST /v1/admin/maintenance/run` queues `archive:offload` after the maintenance steps. Freed pages go to the free list (`sqlite_freelist_bytes`), not back to the OS (`docs/design/07-deployment.md:191`).
5. Reclaim the file only with the gated swap in `deploy/README.md:222-270`: `rp backup …compact.db` in `tmux`, then `fuser`, the `SQLite format 3` header check, `quick_check`, stop, `PRAGMA wal_checkpoint(TRUNCATE)`, and remove `-wal`/`-shm` only when the WAL is empty. Never delete a non-empty `-wal`: on 2026-10-14 a swap made while the copy was still being written left an unfinished copy as `riot-proxy.db` beside the original's 1.5 GB WAL; the original and its WAL were put back together and nothing was lost (`deploy/README.md:258-265`; `docs/design/07-deployment.md:208`).
6. Where the bytes are: `sqlite3 -readonly riot-proxy.db "SELECT name, SUM(pgsize)/1048576 AS mib FROM dbstat GROUP BY name ORDER BY mib DESC LIMIT 30;"` (`docs/design/07-deployment.md:212-216`).

## 12. Bandwidth approaching 6 TB a month

> **TODO (unverified):** how outbound traffic is measured on the box. Nothing in the repository measures it (`grep -rni vnstat` over the repository finds nothing); Onidel's console or a tool such as `vnstat` installed by hand is the only source.

Levers, in order of effect: `ARCHIVE_TIMELINES=false` (a timeline averaged 62.3 KB against 10.7 KB for a match on the 2026-10-13 count, `docs/design/12-object-storage-and-hosting.md:459-460`); `LADDER_CRAWL_S` and `LADDER_BACKFILL_LIMIT` (`src/config.rs:956`, `:949`; since THR-04 the limit bounds only a player's first collect, and later crawls ask only for games since their last one, so a crawl's match-id requests follow the players who played, ADR-185); `TIMELINE_BACKFILL_PATCHES=0` (`src/config.rs:942`); `LADDER_CRAWL_MATCH_LIMIT`, the most matches a platform may hold before its crawls queue no more (0, no cap, by default; staging runs 10000; a crawl it held back shows `matchesSkipped` and `matchLimit` in `/v1/admin/ladder/crawls` and logs `ladder crawl reached LADDER_CRAWL_MATCH_LIMIT`, ADR-202). The Riot key bounds inbound volume: 100 requests per 2 minutes (`src/riot/limiter/headers.rs:31-42`) is at most 2.16 M requests a month, about 135 GB at 62.3 KB each (derived from those two numbers). The hourly replica `rclone sync` to R2 (`deploy/README.md:87-105`) re-sends only new packs.

## 13. Pausing and resuming background work

| Want | Set (then restart) | Evidence |
|---|---|---|
| No scheduled crawl | `LADDER_CRAWL_S=0` or `LADDER_PLATFORMS=` empty | `src/config.rs:956`, `:879-882` |
| Hold every bulk Riot call, keep the API | `BULK_USAGE_CEILING=0` and `BULK_IDLE_CEILING=0` | `src/config.rs:930-932`, `:976-997` |
| Fewer workers | `JOB_CONCURRENCY=2` | `src/config.rs:922` |
| One rebuild at a time (default) | `JOB_KIND_LIMITS=aggregate:analytics=1,archive:offload=1` | `src/config.rs:130`, `:910` |
| No timelines | `ARCHIVE_TIMELINES=false` | `src/config.rs:941` |
| No incremental analytics; crawls and rank lookups queue full rebuilds as before THR-03 | `AGGREGATE_DELTA_S=0` | `src/config.rs:973`; `src/jobs/analytics.rs:106-115` |

Automatically: below `DISK_MIN_FREE_MB` free the scheduler skips bulk kinds on its own (§11, DSK-10); no restart and no purge. `GET /v1/admin/jobs/queue` still lists those paused rows as ready.

Without a restart: `DELETE /v1/admin/jobs?kind=archive:match&state=pending&dryRun=true` counts, then without `dryRun` deletes pending rows of one kind in 5 000-row chunks (`src/routes/admin.rs:1506-1538`; `src/jobs/scheduler.rs:830-869`); running rows are untouched. Resume by reverting the env and restarting; crawls re-enqueue the missing work on their next tick.

## 14. A stuck or failed job

1. `curl -s -H "Authorization: Bearer $ADMIN_KEY" 'localhost:8080/v1/admin/jobs?state=failed&limit=50' | jq '.jobs[] | {id,kind,attempts,error}'` (`src/routes/admin.rs:1336-1356`). The journal's `job failed` line carries `job`, `id`, `attempts`, `next=pending|failed`, `error` (`src/jobs/scheduler.rs:1125`); `attempts=5` is final (`MAX_ATTEMPTS`, `:40`).
2. Trace it: `GET /v1/admin/jobs/{id}/activity` (in-memory, last 200 finished traces, `src/jobs/activity.rs:40-42`).
3. Retry: `POST /v1/admin/jobs/{id}/retry` sets `pending` with `attempts=0`; refused with `VALIDATION` `An identical job is already queued` when a live duplicate holds the dedupe key (`src/jobs/scheduler.rs:750-792`; `src/routes/admin.rs:1311-1325`).
4. Cancel a pending job: `DELETE /v1/admin/jobs/{id}` → `failed` with error `cancelled` (`src/jobs/scheduler.rs:796-822`).
5. Purge many: §13. `failed` rows are never deleted automatically; `done` rows go after 7 days (`src/jobs/maintenance.rs:38`, `:357-400`).
6. Rows left `running` by a crash are reset to `pending` at boot: `re-queued jobs a previous process left running jobs=n` (`src/cli/serve.rs`; `src/jobs/scheduler.rs`, `Scheduler::recover`); one interrupted on its last (fifth) attempt is `failed` with `interrupted on its last attempt: the process stopped while it ran` instead, so a job that kills the process cannot crash-loop it (`failed jobs a previous process left running on their last attempt jobs=n`, warn; REV-04, ADR-189). Retry such a row from `/v1/admin/jobs` once the cause is fixed. A job that looks `running` for a long time while the process is up is in `GET /v1/admin/jobs/queue` under `running[]` (`src/routes/admin.rs:1924-1941`).

## 15. Forcing a Data Dragon sync

`curl -s -X POST -H "Authorization: Bearer $ADMIN_KEY" -H 'Content-Type: application/json' -d '{"force":true}' localhost:8080/v1/admin/ddragon/sync` → `{"ok":true,"jobId":…}` (`src/routes/admin.rs:1636-1654`). `force` re-downloads the six data files even when the newest version is already mirrored (`src/jobs/ddragon.rs:212-229`, `:287-291`). The journal shows `syncing Data Dragon version=…` then `Data Dragon sync complete files=6 meta=1` (`src/jobs/ddragon.rs:241`, `:258`). The tick runs every `DDRAGON_SYNC_S` (3600 s); at boot it runs only when the last sync finished more than a period ago or never, otherwise the journal shows `tick deferred kind=ddragon:sync next_in_s=…` (`src/config.rs:937`; `src/jobs/ticks.rs:225-403`; ADR-214).

## 16. Forcing maintenance

`curl -s -X POST -H "Authorization: Bearer $ADMIN_KEY" localhost:8080/v1/admin/maintenance/run` → 202 `{"ok":true,"jobId":…,"status":"queued"|"already-queued"}` (`src/routes/admin.rs:2678-2686`). The job backs up (only if today's UTC backup is missing and the disk has room), trims `done` jobs (a kind at a time, 5 000 a write) and old `metrics_history`, sweeps L2, runs `PRAGMA optimize` and `PRAGMA wal_checkpoint(TRUNCATE)`, then queues `archive:offload` and `archive:index-snapshot` (`src/jobs/maintenance.rs:231-287`, `:224-231`). It logs `backup written` or `backup skipped: not enough disk`, then `maintenance done` with `checkpoint_busy`, `wal_frames`, `checkpointed` (`:328`, `:323`, `:282-287`). `GET /v1/admin/backups` shows `lastRun` and `diskFreeBytes` (`src/routes/admin.rs:2599-2622`).

A restart does not run maintenance: the tick fires 24 h after the last run finished (the newest `done` `maintenance` row), at once on a boot only when that is past or no row is left, and logs `tick deferred kind=maintenance next_in_s=…` otherwise (`src/jobs/ticks.rs:225-372`; ADR-214). With `BACKUP_KEEP` above 0 a run that wrote no backup is not that last run (AVL-13): the tick counts from the older of the newest `done` row and the time the newest file in `$DATA_DIR/backups` was written, so a run that skipped the backup (today's existed, the disk was short, the copy failed) does not put the next backup a day off, and a boot with no backup on disk runs maintenance at once and logs `no backup written within the period; maintenance is due now`. After `backup skipped: not enough disk`, free space and restart, or use this route; until a backup is written, every restart runs maintenance (the trim, the history delete, the L2 sweep, `PRAGMA optimize` and a WAL checkpoint), which is the retry, not a fault. The rule is read only at boot: a running process keeps its 24 h interval. This route is how to run it sooner; it does not move the running tick, and at the next restart that run counts as the last run only when it wrote a backup (or `BACKUP_KEEP=0`).

## 17. ninja-monitor alerts

ninja-monitor watches the `riot-proxy.service` cgroup and `/var/lib/riot-proxy`; it never calls the proxy's HTTP endpoints (`docs/_meta/scratch/siblings.md` §2.2). The thresholds below are the example config's (`ninja-monitor:deploy/config.example.toml:64-99`); design/12 records the production values as 2 GiB memory, down after 30 s repeating every 30 min, host memory below 15 %, disk above 70 % and 85 %, CPU above 90 % for 20 min (`docs/design/12-object-storage-and-hosting.md:832-838`).

> **TODO (unverified):** the live `/etc/ninja-monitor/config.toml` on `ngf-prod-syd1` was not read; the two sources above disagree on several thresholds.

| Alert | Do |
|---|---|
| `riot-proxy memory high` (`mem_anon_bytes` > 2 GB for 5 m) | `GET /v1/admin/metrics` → `process.rssBytes`, `cacheStore.l1Bytes`. RSS is mostly the 64 MB SQLite page cache plus L1 (`CACHE_L1_MAX_MB`, 128) (`docs/design/07-deployment.md:177`), the analytics cache (≤ ~21 MB at 512 entries, `docs/DECISIONS.md:1800`) and whatever a rebuild or `facts:reextract` holds. Lower `CACHE_L1_MAX_MB` / `ANALYTICS_CACHE_ENTRIES`, or restart. |
| `riot-proxy down` | §1 step 5: `sudo journalctl -u riot-proxy -n 100 --no-pager` for `error: Invalid environment configuration` or `binding 127.0.0.1:8080`. |
| `disk filling` | §11. |
| `host memory low` | `systemd-cgtop -1` to see which of `riot-proxy`, `ninjagoldfinch-lol`, `cloudflared` holds it; then the row above or a restart of the site. |
| `riot-proxy OOM kill` | `sudo journalctl -k | grep -i oom`; the unit restarts itself; apply the memory row, and check `jobs/stats` for what was running. |

## 18. Prometheus alert rules

Nothing scrapes `/metrics` today (Prometheus on `ngf-mon-syd1` is planned, `docs/design/12-object-storage-and-hosting.md:846-848`); the rules in `ops/prometheus-alerts.yml` are what to apply when it is.

| Rule | Condition | Action |
|---|---|---|
| `RiotKeyRejected` (critical) | any Riot 401/403 in 10 m (`:6-14`) | §8 step 2, then §4 |
| `AccountableRateLimit429` (warning) | any `application`/`method` 429 in 10 m (`:16-24`) | §9 |
| `CacheHitRatioLow` (warning) | hit+neg+stale over all reads < 70 % for 15 m (`:26-41`) | check `CACHE_TTL_OVERRIDES` and `CACHE_L1_MAX_MB`; `troubleshooting.md` §12 |
| `UpstreamErrorRateHigh` (warning) | > 10 % of Riot calls 5xx/network for 10 m (`:43-50`) | §8 step 3 |
| `ProxyDown` (critical) | `up{job="riot-proxy"} == 0` for 2 m (`:52-57`) | §1 |
| `DataDirFreeLow` (warning) | `data_dir_free_bytes` under 15 GiB for 10 m | §11; bulk archiving pauses at `DISK_MIN_FREE_MB` |
| `WalLarge` (warning) | `sqlite_wal_bytes` over 2 GiB for 30 m | §11 step 1; a long reader or stalled checkpoint keeps the WAL growing |

## 19. Analytics: deltas, rebuilds and Recompute now

Since THR-03 (ADR-182) the analytics tables are kept current by `aggregate:delta`: every `AGGREGATE_DELTA_S` (60 s) and after each completed crawl and finished `ranks:lookup`, it counts the matches no rebuild or delta has counted yet, for every configured ladder (`LADDER_PLATFORMS` × `LADDER_QUEUES`), in write transactions sized toward `AGGREGATE_DELTA_TARGET_MS` (100 ms) (`src/jobs/analytics.rs:1125-1310`). A full rebuild (`aggregate:analytics`) is now the repair, not the routine.

1. **First boot after upgrading to V0029.** No ladder is stamped yet, so boot queues one full rebuild over every patch per configured ladder, run one at a time by `JOB_KIND_LIMITS` (`aggregate:analytics=1`), and logs `queued full analytics rebuilds to stamp counted matches ladders=n` (`src/cli/serve.rs:591-602`). By the 2026-10-20 production runs that is about 58 minutes of writer time in all: oc1 532 s, na1 970 s, kr 1012 s, euw1 980 s (`docs/thr/THR-03-plan.md`). (On a synthetic 100 000-match oc1 archive the same boot rebuild took 94 s.) A ladder gets no delta until its rebuild finishes; a restart meanwhile costs only the rebuild in progress, which the next boot queues again. Plan the upgrade for a quiet hour, with crawls paused.
2. **Check it is running.** `curl -s -H "Authorization: Bearer $ADMIN_KEY" localhost:8080/v1/admin/metrics | jq '.analytics.lastRuns[] | {platform,queue,kind,at,ms,games}'`: each ladder has its last `rebuild` and, once stamped, its last `delta` (`src/stats.rs:276-290`). The journal logs `analytics counted platform=… matches=… ms=…` per ladder a delta counted in. On `/metrics`, `proxy_aggregate_runs_total{kind="delta"}` and `aggregate_delta_matches_total{kind="added"}` move. On the synthetic archive above, deltas then counted about 7 000 matches in 43 s over 201 batches, each batch's statements at most 150 ms; expect `aggregate_delta_batch_seconds{part="sql"}` near the target and `part="commit"` under 100 ms apart from WAL checkpoints (0.25–1 s).
3. **`aggregate_delta_pending` rising.** The gauge is the key scope's matches with a step still uncounted, taken at the start of each delta (`src/archive/analytics/delta.rs:224-231`). Steady growth means the deltas are not keeping up or a ladder is waiting: look for a configured ladder with no recent `delta` in `lastRuns` (not stamped, or marked dirty, so a full rebuild is queued or running for it; check `GET /v1/admin/jobs/queue`), for a `facts:reextract` in progress (matches whose facts are below `FACTS_VERSION` wait for it), and at `aggregate_delta_batch_seconds{part="commit"}` for a stalled writer. The count also includes solo and flex matches of platforms or queues that are not configured ladders, which no delta counts, so a non-zero floor that does not grow is expected.
4. **When to press Recompute now** (`POST /v1/admin/analytics/recompute` with `{"platform":"oc1","queue":"RANKED_SOLO_5x5"}`, or the admin page's button; `src/routes/admin.rs:2356-2381`): after editing `matches`, `match_facts` (other than `tier`, which the `match_facts_tier_moved` trigger tracks) or `match_builds` by hand in SQLite, which bypasses the stamps; and when a ladder's numbers look wrong against what a rebuild would give. It rebuilds the newest `AGGREGATE_PATCH_LIMIT` patches (every patch for a ladder not stamped) and takes minutes on production (the timings in step 1), holding the writer one patch's step at a time; a restart resumes it at the patch and step it reached, and pressing the button again while it is part-way moves it up without starting it over (AVL-05, AVL-12, ADR-215). The 202 comes only once the writer is free: the request's own write queues behind the step's open transaction, so expect a wait of seconds on production. To see that it worked, `curl -s -H "Authorization: Bearer $ADMIN_KEY" 'localhost:8080/v1/admin/jobs?kind=aggregate:analytics' | jq '.jobs[] | {id,dedupeKey,state,priority,attempts}'` lists every `aggregate:analytics` row; the ladder's is the one whose `dedupeKey` names it. It is at priority 0, `running`, or `pending` briefly between two turns or while another ladder's rebuild holds the kind's one slot; a `payload.rebuild` object on it means the rebuild was part-way and kept its progress. A rebuild lifted this way keeps priority 0 for all its remaining turns (`src/jobs/scheduler.rs:280-306`), so it takes one worker (`JOB_KIND_LIMITS`, `aggregate:analytics=1`) ahead of every job at priority 100 or a larger number (a lower band: archive downloads by depth, polls, crawls, maintenance) until it finishes. Press it at a quiet hour. It is not needed after running with `AGGREGATE_DELTA_S=0` for a while: each rebuild step stamps the matches it counts, so the next delta adds only what no rebuild counted.
5. **Version bumps.** A `FACTS_VERSION` or `BUILDS_VERSION` change that rewrites counted matches marks their ladders dirty; a dirty ladder gets no delta until a full rebuild that started after the mark (`src/archive/analytics/delta.rs:158-197`). `facts:reextract` queues those rebuilds when it ends, and any later delta queues them for a ladder still dirty (`src/jobs/analytics.rs:875-881`, `:1159-1166`).
6. **Turning it off.** `AGGREGATE_DELTA_S=0` and restart (§13): crawls and rank lookups queue rebuilds again and no tick runs the delta. The stamps stay; turning it back on resumes from them.

## 20. Restarts

Before AVL-01, a production restart was not under a second. From at least 2026-10-26 every boot logged `listening` and then accepted nothing for 1.3 to 5 minutes: `serve_with` bound and logged it, then ran the boot catch-ups one after another before it served, and the tier check among them walked most of the archive to find `ME1_` matches it could not stamp. Profiles then waited behind job writes for minutes more, and a SIGTERM sent during the gap was not seen until the server ran, so systemd killed the process at 90 s. Series AVL fixes this (IMPLEMENTATION.md §Post-release — AVL, ADR-208). AVL-01 (ADR-209) is built: `serve_with` binds, logs `listening` and serves at once (`src/cli/serve.rs:421-426`), then runs the boot catch-up behind the server (`:526-617`), which logs `boot catch-up done ms=…` when it finishes and only then `starting job workers` (`:451-455`); a SIGTERM during it is honoured at once (`boot catch-up stopped; job workers not started` with `reason=shutdown signal`, `:473`, `:638-652`; the same line with `reason=server ended` means the server task ended before the catch-up did and no signal had fired). AVL-06 (ADR-213) is built: the tier check reads only past each match-id prefix's cursor (`src/archive/tiers.rs:279-293`), and a ranked match whose prefix is no platform is stamped `UNKNOWN` (`:60-68`). With AVL-06 the first boot still logs `queued tiers:backfill …` (no prefix has a cursor yet, and that sweep reads every match row once in the background, then `match tiers stamped` with the `ME1_` matches); later boots log neither unless a prefix is new or, with `AGGREGATE_DELTA_S=0`, more than 500 matches were archived past a cursor since the last sweep (the log line `tier sweep due` names the prefix and why). AVL-04 (ADR-211) is built too: a job write still running after the job grace is interrupted and rolled back (`job write interrupted at shutdown; its transaction rolled back`), its job re-queued at the next boot, so a stop during a rebuild step ends in about 25 s (drain 10 s, job grace 10 s, interrupt up to 5 s) instead of at systemd's SIGKILL at 90 s. ME-02 makes `me1` a platform. Until those are on production:

1. Restart at a quiet hour, and expect the site's player pages to fail for some minutes after the restart, until running job writes finish (IMPLEMENTATION.md §Post-release — AVL, finding 4). On a release before AVL-01 they also fail through the gap.
2. On a release before AVL-01, do not restart again while it is in the gap: the second SIGTERM waits for systemd's SIGKILL at 90 s, and whatever a job was writing is lost and done again. With AVL-01 a SIGTERM during the catch-up stops it and the process exits within the drain and 10 s more.
3. To see where a boot is, follow its lines: `sudo journalctl -u riot-proxy -o cat --since -15min | grep -E '"message":"(listening|queued the missing halves of archived matches|queued tiers:backfill for matches archived without tier stamps|boot catch-up done|boot catch-up stopped; job workers not started|starting job workers|shutdown signal received; draining|job write interrupted at shutdown; its transaction rolled back|limiter checkpoint and L2 flushed; stopped)"'`. With AVL-01 the process answers from `listening` on, and `boot catch-up done`'s `ms` is how long the catch-up took; on a release before it, the process accepts nothing between `listening` and `starting job workers` (`troubleshooting.md` §33).
4. A restart no longer runs the daily and hourly jobs again (AVL-07, ADR-214): `maintenance`, `names:backfill`, `ddragon:sync` and the crawl, rebuild and timeline ticks each log `tick deferred kind=… next_in_s=…` and fire at their last run plus their period; only an overdue one, or one with no run on record, fires at boot. A restart within a day of the last `maintenance` therefore logs no `backup written` or `maintenance done`, unless `BACKUP_KEEP` is above 0 and the newest backup file is missing or was written over a day ago (§16): then it logs `no backup written within the period; maintenance is due now` and runs. A run that wrote none while a backup under a day old exists still defers, counted from that file: a backup at 00:05, a run by hand at 23:55 that found today's, a restart at 00:01 runs nothing until 00:05. If `backups/` cannot be read, the boot logs `warn` `backup directory could not be read; maintenance is due now` with the directory and the error (the file's name too when the newest backup's time cannot be read), and queues it; while the directory cannot be listed the run fails at its retention step (`job failed`, five attempts) and nothing is trimmed: fix the directory's owner or mode, then restart or use §16's route (`troubleshooting.md` §13a). The polls and `aggregate:delta` still fire at once. `sudo journalctl -u riot-proxy --since -15min | grep -E 'tick deferred|maintenance done|backup written'` shows which.
5. The deploy's health wait is sized for this gap: `HEALTH_WAIT=600` on production (`PROGRESS.md`, DEP-03: "a restart took 4 m 58 s to `/readyz` 200"), 1800 on staging (`docs/workflows/release-process.md`). Production's is lowered toward 120 once AVL-01 and AVL-04 are live (owner, 2026-11-09).

**Measuring a restart, on staging only.** `scripts/restart-bench.sh` restarts the service, so it is run on staging (`ngf-mon-syd1`) and never here; it refuses a host whose name contains `prod`. Copy it to staging and run it there as root, with a key that has the `read` scope in `ADMIN_KEY` and a player whose data staging holds (staging is seeded from production, `docs/workflows/release-process.md`; its development key must be current, because the profile's league part is fetched from Riot after a restart):

```bash
ADMIN_KEY=... BENCH_TIMEOUT=1800 sudo -E ./restart-bench.sh --stop riot-proxy http://127.0.0.1:8080 <puuid> oc1
```

It prints, from the journal and from probes every 0.2 s: SIGTERM to the old process's `stopped` line (or SIGKILL), start to `listening`, to `queued tiers:backfill …` if logged, to `starting job workers`, to the first `/healthz` 200, `/readyz` 200 and profile 200, and with `--stop` a further SIGTERM to `stopped`, then starts the service again. Beside each is the 2026-11-08 production baseline: a gap of 90 to 300 s, profiles never answering, an exit in 24 s or SIGKILL at 90 s. It exits 1 when a probe never answered 200 within `BENCH_TIMEOUT` (default 600 s). Each AVL task's staging acceptance is one such run, pasted into its PR. On a release before AVL-01, capture where the gap is spent with a stack during it: `sudo eu-stack -p "$(pidof riot-proxy)"` (elfutils) a minute after `listening`; expect `sqlite3_step` under `tiers::any_unstamped` on a blocking thread and the main task in `serve_with`.


## 21. Status poller

What runs (SITE-13, SITE-17, design/14 §Status poller): an in-process task, not a job. A round at every boot, then every `STATUS_POLL_INTERVAL_S` (240 s), one `lol-status-v4` `platform-data` call per polled platform (default every platform but `ph2`, `th2` and `tw2`: 14 calls a round). Each read waits at most 30 s for the limiter (no room: `skipped`, read next round) and 60 s in all (no answer: stored as failed). Results land in L1 (so `/v1/lol/status/{platform}` answers `HIT`) and in `platform_status`, which `GET /v1/lol/status` reads.

1. Is it running? `curl -s localhost:8080/metrics | grep status_polls_total`: each platform's `result="ok"` grows by one a round; `failed` or `skipped` growing names the platform.
2. What it stored: `sqlite3 -readonly riot-proxy.db "SELECT platform, fetched_at, failed_at, error FROM platform_status"` (unix ms; a platform whose `failed_at` is later than its `fetched_at` failed its last read).
3. The journal: `status poll failing` (`warn`, with the error) when a platform's reads start failing, `status poll answering again` (`info`) when they stop; the poller's own lines are once per change. A platform that is down still logs on every attempt from the client and the fetcher (`upstream 5xx`, `network failure contacting Riot API`, `upstream unavailable, retrying`), every round. A round in which every platform refused the key logs `RIOT KEY REJECTED` once (§8).
4. Turn it off or narrow it: `STATUS_POLL_PLATFORMS=none` (off), or a list such as `oc1,kr`, then restart (§13). Off, `GET /v1/lol/status` has nothing to serve and `/v1/lol/status/{platform}` calls Riot on a miss as v1 did; set `CACHE_TTL_OVERRIDES=status=60` to get v1's freshness back.
5. Recordings for SITE-16: with `STATUS_RECORDINGS_DIR` set (writable by `riot-proxy`, so under `/var/lib/riot-proxy`), a 200 that lists an incident is written there once per platform and incident, `<platform>-incident-<id>.json`, the key replaced by `[REDACTED]`. A directory it cannot write logs `error` `STATUS_RECORDINGS_DIR cannot be written` at boot. To check one in: `scp` it off the host, confirm `grep -c RGAPI- <file>` is 0, and put it under `tests/fixtures/replay/` as SITE-16 says.

---
**Sources:** `deploy/README.md:6-16,24-25,51-62,82,87-105,121-125,140-142,202,222-270`, `docs/design/07-deployment.md:74-97,177,191,208,212-216,233`, `docs/design/04-data-and-cache.md:427-437`, `docs/design/12-object-storage-and-hosting.md:459-460,819-830,832-838,846-848`, `docs/DECISIONS.md:1268,1783-1800`, `ops/prometheus-alerts.yml:6-58`, `PROGRESS.md:325,342`, `src/app.rs:35,308`, `src/cli/serve.rs:96,115-126,143-153,165-169,208-219,535-605,617,617-617,619`, `src/archive/tiers.rs:129-294`, `scripts/restart-bench.sh`, `docs/workflows/release-process.md:54,85`, `src/cli/mod.rs:83-89`, `src/cli/key.rs:46-57`, `src/cli/packs.rs:55-65`, `src/config.rs:130,134-135,970,798-802,845-852,882-885,919-953,960,995-1008,1010-1014,1206-1209`, `src/consumers.rs:12,95-107`, `src/cache/keys.rs:31-37,81-99,118-181`, `src/cache/l2.rs:398-416`, `src/http/auth.rs:30,296-313`, `src/http/request_id.rs:64`, `src/riot/client.rs:184-189,529,544,572`, `src/riot/limiter/mod.rs:315-320,409-440`, `src/riot/limiter/headers.rs:31-42`, `src/fetcher.rs:53-54,929-949`, `src/archive/matches.rs:295,306,317`, `src/archive/mod.rs:216-235`, `src/archive/offload.rs:89-118`, `src/archive/objects.rs:142`, `src/jobs/offload.rs:147,204-207`, `src/jobs/scheduler.rs:40-42,160-171,750-822,830-869,1010,1125,1371-1377`, `src/jobs/maintenance.rs:36,38,220-227,231-287,310-325`, `src/jobs/ddragon.rs:212-229,241,258,287-291`, `src/jobs/ticks.rs:225-403`, `src/jobs/analytics.rs:106-115,799-884,1124-1310`, `src/archive/analytics/delta.rs:158-231`, `src/stats.rs:276-290`, `src/cli/serve.rs:370-383`, `docs/thr/THR-03-plan.md`, `src/jobs/activity.rs:40-42`, `src/routes/health.rs:21,59-145`, `src/routes/admin.rs:180-219,264-266,386-389,832-882,890-924,1012-1029,1311-1395,1506-1538,1636-1654,1864,1886-1910,1924-1941,2413-2415,2454-2493,2599-2622,2678-2686`, `src/ws/socket.rs:40`, `src/telemetry.rs:41-42,53-66`, `src/db/disk.rs:73`, `src/db/migrations/V0001__init.sql:5-13`, `ninja-monitor:deploy/config.example.toml:64-99`
**Last verified:** 2026-11-21 against commit `592dc88`
