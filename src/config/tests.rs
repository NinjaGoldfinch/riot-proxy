use super::*;

const KEY: &str = "RGAPI-test-key-not-real";

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn env(list: &[(&str, &str)]) -> Sources {
    let mut all = vec![("RIOT_API_KEY", KEY)];
    all.extend_from_slice(list);
    Sources {
        env: pairs(&all),
        ..Sources::default()
    }
}

fn load(sources: Sources) -> Config {
    Config::from_sources(sources).expect("config should load")
}

fn errors(sources: Sources) -> Vec<String> {
    match Config::from_sources(sources) {
        Err(ConfigError::Invalid(errors)) => errors,
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn defaults_match_v1_and_design_07() {
    let c = load(env(&[]));
    assert_eq!(c.env, Environment::Development);
    assert_eq!(c.host, "0.0.0.0");
    assert_eq!(c.port, 8080);
    assert_eq!(c.log_level, "info");
    assert_eq!(c.log_format, LogFormat::Json);
    assert_eq!(c.data_dir, PathBuf::from("./data"));
    assert_eq!(
        c.database,
        Database::Sqlite(PathBuf::from("./data/riot-proxy.db"))
    );
    assert_eq!(c.ddragon_dir, PathBuf::from("./data/ddragon"));
    assert_eq!(c.role, Role::All);
    assert_eq!(c.job_concurrency, 8);
    assert_eq!(
        c.job_kind_limits,
        BTreeMap::from([
            ("aggregate:analytics".to_string(), 1),
            ("archive:offload".to_string(), 1)
        ])
    );
    assert_eq!(c.job_yield_budget_ms, 1000);
    assert_eq!(c.riot_user_agent, DEFAULT_USER_AGENT);
    assert_eq!(c.cache_l1_max_mb, 128);
    assert_eq!(c.neg_ttl_seconds, 30);
    assert_eq!(c.neg_ttl_account_seconds, 300);
    assert_eq!(c.client_wait_budget_ms, 2000);
    assert_eq!(c.bulk_usage_ceiling, 0.8);
    assert!(c.stale_while_revalidate);
    assert_eq!(c.metrics_interval_s, 5);
    assert_eq!(c.metrics_history_interval_s, 60);
    assert_eq!(c.archive_stats_interval_s, 3600);
    assert_eq!(c.track_poll_live_s, 60);
    assert_eq!(c.track_poll_rank_s, 600);
    assert_eq!(c.track_poll_match_s, 300);
    assert_eq!(c.ddragon_sync_s, 3600);
    assert!(
        c.archive_timelines,
        "archive jobs fetch timelines unless told not to (ADR-098)"
    );
    assert_eq!(
        c.timeline_backfill_patches, 0,
        "the timeline backfill is off until the owner sets it (TL-02)"
    );
    assert_eq!(c.backup_keep, 14, "ADR-057's fourteen daily backups (DSK-02)");
    assert_eq!(
        c.lookup_backfill_limit,
        u32::MAX,
        "no cap: a walk ends where the history does (ADR-081)"
    );
    assert_eq!(c.track_catchup_limit, 500);
    assert_eq!(c.ladder_crawl_s, 0);
    assert_eq!(c.ladder_queues, vec!["RANKED_SOLO_5x5"]);
    assert!(
        c.ladder_platforms.is_empty(),
        "no default platform to crawl (ADR-065)"
    );
    assert_eq!(c.ladder_tier_floor, "MASTER");
    assert_eq!(c.ladder_backfill_limit, 100);
    assert_eq!(c.ladder_collect_overlap_s, 7_200);
    assert_eq!(c.rank_lookup_limit, 50_000);
    assert_eq!(c.rank_lookup_recheck_s, 604_800, "seven days (ADR-111)");
    assert_eq!(c.tier_late_stamp_days, 14);
    assert_eq!(c.facts_reextract_batch, 500);
    assert_eq!(c.aggregate_patch_limit, 4);
    assert_eq!(c.aggregate_interval_s, 0);
    assert_eq!(c.aggregate_delta_s, 60);
    assert_eq!(c.aggregate_delta_target_ms, 100);
    assert_eq!(c.aggregate_delta_batch, 500);
    assert_eq!(c.ddragon_locale, "en_US");
    assert!(c.admin_ip_allowlist.is_empty());
    assert!(c.bootstrap_admin_key.is_none());
    assert!(!c.auth_disabled);
    assert!(!c.trust_proxy);
    assert!(c.dev_ui);
    assert!(c.docs_ui);
    assert!(c.dashboard_ui);
}

#[test]
fn precedence_is_flag_over_env_over_dotenv() {
    let dotenv = pairs(&[("PORT", "1001"), ("HOST", "dotenv-host"), ("LOG_LEVEL", "debug")]);
    let env_vars = pairs(&[("RIOT_API_KEY", KEY), ("PORT", "1002"), ("HOST", "env-host")]);
    let args = ConfigArgs {
        port: Some(1003),
        ..ConfigArgs::default()
    };

    let c = load(Sources {
        dotenv: dotenv.clone(),
        env: env_vars.clone(),
        args,
        stdout_is_tty: false,
    });
    assert_eq!(c.port, 1003, "flag beats env and .env");
    assert_eq!(c.host, "env-host", "env beats .env");
    assert_eq!(c.log_level, "debug", ".env beats default");

    let c = load(Sources {
        dotenv: dotenv.clone(),
        env: env_vars,
        ..Sources::default()
    });
    assert_eq!(c.port, 1002);

    let c = load(Sources {
        dotenv,
        env: pairs(&[("RIOT_API_KEY", KEY)]),
        ..Sources::default()
    });
    assert_eq!(c.port, 1001);
}

#[test]
fn every_flag_overrides_its_variable() {
    let args = ConfigArgs {
        host: Some("127.0.0.1".into()),
        port: Some(9000),
        data_dir: Some("/srv/rp".into()),
        database_url: Some("sqlite:///srv/other.db".into()),
        environment: Some("test".into()),
        role: Some("all".into()),
        log_level: Some("warn".into()),
        log_format: Some("pretty".into()),
        job_concurrency: Some(2),
        analytics_cache_entries: Some(3),
    };
    let c = load(Sources {
        args,
        ..env(&[("ENV", "production"), ("JOB_CONCURRENCY", "8")])
    });
    assert_eq!(c.job_concurrency, 2);
    assert_eq!(c.analytics_cache_entries, 3);
    assert_eq!(c.host, "127.0.0.1");
    assert_eq!(c.port, 9000);
    assert_eq!(c.data_dir, PathBuf::from("/srv/rp"));
    assert_eq!(c.database, Database::Sqlite(PathBuf::from("/srv/other.db")));
    assert_eq!(c.env, Environment::Test);
    assert_eq!(c.log_level, "warn");
    assert_eq!(c.log_format, LogFormat::Pretty);
}

#[test]
fn production_refuses_auth_disabled() {
    let errs = errors(env(&[("ENV", "production"), ("AUTH_DISABLED", "true")]));
    assert_eq!(errs, vec!["AUTH_DISABLED cannot be enabled when ENV=production"]);

    let message = Config::from_sources(env(&[("ENV", "production"), ("AUTH_DISABLED", "true")]))
        .expect_err("must refuse")
        .to_string();
    assert!(
        message.starts_with("Invalid environment configuration:"),
        "{message}"
    );

    // Allowed outside production.
    assert!(load(env(&[("AUTH_DISABLED", "true")])).auth_disabled);
    assert!(load(env(&[("TRUST_PROXY", "true")])).trust_proxy);
}

#[test]
fn production_refusal_also_applies_via_the_flag() {
    let args = ConfigArgs {
        environment: Some("production".into()),
        ..ConfigArgs::default()
    };
    let errs = errors(Sources {
        args,
        ..env(&[("AUTH_DISABLED", "1")])
    });
    assert_eq!(errs.len(), 1);
}

#[test]
fn legacy_node_env_is_honoured_when_env_is_unset() {
    let errs = errors(env(&[("NODE_ENV", "production"), ("AUTH_DISABLED", "true")]));
    assert_eq!(errs, vec!["AUTH_DISABLED cannot be enabled when ENV=production"]);

    // ENV wins when both are present.
    assert_eq!(
        load(env(&[("NODE_ENV", "production"), ("ENV", "test")])).env,
        Environment::Test
    );
}

#[test]
fn dev_ui_is_never_on_in_production() {
    let prod = load(env(&[("ENV", "production")]));
    assert!(!prod.dev_ui);
    assert!(!prod.dev_ui_ignored, "unset is not a request");
    // ADR-071: an explicit DEV_UI=true no longer wins in production.
    let forced = load(env(&[("ENV", "production"), ("DEV_UI", "true")]));
    assert!(!forced.dev_ui);
    assert!(forced.dev_ui_ignored);
    assert!(!load(env(&[("DEV_UI", "false")])).dev_ui);
    assert!(load(env(&[("ENV", "test")])).dev_ui);
    assert!(!load(env(&[("DEV_UI", "true")])).dev_ui_ignored);
}

#[test]
fn missing_or_short_riot_key_is_rejected() {
    let errs = errors(Sources::default());
    assert_eq!(errs, vec!["RIOT_API_KEY: is required"]);

    let errs = errors(Sources {
        env: pairs(&[("RIOT_API_KEY", "short")]),
        ..Sources::default()
    });
    assert_eq!(errs, vec!["RIOT_API_KEY: must be at least 8 characters"]);
}

#[test]
fn numeric_looking_strings_stay_strings() {
    let c = load(Sources {
        env: pairs(&[("RIOT_API_KEY", "12345678"), ("HOST", "1")]),
        ..Sources::default()
    });
    assert_eq!(c.riot_api_key.expose(), "12345678");
    assert_eq!(c.host, "1");
}

#[test]
fn coerces_numbers_and_booleans() {
    let c = load(env(&[
        ("PORT", "9090"),
        ("STALE_WHILE_REVALIDATE", "false"),
        ("BULK_USAGE_CEILING", "0.5"),
        ("ARCHIVE_TIMELINES", "0"),
        ("DOCS_UI", "FALSE"),
    ]));
    assert_eq!(c.port, 9090);
    assert!(!c.stale_while_revalidate);
    assert_eq!(c.bulk_usage_ceiling, 0.5);
    assert!(!c.archive_timelines);
    assert!(!c.docs_ui);
}

#[test]
fn empty_values_fall_back_to_defaults() {
    let c = load(Sources {
        dotenv: pairs(&[("PORT", "7000")]),
        env: pairs(&[("RIOT_API_KEY", KEY), ("PORT", ""), ("HOST", "")]),
        ..Sources::default()
    });
    // An empty env value is absent, so the .env value underneath it applies.
    assert_eq!(c.port, 7000);
    assert_eq!(c.host, "0.0.0.0");
}

#[test]
fn every_invalid_value_is_reported_at_once() {
    let errs = errors(env(&[
        ("PORT", "0"),
        ("BULK_USAGE_CEILING", "2"),
        ("METRICS_INTERVAL_S", "abc"),
        ("TRACK_POLL_LIVE_S", "5"),
        ("STALE_WHILE_REVALIDATE", "maybe"),
        ("ENV", "staging"),
        ("LOG_FORMAT", "xml"),
        ("ROLE", "boss"),
        ("LOOKUP_BACKFILL_LIMIT", "4294967296"),
        ("BULK_USAGE_CEILING_TYPO", "nothing"),
    ]));
    let names: Vec<&str> = errs
        .iter()
        .map(|e| e.split(':').next().unwrap_or_default())
        .collect();
    assert_eq!(
        names,
        vec![
            "ENV",
            "ROLE",
            "LOG_FORMAT",
            "PORT",
            "BULK_USAGE_CEILING",
            "STALE_WHILE_REVALIDATE",
            "METRICS_INTERVAL_S",
            "TRACK_POLL_LIVE_S",
            "LOOKUP_BACKFILL_LIMIT",
        ],
        "{errs:#?}"
    );
}

#[test]
fn database_url_and_role_rules() {
    let c = load(env(&[("DATA_DIR", "/var/lib/rp")]));
    assert_eq!(
        c.database,
        Database::Sqlite(PathBuf::from("/var/lib/rp/riot-proxy.db"))
    );
    assert_eq!(c.ddragon_dir, PathBuf::from("/var/lib/rp/ddragon"));

    let c = load(env(&[("DDRAGON_DIR", "/mnt/dd")]));
    assert_eq!(c.ddragon_dir, PathBuf::from("/mnt/dd"));

    let errs = errors(env(&[("DATABASE_URL", "postgres://u:p@h/db")]));
    assert!(errs[0].starts_with("DATABASE_URL: postgres:// needs"), "{errs:?}");

    let errs = errors(env(&[("DATABASE_URL", "mysql://x")]));
    assert!(errs[0].starts_with("DATABASE_URL: must start with"), "{errs:?}");

    let errs = errors(env(&[("ROLE", "worker")]));
    assert!(errs[0].starts_with("ROLE: api and worker need"), "{errs:?}");
}

#[test]
fn log_format_defaults_to_pretty_on_a_tty() {
    assert_eq!(
        load(Sources {
            stdout_is_tty: true,
            ..env(&[])
        })
        .log_format,
        LogFormat::Pretty
    );
    let c = load(Sources {
        stdout_is_tty: true,
        ..env(&[("LOG_FORMAT", "json")])
    });
    assert_eq!(c.log_format, LogFormat::Json);
}

#[test]
fn lists_are_split_and_trimmed() {
    let c = load(env(&[
        ("ADMIN_IP_ALLOWLIST", " 127.0.0.1 , ::1,,10.0.0.0/8 "),
        ("LADDER_PLATFORMS", "EUW1, na1"),
        ("LADDER_QUEUES", "RANKED_SOLO_5x5,RANKED_FLEX_SR"),
        ("LADDER_TIER_floor", "ignored: wrong case"),
        ("LADDER_TIER_FLOOR", "diamond"),
    ]));
    assert_eq!(c.admin_ip_allowlist, vec!["127.0.0.1", "::1", "10.0.0.0/8"]);
    assert_eq!(c.ladder_platforms, vec![Platform::Euw1, Platform::Na1]);
    assert_eq!(c.ladder_queues, vec!["RANKED_SOLO_5x5", "RANKED_FLEX_SR"]);
    assert_eq!(c.ladder_tier_floor, "DIAMOND");

    // me1 is a platform (ME-02, ADR-216), for the crawl and the status probe.
    let c = load(env(&[
        ("LADDER_PLATFORMS", "me1"),
        ("STATUS_CHECK_PLATFORMS", "ME1,euw1"),
    ]));
    assert_eq!(c.ladder_platforms, vec![Platform::Me1]);
    assert_eq!(c.status_check_platforms, vec![Platform::Me1, Platform::Euw1]);

    // A v1 `.env` may still carry DEFAULT_PLATFORM: it is ignored, not a default.
    let c = load(env(&[("DEFAULT_PLATFORM", "kr")]));
    assert!(
        c.ladder_platforms.is_empty(),
        "empty LADDER_PLATFORMS schedules no crawl"
    );
}

#[test]
fn secrets_never_appear_in_debug_output() {
    let c = load(env(&[("BOOTSTRAP_ADMIN_KEY", "rpx_bootstrapsecret")]));
    let debug = format!("{c:?}");
    assert!(!debug.contains(KEY), "{debug}");
    assert!(!debug.contains("rpx_bootstrapsecret"), "{debug}");
    assert!(debug.contains("[REDACTED]"));
    assert_eq!(c.riot_api_key.expose(), KEY);
}

#[test]
fn load_with_reads_dotenv_file_and_creates_data_dir() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data_dir = tmp.path().join("nested/data");
    let dotenv = tmp.path().join(".env");
    std::fs::write(
        &dotenv,
        format!(
            "# comment\nRIOT_API_KEY={KEY}\nPORT=7777\nHOST=from-dotenv\nDATA_DIR={}\n",
            data_dir.display()
        ),
    )
    .expect("write .env");

    let env_vars = pairs(&[("HOST", "from-env"), ("PATH", "/usr/bin")]);
    let args = ConfigArgs {
        port: Some(7778),
        ..ConfigArgs::default()
    };
    assert!(!data_dir.exists());

    let c = Config::load_with(Some(&dotenv), env_vars, args).expect("load");
    assert_eq!(c.port, 7778);
    assert_eq!(c.host, "from-env");
    assert!(data_dir.is_dir(), "DATA_DIR is created when missing");

    // Idempotent on an existing directory; a missing .env file is fine.
    let c = Config::load_with(
        Some(&tmp.path().join("absent.env")),
        pairs(&[
            ("RIOT_API_KEY", KEY),
            ("DATA_DIR", &data_dir.display().to_string()),
        ]),
        ConfigArgs::default(),
    )
    .expect("load");
    assert_eq!(c.port, 8080);
}

#[test]
fn malformed_dotenv_is_an_error() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dotenv = tmp.path().join(".env");
    std::fs::write(&dotenv, "NOT A VALID LINE\n").expect("write .env");
    let err = Config::load_with(Some(&dotenv), pairs(&[]), ConfigArgs::default()).expect_err("must fail");
    assert!(matches!(err, ConfigError::DotEnv { line: 1, .. }), "{err:?}");
}

