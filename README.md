# riot-proxy

A single static binary in front of the [Riot Games API](https://developer.riotgames.com/). It keeps your Riot key off your clients and stays inside Riot's rate limits. It caches what can be cached, archives matches, tracks players, crawls the ranked ladder and serves champion analytics. All state lives in one SQLite file. There is no Redis, no Postgres and no Node.

v2 is a Rust rewrite of v1. Its HTTP API, headers, error codes and metric names are the same as v1's, so existing consumers, dashboards and alerts keep working. To move a running v1 deployment across, see [docs/CUTOVER.md](docs/CUTOVER.md).

## Install

Pick one:

- **Binary:** download it from the [latest release](https://github.com/NinjaGoldfinch/riot-proxy/releases) and check it against `sha256sums`.
  - `riot-proxy-linux-amd64` and `riot-proxy-linux-arm64` are static (musl) and run on any Linux.
  - `riot-proxy-darwin-arm64` is for local development on Apple silicon.
- **Docker:** `ghcr.io/ninjagoldfinch/riot-proxy:2`, a scratch image holding only the binary.
  ```yaml
  # docker-compose.yml
  services:
    riot-proxy:
      image: ghcr.io/ninjagoldfinch/riot-proxy:2
      restart: unless-stopped
      env_file: .env
      ports: ["8080:8080"]
      volumes: ["./data:/data"]
  ```
- **From source:** `cargo build --release`. The toolchain is pinned in `rust-toolchain.toml`. For a static Linux binary, run `just musl` (it needs `musl-tools`).

## Dev VM on Proxmox

This creates a Debian VM that runs the `:edge` image and updates itself within about 2 minutes of each push to `main`. `:edge` only moves forwards: a late workflow run for an older commit pushes only its `:sha-<short>` tag. It needs Proxmox VE 8 or later. Run these on the Proxmox host, as root:

```bash
# once: let the 'local' storage hold cloud-init snippets
#   Datacenter → Storage → local → Content → add "Snippets"

curl -fsSL https://github.com/NinjaGoldfinch/riot-proxy/archive/refs/heads/main.tar.gz | tar xz
cd riot-proxy-main/deploy/proxmox
./create-vm.sh --ssh-keys ~/.ssh/my-laptop.pub            # DHCP, next free VM id
# or: ./create-vm.sh --ssh-keys key.pub --vmid 210 --ip 192.168.68.50/22 --gw 192.168.68.1
# or: ./create-vm.sh --generate-key                        # a new login keypair just for this VM
```

`--generate-key` writes the keypair to `/root/.ssh/riot-proxy/<name>-<vmid>` on the host and prints the exact `ssh -i` commands for logging in from the host and from your own machine.

Docker is installed on first boot, which takes a few minutes. Then:

```bash
qm guest cmd <vmid> network-get-interfaces     # its address
ssh riot@<vm-ip>                               # <vm-ip> is the address above, e.g. 192.168.68.46
# with --generate-key, from the Proxmox host:
#   ssh -i /root/.ssh/riot-proxy/riot-proxy-dev-<vmid> riot@<vm-ip>
# or from your laptop, after scp-ing that file to ~/.ssh/ and chmod 600:
#   ssh -i ~/.ssh/riot-proxy-dev-<vmid> riot@<vm-ip>
nano /opt/riot-proxy/.env                      # set RIOT_API_KEY=
sudo riot-proxy-update                         # start now instead of waiting for the timer
docker compose -f /opt/riot-proxy/compose.yaml logs | grep -i "admin key"   # the bootstrap admin key, shown once
```

Open `http://<vm>:8080/dev`, `/docs` or `/dashboard`. [deploy/proxmox/README.md](deploy/proxmox/README.md) covers the options (`./create-vm.sh --help`, `--dry-run`, `--generate-key`), how to pin a version, what happens when a new image fails its healthcheck (it is rolled back), how to copy updated files into an existing VM, and how to rebuild the VM.

## First run

```bash
cp .env.example .env          # set RIOT_API_KEY
./riot-proxy serve
```

On first start the database is created and migrated under `DATA_DIR` (default `./data`). A bootstrap admin key is printed once (`bootstrap admin key (shown once): rpx_…`), so save it. Then mint a key for each consumer:

```bash
./riot-proxy key create --name my-website            # scopes: read (default), admin
./riot-proxy key list
./riot-proxy key revoke my-website
```

Consumers send their key as `Authorization: Bearer rpx_…` (WebSockets may use `?token=`):

```bash
curl -H "Authorization: Bearer $KEY" \
  http://localhost:8080/v1/riot/accounts/by-riot-id/Hide%20on%20bush/KR1
```

Account lookups need no region. The proxy picks whichever account-v1 cluster has rate-limit room (`asia`, then `americas`, then `europe`). Add a region (`…/by-riot-id/europe/…`) to pin one.

Once running, these pages are served:

- `/docs`: the OpenAPI reference for every route.
- `/dashboard`: the operational dashboard (it needs an admin key).
- `/dev`: a dev explorer that can call every endpoint and shows the raw responses (design/10). It is never served when `ENV=production`.

## Configuration

Values come from CLI flags, then the environment, then `.env`, then the built-in defaults. [`.env.example`](.env.example) documents every variable. The ones most deployments touch:

| Variable | Default | Meaning |
|---|---|---|
| `RIOT_API_KEY` | — | **Required.** Never commit it. |
| `ENV` | `development` | `production` refuses `AUTH_DISABLED` and turns `/dev` off |
| `HOST` / `PORT` | `0.0.0.0` / `8080` | Listen address |
| `DATA_DIR` | `./data` | SQLite, Data Dragon mirror, backups |
| `LOG_LEVEL` / `LOG_FORMAT` | `info` / `json` (`pretty` on a terminal) | Logging |
| `JOB_CONCURRENCY` | `8` | Background jobs run at once (also `--job-concurrency`). On a 2-vCPU host use `2` (docs/design/07 §Sizing) |
| `JOB_KIND_LIMITS` | `aggregate:analytics=1` | The most jobs of a kind running at once, as `kind=n,…`, for kinds that don't call Riot (the rate limiter paces the rest); `none` for no caps. By default analytics rebuilds run one at a time |
| `CACHE_TTL_OVERRIDES` | — | e.g. `league=120,spectator=20` (seconds) |
| `CACHE_L1_MAX_MB` | `128` | In-memory cache budget |
| `BULK_USAGE_CEILING` | `0.80` | Share of each rate-limit bucket that background work may use while someone is using the app |
| `BULK_IDLE_CEILING` / `BULK_IDLE_AFTER_S` | `0.95` / `30` | Background work's share once a region has had no interactive request for that many seconds |
| `DISK_MIN_FREE_MB` | `10240` | Bulk archiving (crawl match collection, crawl `archive:match`, timeline backfill) pauses while the data directory has less free than this, and resumes above it plus 2 GiB; `0` never pauses |
| `ARCHIVE_TIMELINES` | `true` | Archive jobs (ladder crawls, polls, backfills) also fetch match timelines: one more request per match, and large. `false` turns that off. Timelines fetched through the API are archived either way |
| `LADDER_CRAWL_S` / `LADDER_TIER_FLOOR` | `0` / `MASTER` | Scheduled ladder crawls (0 = on demand) and their depth |
| `ADMIN_IP_ALLOWLIST` | — | IPs and CIDRs allowed to reach `/v1/admin/*` |
| `TRUST_PROXY` | `false` | Take the client address from `X-Forwarded-For`. Turn on only behind a reverse proxy that sets it |
| `STATUS_ALLOW_CIDR` | `127.0.0.1/32,::1/128` | TCP peers that may read `/status` without a key (never `X-Forwarded-For`); `none` for none |
| `STATUS_POLL_PLATFORMS` / `STATUS_POLL_INTERVAL_S` | every platform but `ph2`, `th2`, `tw2` / `240` | Platforms whose `lol-status-v4` is read on a timer, at bulk priority, so `/v1/lol/status/{platform}` answers from cache and `GET /v1/lol/status` has every platform's counts; `none` turns it off, and `GET /v1/lol/status` then answers 404. `STATUS_RECORDINGS_DIR` keeps a redacted copy of a body with an incident |
| `BOOTSTRAP_ADMIN_KEY` | — | Use this admin key on first run instead of generating one |
| `DEV_UI` / `DOCS_UI` / `DASHBOARD_UI` | on (`/dev` always off in production) | The three pages |

## Operations

### HTTPS

The proxy serves plain HTTP only. It is meant for services on the same host or a private network. If callers reach it over a network you don't trust, put Caddy or nginx in front of `:8080` to terminate HTTPS, and set `TRUST_PROXY=true` so the admin allowlist sees the real client. `TLS=true`, from the removed built-in TLS, refuses to start (ADR-067).

### systemd

Use the unit in [docs/design/07](docs/design/07-deployment.md#option-c--systemd-no-containers). Upgrading is replacing the binary and restarting it. Migrations apply on boot.

### Health and metrics

| Endpoint | Purpose |
|---|---|
| `/healthz` | Process up. `riot-proxy healthcheck` calls it, which suits a scratch image with no curl |
| `/readyz` | Database writable and limiter restored |
| `/metrics` | Prometheus, with v1's metric names, so v1's Grafana dashboard and alerts import unchanged |
| `/status` | The shared ninjagoldfinch status contract, for the status bot. The admin key, or no key from loopback (`STATUS_ALLOW_CIDR`) on a request with none of `Cf-Connecting-IP`, `X-Forwarded-For`, `Forwarded` or `X-Real-IP`, so a request through the Cloudflare tunnel, or a reverse proxy that adds one of them, needs the key. A proxy that adds none (nginx without `proxy_set_header X-Forwarded-For`, HAProxy without `option forwardfor`) still reads as local: set `STATUS_ALLOW_CIDR=none`. Never calls Riot; not metered by the consumer quota |
| `/status/ratelimits` | What Riot's rate-limit headers last said: per platform or region the app windows with their counts and headroom, per method the same, and the last `Retry-After`. The admin key only, never keyless, even from loopback. Never calls Riot; not metered by the consumer quota |

`GET /status` is 200 even when `status` is `down`: a non-200 means the endpoint itself failed. `status` is the worst of `checks`. `metrics` is flat counters (since `started_at`) and gauges; [design/14](docs/design/14-status.md#metrics-sts-02) lists every key. Observed on a dev build against Riot with a placeholder key, `LADDER_PLATFORMS=oc1,kr`, `RIOT_API_KEY_EXPIRES_AT` a day away and a `file://` bucket (`metrics` cut short):

```json
{
  "schema": 1,
  "service": "riot-proxy",
  "host": "riot-proxy-dev-container",
  "version": "dev",
  "commit": "7cb71a2",
  "built_at": "2026-11-06T03:26:07Z",
  "started_at": "2026-11-06T03:32:02Z",
  "uptime_s": 2,
  "status": "down",
  "checks": [
    { "name": "riot_api", "status": "ok", "latency_ms": 373, "checked_at": "2026-11-06T03:32:03Z", "detail": "oc1: Riot answered 401; kr: Riot answered 401" },
    { "name": "riot_key", "status": "down", "latency_ms": null, "checked_at": "2026-11-06T03:32:03Z", "detail": "Riot answered 401 to status.platformData on kr; the key expires at 2026-11-07T09:00:00Z" },
    { "name": "cache", "status": "ok", "latency_ms": 1, "checked_at": "2026-11-06T03:32:02Z", "detail": "" },
    { "name": "storage", "status": "ok", "latency_ms": 1, "checked_at": "2026-11-06T03:32:02Z", "detail": "" }
  ],
  "metrics": {
    "riot_401_total": 2,
    "riot_errors_total": 2,
    "riot_requests_4xx_total": 2,
    "riot_requests_total": 2
  },
  "metrics_meta": { "riot_last_success_at": null }
}
```

`checks` holds up to four, each `ok`, `degraded` or `down` with a `detail` saying why ([design/14](docs/design/14-status.md#checks-sts-02b)):

| Check | What it watches |
|---|---|
| `riot_api` | `lol-status-v4` on each `STATUS_CHECK_PLATFORMS` entry (default `LADDER_PLATFORMS`), outside the response cache, at bulk priority. Only the first platform's failure is `down`; absent with no platforms |
| `riot_key` | the last 2xx, 401 or 403 from Riot on any call; `degraded` within 48 h of `RIOT_API_KEY_EXPIRES_AT` |
| `cache` | a read of L2 (SQLite) within 2 s |
| `storage` | a listing of the bucket within 5 s; only with `ARCHIVE_OBJECT_URL` |

They run at boot and every `STATUS_CHECK_INTERVAL_S` (30 s), and read `ok` with detail `pending` until their first result.

`metrics` also carries `riot_retry_after_s`, how long Riot still has a scope throttled after a 429 (0 when none, present from boot), and `riot_app_limit_remaining_pct_<scope>`, the least headroom across that platform's or region's app windows, for each one Riot has sent app rate-limit headers on since the start. `GET /status/ratelimits` has the windows behind them, in memory only, so a restart starts it empty ([design/14](docs/design/14-status.md#rate-limit-table-sts-03), ADR-207):

```bash
curl -H "Authorization: Bearer $ADMIN_KEY" http://127.0.0.1:8080/status/ratelimits
```

<!-- TODO (owner): paste a /status/ratelimits body captured from a real run with a dev key here, as the /status sample above was. Not the design's example: that one is illustrative, not observed. -->
> **TODO (owner):** an example `/status/ratelimits` response, to be captured from a real run against Riot with a development key. The fields are in [design/14](docs/design/14-status.md#rate-limit-table-sts-03) and the OpenAPI document (`RateLimitReport`).

#### Outbound events

With `EVENTS_URL` set, each state change is POSTed there as one JSON event in the shared contract, from a background worker, so nothing waits on it ([design/14](docs/design/14-status.md#outbound-events-sts-04), ADR-223). Transitions only: a key that stays rejected sends one event, not one a round.

```json
{ "schema": 1, "service": "riot-proxy", "host": "ngf-prod-syd1", "event": "riot_key_rejected", "severity": "critical", "at": "2026-11-05T01:00:00Z", "detail": { "status": 403, "method": "summoner.byPuuid", "scope": "oc1" } }
```

| Event | Severity | Sent when | `detail` |
|---|---|---|---|
| `riot_key_rejected` | critical | Riot answers 401 or 403 and the key was not already rejected (once at boot with a bad key) | `status`, `method`, `scope` |
| `riot_rate_limited` / `riot_rate_limit_cleared` | warning / info | a scope is frozen more than 10 s after a 429 / nothing is frozen any more | `retry_after_s` / none |
| `riot_upstream_down` / `riot_upstream_recovered` | critical / info | `riot_api` has been `down` three check rounds in a row / it no longer is | the check's `detail` / none |
| `cache_unavailable` / `cache_recovered` | critical / info | the `cache` check goes `down` / it no longer is | the check's `detail` / none |

Any 2xx is delivered; anything else is retried after 1, 2, 4 and 8 s, then dropped with a warning in the log. At most 64 events wait; more are dropped with a warning. Nothing is kept across a restart, so a key still rejected after one is reported again. The URL often holds a webhook's token: it reads `[REDACTED]` in `/v1/admin/info` and the log names its host only. The POST never carries the Riot key. No Discord or other formatting: point it at whatever turns the event into a message.

Logs are JSON on stdout. Every request carries a `request_id`, echoed as `X-Request-Id`.

### Backups

A daily maintenance job writes a consistent snapshot to `$DATA_DIR/backups/` and keeps 14. You can also run one by hand:

```bash
./riot-proxy backup /path/to/out.db   # safe while serving
```

To restore, stop the service, put the file back as `$DATA_DIR/riot-proxy.db`, and start it.

### Migrating from v1

Import v1's archive and players from its Postgres dump:

```bash
./riot-proxy migrate-v1 --from v1.dump
```

Consumer keys do not migrate; mint new ones. The full sequence is in [docs/CUTOVER.md](docs/CUTOVER.md).

## Documentation

The full documentation set is under [docs/](docs/README.md): architecture, the API contract and reference, data and caching, developer workflows, deployment on the production VPS, operations runbooks and reference material. The design it describes lives in [docs/design/](docs/design/) and the decision record in [docs/DECISIONS.md](docs/DECISIONS.md).

## Development

```bash
just dev          # serve with .env
just test         # cargo test
just lint         # fmt + clippy
just acceptance   # v1's black-box suite against a mock Riot
```

- The design lives in [docs/design/](docs/design/).
- Decisions are in [docs/DECISIONS.md](docs/DECISIONS.md).
- The plan is in [docs/IMPLEMENTATION.md](docs/IMPLEMENTATION.md).

riot-proxy isn't endorsed by Riot Games and doesn't reflect the views or opinions of Riot Games or anyone officially involved in producing or managing Riot Games properties.