#[test]
fn env_example_documents_every_variable() {
    let example = include_str!("../../.env.example");
    let documented: Vec<&str> = example
        .lines()
        .map(|l| l.trim_start_matches('#').trim_start())
        .filter_map(|l| l.split_once('=').map(|(k, _)| k))
        .filter(|k| {
            !k.is_empty()
                && k.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        })
        .collect();
    for var in VARS {
        assert!(documented.contains(var), "{var} missing from .env.example");
    }
    for var in &documented {
        assert!(VARS.contains(var), "{var} in .env.example but not read by config");
    }
}

#[test]
fn unknown_platforms_are_refused_at_boot() {
    let errs = errors(env(&[("LADDER_PLATFORMS", "na1,xx")]));
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(
        errs[0].starts_with("LADDER_PLATFORMS: Unknown platform 'xx'"),
        "{errs:?}"
    );
}

/// v1's own `.env.example` must load unchanged (design/07: ".env files can be
/// ported mechanically"). It has unquoted values with spaces and parentheses.
#[test]
fn dotenv_parses_v1_style_values() {
    let text = "\
# comment
RIOT_API_KEY=RGAPI-redacted-placeholder
RIOT_USER_AGENT=riot-proxy/1.0 (+https://api.yourdomain.dev)
export PORT=8080
QUOTED=\"a # not a comment\"
SINGLE='x\\ny'
DOUBLE=\"x\\ny\"
INLINE=value # trailing comment
EMPTY=
  SPACED  =  padded value  
";
    let got: std::collections::BTreeMap<String, String> = parse_dotenv(text).unwrap().into_iter().collect();
    assert_eq!(
        got["RIOT_USER_AGENT"],
        "riot-proxy/1.0 (+https://api.yourdomain.dev)"
    );
    assert_eq!(got["PORT"], "8080");
    assert_eq!(got["QUOTED"], "a # not a comment");
    assert_eq!(got["SINGLE"], "x\\ny");
    assert_eq!(got["DOUBLE"], "x\ny");
    assert_eq!(got["INLINE"], "value");
    assert_eq!(got["EMPTY"], "");
    assert_eq!(got["SPACED"], "padded value");
}

#[test]
fn v1_env_example_loads_verbatim() {
    let text = include_str!("../../tests/fixtures/v1.env.example");
    let pairs = parse_dotenv(text).expect("v1 .env.example parses");

    // The one deliberate incompatibility: v1 points DATABASE_URL at Postgres,
    // which v2 refuses without the postgres feature (design/07). Loudly.
    let errs = errors(Sources {
        dotenv: pairs.clone(),
        ..Sources::default()
    });
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].starts_with("DATABASE_URL: postgres://"), "{errs:?}");

    // Everything else in it is accepted as-is.
    let without_db: Vec<_> = pairs.into_iter().filter(|(k, _)| k != "DATABASE_URL").collect();
    let c = Config::from_sources(Sources {
        dotenv: without_db,
        ..Sources::default()
    })
    .expect("validates");
    assert_eq!(c.riot_user_agent, "riot-proxy/1.0 (+https://api.yourdomain.dev)");
    assert_eq!(c.bulk_usage_ceiling, 0.8);
    assert_eq!(c.admin_ip_allowlist, vec!["127.0.0.1", "::1"]);
}

#[test]
fn dotenv_errors_name_the_line() {
    assert_eq!(parse_dotenv("A=1\nB=\"open\n").unwrap_err().0, 2);
    assert_eq!(parse_dotenv("A=1\n\nbad name=1\n").unwrap_err().0, 3);
    assert_eq!(parse_dotenv("A='x' y\n").unwrap_err().0, 1);
}

#[test]
fn unknown_ladders_and_tiers_are_refused_at_boot() {
    // v1 refused both at boot: a typo must stop the process, not one job.
    let errs = errors(env(&[
        ("LADDER_QUEUES", "RANKED_SOLO_5x5,ranked_flex_sr"),
        ("LADDER_TIER_FLOOR", "masters"),
    ]));
    assert_eq!(
        errs,
        [
            "LADDER_QUEUES: 'ranked_flex_sr' is not one of RANKED_SOLO_5x5, RANKED_FLEX_SR",
            "LADDER_TIER_FLOOR: 'masters' is not one of IRON, BRONZE, SILVER, GOLD, PLATINUM, \
             EMERALD, DIAMOND, MASTER, GRANDMASTER, CHALLENGER",
        ]
    );
    // A floor is trimmed and upper-cased, as v1's was.
    let c = load(env(&[
        ("LADDER_TIER_FLOOR", " emerald "),
        ("LADDER_QUEUES", "RANKED_FLEX_SR"),
    ]));
    assert_eq!(
        (c.ladder_tier_floor.as_str(), c.ladder_queues),
        ("EMERALD", vec!["RANKED_FLEX_SR".to_string()])
    );
}

#[test]
fn mock_upstreams_are_testing_only() {
    let c = load(env(&[
        ("RIOT_BASE_URL", "http://127.0.0.1:9"),
        ("DDRAGON_BASE_URL", "http://127.0.0.1:9"),
    ]));
    assert_eq!(c.riot_base_url.as_deref(), Some("http://127.0.0.1:9"));
    assert_eq!(c.ddragon_base_url.as_deref(), Some("http://127.0.0.1:9"));
    assert_eq!(load(env(&[])).riot_base_url, None);
    let errs = errors(env(&[
        ("ENV", "production"),
        ("RIOT_BASE_URL", "http://x"),
        ("DDRAGON_BASE_URL", "http://x"),
    ]));
    assert!(
        errs.contains(&"RIOT_BASE_URL cannot be set when ENV=production".to_string()),
        "{errs:?}"
    );
    assert!(
        errs.contains(&"DDRAGON_BASE_URL cannot be set when ENV=production".to_string()),
        "{errs:?}"
    );
}

#[test]
fn tls_true_is_refused_now_that_built_in_tls_is_gone() {
    // ADR-067: a leftover `TLS=true` must not quietly serve plain HTTP.
    for on in ["true", "1"] {
        let errs = errors(env(&[("TLS", on)]));
        assert_eq!(
            errs,
            vec!["TLS: built-in TLS was removed; terminate HTTPS in a reverse proxy".to_string()],
            "{on}"
        );
    }
    // Off, or the old companions on their own, still boot (and are ignored).
    load(env(&[
        ("TLS", "false"),
        ("TLS_DOMAIN", "api.example.test"),
        ("ACME_EMAIL", "ops@example.test"),
        ("TLS_PORT", "443"),
    ]));
}

#[test]
fn disk_min_free_defaults_and_bounds() {
    assert_eq!(load(env(&[])).disk_min_free_mb, 10_240);
    assert_eq!(load(env(&[("DISK_MIN_FREE_MB", "0")])).disk_min_free_mb, 0);
    assert_eq!(
        load(env(&[("DISK_MIN_FREE_MB", "1048576")])).disk_min_free_mb,
        1_048_576
    );
    for bad in ["1048577", "-1"] {
        let errs = errors(env(&[("DISK_MIN_FREE_MB", bad)]));
        assert!(
            errs.iter().any(|e| e.starts_with("DISK_MIN_FREE_MB:")),
            "{bad}: {errs:?}"
        );
    }
}

#[test]
fn idle_bulk_ceiling_defaults_and_bounds() {
    let c = load(env(&[]));
    assert_eq!(c.bulk_idle_ceiling, 0.95);
    assert_eq!(c.bulk_idle_after_s, 30);

    let c = load(env(&[("BULK_IDLE_CEILING", "0.9"), ("BULK_IDLE_AFTER_S", "60")]));
    assert_eq!(c.bulk_idle_ceiling, 0.9);
    assert_eq!(c.bulk_idle_after_s, 60);

    // Unset, it never sits below a raised usage ceiling.
    let c = load(env(&[("BULK_USAGE_CEILING", "0.97")]));
    assert_eq!(c.bulk_idle_ceiling, 0.97);

    for (value, usage) in [("1.0", "0.8"), ("1", "0.8"), ("0.7", "0.8"), ("1.5", "0.8")] {
        let errs = errors(env(&[
            ("BULK_IDLE_CEILING", value),
            ("BULK_USAGE_CEILING", usage),
        ]));
        assert!(
            errs.iter().any(|e| e.starts_with("BULK_IDLE_CEILING:")),
            "{value}: {errs:#?}"
        );
    }
}

#[test]
fn job_kind_limits_cap_kinds_that_never_call_riot() {
    let c = load(env(&[(
        "JOB_KIND_LIMITS",
        " aggregate:analytics = 2 , names:backfill=1",
    )]));
    assert_eq!(
        c.job_kind_limits,
        BTreeMap::from([
            ("aggregate:analytics".to_string(), 2),
            ("names:backfill".to_string(), 1),
        ])
    );
    assert!(
        load(env(&[("JOB_KIND_LIMITS", "none")]))
            .job_kind_limits
            .is_empty()
    );

    let errs = errors(env(&[(
        "JOB_KIND_LIMITS",
        "aggregate:analytics,nope=1,archive:match=2,names:backfill=0,builds:extract=x",
    )]));
    assert_eq!(
        errs,
        vec![
            "JOB_KIND_LIMITS: 'aggregate:analytics' is not kind=n",
            "JOB_KIND_LIMITS: 'nope' is not a job kind",
            "JOB_KIND_LIMITS: 'archive:match' calls Riot; the rate limiter paces it",
            "JOB_KIND_LIMITS: '0' for names:backfill is not a whole number of at least 1",
            "JOB_KIND_LIMITS: 'x' for builds:extract is not a whole number of at least 1",
        ]
    );
}

/// DSK-02: `BACKUP_KEEP` is 0 (no on-box backup) to 365.
#[test]
fn backup_keep_is_zero_to_a_year() {
    assert_eq!(load(env(&[("BACKUP_KEEP", "0")])).backup_keep, 0);
    assert_eq!(load(env(&[("BACKUP_KEEP", "365")])).backup_keep, 365);
    assert_eq!(
        errors(env(&[("BACKUP_KEEP", "366")])),
        ["BACKUP_KEEP: '366' is outside 0..=365"]
    );
    assert_eq!(
        errors(env(&[("BACKUP_KEEP", "many")])),
        ["BACKUP_KEEP: 'many' is not a whole number"]
    );
}

/// DSK-08: `WAL_SIZE_LIMIT_MB` is 256 by default, 0 (no limit) to 65536.
#[test]
fn wal_size_limit_defaults_to_256_mib_and_zero_is_no_limit() {
    let c = load(env(&[]));
    assert_eq!(c.wal_size_limit_mb, 256);
    assert_eq!(c.wal_size_limit_bytes(), Some(268_435_456));
    let c = load(env(&[("WAL_SIZE_LIMIT_MB", "0")]));
    assert_eq!(c.wal_size_limit_bytes(), None);
    let c = load(env(&[("WAL_SIZE_LIMIT_MB", "65536")]));
    assert_eq!(c.wal_size_limit_bytes(), Some(65_536 * 1_048_576));
    assert_eq!(
        errors(env(&[("WAL_SIZE_LIMIT_MB", "65537")])),
        ["WAL_SIZE_LIMIT_MB: '65537' is outside 0..=65536"]
    );
    assert_eq!(
        errors(env(&[("WAL_SIZE_LIMIT_MB", "big")])),
        ["WAL_SIZE_LIMIT_MB: 'big' is not a whole number"]
    );
}

/// ADM-03: `GET /v1/admin/info` shows every variable but the Riot key, secrets masked.
#[test]
fn redacted_lists_every_variable_but_the_riot_key_and_masks_secrets() {
    let c = load(env(&[
        ("BOOTSTRAP_ADMIN_KEY", "rpx_bootstrap_secret_value"),
        ("LADDER_PLATFORMS", "kr,euw1"),
        ("JOB_KIND_LIMITS", "aggregate:analytics=2"),
        ("ENV", "test"),
    ]));
    let r = c.redacted();
    let mut expected: Vec<&str> = VARS.iter().copied().filter(|v| *v != "RIOT_API_KEY").collect();
    expected.sort_unstable();
    assert_eq!(r.keys().copied().collect::<Vec<_>>(), expected);
    assert_eq!(r["BOOTSTRAP_ADMIN_KEY"].as_deref(), Some(REDACTED));
    let all = format!("{r:?}");
    assert!(!all.contains(KEY) && !all.contains("rpx_bootstrap"), "{all}");
    assert_eq!(r["LADDER_PLATFORMS"].as_deref(), Some("kr,euw1"));
    assert_eq!(r["JOB_KIND_LIMITS"].as_deref(), Some("aggregate:analytics=2"));
    assert_eq!(r["ENV"].as_deref(), Some("test"));
    assert_eq!(
        r["DATABASE_URL"].as_deref(),
        Some("sqlite://./data/riot-proxy.db")
    );
    assert_eq!(r["RIOT_BASE_URL"], None);

    let c = load(env(&[("JOB_KIND_LIMITS", "none")]));
    assert_eq!(c.redacted()["JOB_KIND_LIMITS"].as_deref(), Some("none"));
    assert_eq!(c.redacted()["BOOTSTRAP_ADMIN_KEY"], None);
}

/// ADM-07: exact origins only; `*`, paths and other schemes are refused.
#[test]
fn admin_cors_origins_are_exact_origins() {
    assert!(load(env(&[])).admin_cors_origins.is_empty(), "off by default");
    let c = load(env(&[(
        "ADMIN_CORS_ORIGINS",
        "https://admin.example.com, http://localhost:5173",
    )]));
    assert_eq!(
        c.admin_cors_origins,
        ["https://admin.example.com", "http://localhost:5173"]
    );
    for bad in [
        "*",
        "https://admin.example.com/",
        "https://a.example/x",
        "ftp://a.example",
        "admin.example.com",
        "https://",
    ] {
        let errs = errors(env(&[("ADMIN_CORS_ORIGINS", bad)]));
        assert!(
            errs.iter().any(|e| e.starts_with("ADMIN_CORS_ORIGINS")),
            "{bad}: {errs:?}"
        );
    }
    assert!(errors(env(&[("ADMIN_CORS_ORIGINS", "*")]))[0].contains("refused"));
}

const ONIDEL: &str = "https://s3.ap-southeast-2.onidel.cloud";

/// OBJ-01: the object store is off by default.
#[test]
fn archive_object_defaults_to_off() {
    let c = load(env(&[]));
    assert_eq!(c.archive_object_url, None);
    assert_eq!(c.archive_object_endpoint, None);
    assert_eq!(c.archive_object_region, "auto");
    assert!(c.archive_object_access_key.is_none() && c.archive_object_secret_key.is_none());
    assert_eq!(c.archive_object_concurrency, 16);
}

/// OBJ-01: `s3://<bucket>` with an endpoint, or `file:///<dir>`.
#[test]
fn archive_object_url_forms() {
    let c = load(env(&[
        ("ARCHIVE_OBJECT_URL", "s3://riot-proxy-archive"),
        (
            "ARCHIVE_OBJECT_ENDPOINT",
            "https://s3.ap-southeast-2.onidel.cloud/",
        ),
        ("ARCHIVE_OBJECT_REGION", "ap-southeast-2"),
        ("ARCHIVE_OBJECT_CONCURRENCY", "32"),
    ]));
    assert_eq!(
        c.archive_object_url,
        Some(ObjectUrl::S3 {
            bucket: "riot-proxy-archive".into()
        })
    );
    assert_eq!(
        c.archive_object_endpoint.as_deref(),
        Some(ONIDEL),
        "trailing / dropped"
    );
    assert_eq!(c.archive_object_region, "ap-southeast-2");
    assert_eq!(c.archive_object_concurrency, 32);

    let c = load(env(&[("ARCHIVE_OBJECT_URL", "file:///tmp/objects")]));
    assert_eq!(
        c.archive_object_url,
        Some(ObjectUrl::File(PathBuf::from("/tmp/objects")))
    );
    assert_eq!(
        c.archive_object_url.map(|u| u.to_string()).as_deref(),
        Some("file:///tmp/objects")
    );

    // Plain HTTP outside production: a local MinIO, say.
    let c = load(env(&[
        ("ARCHIVE_OBJECT_URL", "s3://bucket"),
        ("ARCHIVE_OBJECT_ENDPOINT", "http://localhost:9000"),
    ]));
    assert_eq!(
        c.archive_object_endpoint.as_deref(),
        Some("http://localhost:9000")
    );
}

#[test]
fn archive_object_bad_values_are_reported() {
    for (url, endpoint, expect) in [
        ("https://bucket", ONIDEL, "must start with s3:// or file://"),
        ("s3://Riot_Archive", ONIDEL, "valid bucket name"),
        ("s3://ab", ONIDEL, "valid bucket name"),
        ("s3://bucket/prefix", ONIDEL, "no path"),
        ("s3://-bucket", ONIDEL, "valid bucket name"),
        ("file://relative/dir", ONIDEL, "absolute path"),
        ("s3://bucket", "s3.example.com", "is not an endpoint"),
        (
            "s3://bucket",
            "https://s3.example.com/bucket",
            "is not an endpoint",
        ),
        ("s3://bucket", "https://", "is not an endpoint"),
    ] {
        let errs = errors(env(&[
            ("ARCHIVE_OBJECT_URL", url),
            ("ARCHIVE_OBJECT_ENDPOINT", endpoint),
        ]));
        assert_eq!(errs.len(), 1, "{url} {endpoint}: {errs:?}");
        assert!(errs[0].contains(expect), "{url} {endpoint}: {errs:?}");
    }

    assert_eq!(
        errors(env(&[("ARCHIVE_OBJECT_URL", "s3://riot-proxy-archive")])),
        ["ARCHIVE_OBJECT_ENDPOINT: is required with an s3:// ARCHIVE_OBJECT_URL"]
    );
    assert_eq!(
        errors(env(&[("ARCHIVE_OBJECT_ACCESS_KEY", "AKID")])),
        ["ARCHIVE_OBJECT_ACCESS_KEY and ARCHIVE_OBJECT_SECRET_KEY: set both or neither"]
    );
    for n in ["0", "257"] {
        let errs = errors(env(&[("ARCHIVE_OBJECT_CONCURRENCY", n)]));
        assert!(errs[0].starts_with("ARCHIVE_OBJECT_CONCURRENCY"), "{errs:?}");
    }
}

/// OBJ-01, design/12 §Configuration: production refuses a URL without
/// credentials, a local directory and plain HTTP.
#[test]
fn production_needs_an_s3_bucket_with_keys_over_https() {
    let prod = |extra: &[(&str, &str)]| {
        let mut all = vec![
            ("ENV", "production"),
            ("ARCHIVE_OBJECT_URL", "s3://riot-proxy-archive"),
        ];
        all.extend_from_slice(extra);
        env(&all)
    };
    assert_eq!(
        errors(prod(&[("ARCHIVE_OBJECT_ENDPOINT", ONIDEL)])),
        [
            "ARCHIVE_OBJECT_URL: needs ARCHIVE_OBJECT_ACCESS_KEY and ARCHIVE_OBJECT_SECRET_KEY when ENV=production"
        ]
    );
    let keys = [
        ("ARCHIVE_OBJECT_ACCESS_KEY", "AKIDEXAMPLE"),
        ("ARCHIVE_OBJECT_SECRET_KEY", "s3cr3t-value"),
    ];
    let mut ok = keys.to_vec();
    ok.push(("ARCHIVE_OBJECT_ENDPOINT", ONIDEL));
    let c = load(prod(&ok));
    assert_eq!(
        c.archive_object_access_key.as_ref().map(Secret::expose),
        Some("AKIDEXAMPLE")
    );
    assert_eq!(
        c.archive_object_secret_key.as_ref().map(Secret::expose),
        Some("s3cr3t-value")
    );

    let mut http = keys.to_vec();
    http.push(("ARCHIVE_OBJECT_ENDPOINT", "http://s3.example.com"));
    assert_eq!(
        errors(prod(&http)),
        ["ARCHIVE_OBJECT_ENDPOINT: must be https:// when ENV=production"]
    );

    assert_eq!(
        errors(env(&[
            ("ENV", "production"),
            ("ARCHIVE_OBJECT_URL", "file:///srv/objects")
        ])),
        ["ARCHIVE_OBJECT_URL: file:// cannot be used when ENV=production"]
    );

    // Keys without a URL are inert, so they can go in before the bucket is ready.
    let c = load(env(&[("ENV", "production"), keys[0], keys[1]]));
    assert_eq!(c.archive_object_url, None);
}

#[test]
fn archive_object_keys_are_redacted() {
    let c = load(env(&[
        ("ARCHIVE_OBJECT_URL", "s3://riot-proxy-archive"),
        ("ARCHIVE_OBJECT_ENDPOINT", ONIDEL),
        ("ARCHIVE_OBJECT_ACCESS_KEY", "AKIDEXAMPLEACCESS"),
        ("ARCHIVE_OBJECT_SECRET_KEY", "wJalrXUtnFEMI-secret"),
    ]));
    let debug = format!("{c:?}");
    assert!(
        !debug.contains("AKIDEXAMPLE") && !debug.contains("wJalrXUtnFEMI"),
        "{debug}"
    );
    let r = c.redacted();
    assert_eq!(r["ARCHIVE_OBJECT_ACCESS_KEY"].as_deref(), Some(REDACTED));
    assert_eq!(r["ARCHIVE_OBJECT_SECRET_KEY"].as_deref(), Some(REDACTED));
    assert_eq!(
        r["ARCHIVE_OBJECT_URL"].as_deref(),
        Some("s3://riot-proxy-archive")
    );
    assert_eq!(r["ARCHIVE_OBJECT_ENDPOINT"].as_deref(), Some(ONIDEL));
    assert_eq!(r["ARCHIVE_OBJECT_REGION"].as_deref(), Some("auto"));
    assert_eq!(r["ARCHIVE_OBJECT_CONCURRENCY"].as_deref(), Some("16"));
    let all = format!("{r:?}");
    assert!(
        !all.contains("AKIDEXAMPLE") && !all.contains("wJalrXUtnFEMI"),
        "{all}"
    );

    let r = load(env(&[])).redacted();
    assert_eq!(r["ARCHIVE_OBJECT_URL"], None);
    assert_eq!(r["ARCHIVE_OBJECT_ACCESS_KEY"], None);
}

/// PERF-03 (ADR-169): 512 by default, 0 keeps none, 4096 at most.
#[test]
fn analytics_cache_entries_defaults_and_bounds() {
    assert_eq!(load(env(&[])).analytics_cache_entries, 512);
    for (value, want) in [("0", 0), ("2", 2), ("4096", 4096)] {
        assert_eq!(
            load(env(&[("ANALYTICS_CACHE_ENTRIES", value)])).analytics_cache_entries,
            want
        );
    }
    for value in ["4097", "-1", "x"] {
        let errs = errors(env(&[("ANALYTICS_CACHE_ENTRIES", value)]));
        assert!(
            errs.iter().any(|e| e.starts_with("ANALYTICS_CACHE_ENTRIES:")),
            "{value}: {errs:#?}"
        );
    }
    let c = load(Sources {
        args: ConfigArgs {
            analytics_cache_entries: Some(7),
            ..ConfigArgs::default()
        },
        ..env(&[("ANALYTICS_CACHE_ENTRIES", "9")])
    });
    assert_eq!(c.analytics_cache_entries, 7, "the flag wins");
}

/// THR-04 (ADR-185): two hours by default, 0 to a day.
#[test]
fn ladder_collect_overlap_defaults_and_bounds() {
    assert_eq!(load(env(&[])).ladder_collect_overlap_s, 7_200);
    for (value, want) in [("0", 0), ("600", 600), ("86400", 86_400)] {
        assert_eq!(
            load(env(&[("LADDER_COLLECT_OVERLAP_S", value)])).ladder_collect_overlap_s,
            want
        );
    }
    for value in ["86401", "-1", "x"] {
        let errs = errors(env(&[("LADDER_COLLECT_OVERLAP_S", value)]));
        assert!(
            errs.iter().any(|e| e.starts_with("LADDER_COLLECT_OVERLAP_S:")),
            "{value}: {errs:#?}"
        );
    }
}

/// STG-01: `KEY_SCOPE` replaces the derived scope; unset derives it as before.
#[test]
fn key_scope_pins_the_scope_or_is_derived() {
    use crate::cache::keys::KeyScope;
    let derived = load(env(&[]));
    assert_eq!(derived.key_scope, None);
    assert_eq!(
        KeyScope::for_config(&derived),
        KeyScope::from_key(&Secret::new(KEY))
    );
    let pinned = load(env(&[("KEY_SCOPE", "0a1b2c3d")]));
    assert_eq!(KeyScope::for_config(&pinned).as_str(), "0a1b2c3d");
    assert_eq!(pinned.redacted()["KEY_SCOPE"].as_deref(), Some("0a1b2c3d"));
    assert_eq!(derived.redacted()["KEY_SCOPE"], None);
}

#[test]
fn key_scope_must_be_8_lowercase_hex() {
    for bad in ["0a1b2c3", "0a1b2c3d4", "0A1B2C3D", "0a1b2c3g", "rgapi-xx"] {
        assert_eq!(
            errors(env(&[("KEY_SCOPE", bad)])),
            vec![format!("KEY_SCOPE: '{bad}' must be 8 lowercase hex characters")],
            "{bad}"
        );
    }
}

/// STG-02: off by default, and meaningless without a bucket.
#[test]
fn archive_object_read_only_needs_a_bucket() {
    assert!(!load(env(&[])).archive_object_read_only);
    assert_eq!(
        errors(env(&[("ARCHIVE_OBJECT_READ_ONLY", "true")])),
        vec!["ARCHIVE_OBJECT_READ_ONLY: needs ARCHIVE_OBJECT_URL: there is no bucket to read".to_string()]
    );
    let c = load(env(&[
        ("ARCHIVE_OBJECT_URL", "file:///tmp/riot-proxy-bucket"),
        ("ARCHIVE_OBJECT_READ_ONLY", "true"),
    ]));
    assert!(c.archive_object_read_only);
    assert_eq!(c.redacted()["ARCHIVE_OBJECT_READ_ONLY"].as_deref(), Some("true"));
}

/// STS-02: `/status`'s keyless peers default to loopback; every entry must
/// parse, and `none` lets nobody in keyless.
#[test]
fn status_allow_cidr() {
    let c = load(env(&[]));
    assert_eq!(c.status_allow_cidr, vec!["127.0.0.1/32", "::1/128"]);
    assert_eq!(
        c.redacted()["STATUS_ALLOW_CIDR"].as_deref(),
        Some("127.0.0.1/32,::1/128")
    );
    let c = load(env(&[("STATUS_ALLOW_CIDR", " 10.0.0.0/8 , 192.168.1.4 ")]));
    assert_eq!(c.status_allow_cidr, vec!["10.0.0.0/8", "192.168.1.4"]);
    // An empty value is unset, as everywhere else.
    assert_eq!(load(env(&[("STATUS_ALLOW_CIDR", "")])).status_allow_cidr.len(), 2);
    let none = load(env(&[("STATUS_ALLOW_CIDR", "none")]));
    assert!(none.status_allow_cidr.is_empty());
    assert_eq!(none.redacted()["STATUS_ALLOW_CIDR"].as_deref(), Some("none"));
    let errs = errors(env(&[(
        "STATUS_ALLOW_CIDR",
        "127.0.0.1/32,localhost,10.0.0.0/33",
    )]));
    assert!(
        errs.iter()
            .any(|e| e == "STATUS_ALLOW_CIDR: 'localhost' is not an IP address or CIDR"),
        "{errs:?}"
    );
    assert!(errs.iter().any(|e| e.contains("'10.0.0.0/33'")), "{errs:?}");
}

/// SITE-13 (design/14 §Status poller, ADR-219), SITE-17: every platform but
/// `ph2`, `th2` and `tw2` every 240 s by default, parsed like
/// `STATUS_CHECK_PLATFORMS`; recordings off.
#[test]
fn status_poll_settings() {
    use crate::riot::routing::Platform;
    let c = load(env(&[("LADDER_PLATFORMS", "kr")]));
    // Inside `status`'s 300 s soft TTL (owner decision of 2026-11-17, SITE-17).
    assert_eq!(c.status_poll_interval_s, 240);
    assert_eq!(
        c.status_poll_platforms,
        crate::config::STATUS_POLL_DEFAULT.to_vec(),
        "not LADDER_PLATFORMS"
    );
    // Every platform but the three the portal's lol-status-v4 list leaves
    // out (owner decision of 2026-11-17), in `Platform::ALL` order.
    let left_out: Vec<Platform> = Platform::ALL
        .into_iter()
        .filter(|p| !c.status_poll_platforms.contains(p))
        .collect();
    assert_eq!(left_out, [Platform::Ph2, Platform::Th2, Platform::Tw2]);
    let mut ordered = c.status_poll_platforms.clone();
    ordered.sort_by_key(|p| Platform::ALL.iter().position(|q| q == p));
    assert_eq!(ordered, c.status_poll_platforms);
    assert_eq!(c.status_recordings_dir, None);
    let all: Vec<&str> = c.status_poll_platforms.iter().map(|p| p.as_str()).collect();
    assert_eq!(
        c.redacted()["STATUS_POLL_PLATFORMS"].as_deref(),
        Some(all.join(",").as_str())
    );
    assert_eq!(c.redacted()["STATUS_RECORDINGS_DIR"], None);

    let c = load(env(&[
        ("STATUS_POLL_PLATFORMS", "OC1, tw2, oc1"),
        ("STATUS_POLL_INTERVAL_S", "60"),
        ("STATUS_RECORDINGS_DIR", "/var/lib/riot-proxy/status"),
    ]));
    assert_eq!(c.status_poll_platforms, vec![Platform::Oc1, Platform::Tw2]);
    assert_eq!(c.status_poll_interval_s, 60);
    assert_eq!(
        c.status_recordings_dir.as_deref(),
        Some(std::path::Path::new("/var/lib/riot-proxy/status"))
    );
    assert_eq!(c.redacted()["STATUS_POLL_PLATFORMS"].as_deref(), Some("oc1,tw2"));
    assert_eq!(
        c.redacted()["STATUS_RECORDINGS_DIR"].as_deref(),
        Some("/var/lib/riot-proxy/status")
    );

    let off = load(env(&[("STATUS_POLL_PLATFORMS", "None")]));
    assert!(off.status_poll_platforms.is_empty());
    assert_eq!(off.redacted()["STATUS_POLL_PLATFORMS"].as_deref(), Some("none"));

    let errs = errors(env(&[
        ("STATUS_POLL_PLATFORMS", "kr,mars1"),
        ("STATUS_POLL_INTERVAL_S", "59"),
    ]));
    assert!(
        errs.iter()
            .any(|e| e.starts_with("STATUS_POLL_PLATFORMS: ") && e.contains("mars1")),
        "{errs:?}"
    );
    assert!(
        errs.iter().any(|e| e.starts_with("STATUS_POLL_INTERVAL_S: ")),
        "{errs:?}"
    );
    assert!(
        errors(env(&[("STATUS_POLL_INTERVAL_S", "3601")]))
            .iter()
            .any(|e| e.starts_with("STATUS_POLL_INTERVAL_S: "))
    );
}

/// STS-02b (design/14 §Configuration, ADR-206).
#[test]
fn status_check_settings() {
    use crate::riot::routing::Platform;
    let c = load(env(&[]));
    assert_eq!(c.status_check_interval_s, 30);
    assert!(c.status_check_platforms.is_empty(), "no ladder, nothing to probe");
    assert_eq!(c.riot_api_key_expires_at_ms, None);
    assert_eq!(c.redacted()["STATUS_CHECK_PLATFORMS"].as_deref(), Some("none"));

    // Unset follows LADDER_PLATFORMS, in its order.
    let c = load(env(&[("LADDER_PLATFORMS", "kr,euw1")]));
    assert_eq!(c.status_check_platforms, vec![Platform::Kr, Platform::Euw1]);
    // Set, it replaces it: repeats dropped, case ignored, order kept.
    let c = load(env(&[
        ("LADDER_PLATFORMS", "kr,euw1"),
        ("STATUS_CHECK_PLATFORMS", "OC1, na1, oc1"),
    ]));
    assert_eq!(c.status_check_platforms, vec![Platform::Oc1, Platform::Na1]);
    assert_eq!(c.redacted()["STATUS_CHECK_PLATFORMS"].as_deref(), Some("oc1,na1"));
    let none = load(env(&[
        ("LADDER_PLATFORMS", "kr"),
        ("STATUS_CHECK_PLATFORMS", "none"),
    ]));
    assert!(none.status_check_platforms.is_empty());
    let errs = errors(env(&[("STATUS_CHECK_PLATFORMS", "kr,mars1")]));
    assert!(
        errs.iter()
            .any(|e| e.starts_with("STATUS_CHECK_PLATFORMS: ") && e.contains("mars1")),
        "{errs:?}"
    );

    let c = load(env(&[
        ("STATUS_CHECK_INTERVAL_S", "10"),
        ("RIOT_API_KEY_EXPIRES_AT", "2026-11-07T09:00:00Z"),
    ]));
    assert_eq!(c.status_check_interval_s, 10);
    assert_eq!(c.riot_api_key_expires_at_ms, Some(1_794_042_000_000));
    assert_eq!(
        c.redacted()["RIOT_API_KEY_EXPIRES_AT"].as_deref(),
        Some("2026-11-07T09:00:00Z")
    );
    // An offset is the same instant.
    let c = load(env(&[("RIOT_API_KEY_EXPIRES_AT", "2026-11-07T22:00:00+13:00")]));
    assert_eq!(c.riot_api_key_expires_at_ms, Some(1_794_042_000_000));
    let errs = errors(env(&[
        ("RIOT_API_KEY_EXPIRES_AT", "tomorrow"),
        ("STATUS_CHECK_INTERVAL_S", "0"),
    ]));
    assert!(
        errs.iter()
            .any(|e| e.starts_with("RIOT_API_KEY_EXPIRES_AT: 'tomorrow'")),
        "{errs:?}"
    );
    assert!(
        errs.iter().any(|e| e.starts_with("STATUS_CHECK_INTERVAL_S: ")),
        "{errs:?}"
    );
}

/// STS-04 (design/14 §Configuration): `EVENTS_URL` is optional, `http` or
/// `https` only, and never shown whole.
#[test]
fn events_url() {
    assert_eq!(load(env(&[])).events_url, None, "unset sends none");
    assert_eq!(load(env(&[])).redacted()["EVENTS_URL"], None);

    let raw = "https://hooks.example.com:8443/notify/s3cr3t-token?sig=abc";
    let c = load(env(&[("EVENTS_URL", raw)]));
    let url = c.events_url.as_ref().expect("set");
    assert_eq!(url.url().as_str(), raw, "the request gets it whole");
    assert_eq!(url.host(), "hooks.example.com:8443");
    assert_eq!(c.redacted()["EVENTS_URL"].as_deref(), Some(REDACTED));
    for shown in [format!("{url:?}"), url.to_string(), format!("{c:?}")] {
        assert!(!shown.contains("s3cr3t") && !shown.contains("sig="), "{shown}");
    }
    assert_eq!(url.to_string(), "https://hooks.example.com:8443/[REDACTED]");
    let plain = load(env(&[("EVENTS_URL", "http://127.0.0.1:9000/events")]));
    assert_eq!(plain.events_url.unwrap().host(), "127.0.0.1:9000");

    for bad in [
        "ftp://hooks.example.com/x",
        "hooks.example.com/x",
        "file:///tmp/x",
        "https://",
    ] {
        let errs = errors(env(&[("EVENTS_URL", bad)]));
        assert!(
            errs.iter().any(|e| e.starts_with("EVENTS_URL: ")),
            "{bad}: {errs:?}"
        );
    }
    let errs = errors(env(&[("EVENTS_URL", "ftp://hooks.example.com/s3cr3t")]));
    assert!(
        errs.iter().all(|e| !e.contains("s3cr3t")),
        "never repeats the value: {errs:?}"
    );
}
