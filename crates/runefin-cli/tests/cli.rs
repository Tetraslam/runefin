//! Process-level checks against a recording, loopback-only daemon.
use std::process::Output;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;

async fn invoke(args: &[&str], replies: &[(&str, u16, &str)]) -> (Output, Vec<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/", listener.local_addr().unwrap());
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_runefin"));
    cmd.env_clear()
        .env("HOME", "/dev/null")
        .env("RUNEFIN_DAEMON_URL", base)
        .args(args)
        .kill_on_drop(true);
    let serve = async move {
        let mut bodies = Vec::new();
        for &(expected, status, body) in replies {
            let (sock, _) = listener.accept().await.unwrap();
            let mut sock = BufReader::new(sock);
            let mut line = String::new();
            sock.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim(), format!("{expected} HTTP/1.1"));
            let mut len = 0;
            loop {
                line.clear();
                assert_ne!(sock.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            if len > 0 {
                let mut data = vec![0; len];
                sock.read_exact(&mut data).await.unwrap();
                bodies.push(serde_json::from_slice(&data).unwrap());
            }
            let reply = format!(
                "HTTP/1.1 {status} Stub\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(reply.as_bytes()).await.unwrap();
        }
        drop(listener);
        bodies
    };
    let (output, bodies) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(cmd.output(), serve)
    })
    .await
    .expect("CLI/daemon timeout");
    (output.unwrap(), bodies)
}

#[tokio::test]
async fn reveal_is_explicit_and_errors_never_echo_secrets() {
    let keys = r#"[{"app_name":"tv","access_token":"sentinel-secret"}]"#;
    for args in [
        vec!["admin", "api-keys"],
        vec!["--json", "admin", "api-keys"],
    ] {
        let (out, _) = invoke(&args, &[("GET /admin/api-keys", 200, keys)]).await;
        assert!(out.status.success());
        assert!(!String::from_utf8_lossy(&out.stdout).contains("sentinel"));
    }
    let (out, _) = invoke(
        &["admin", "api-keys", "--reveal", "--json"],
        &[("GET /admin/api-keys?reveal=true", 200, keys)],
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()[0]["access_token"],
        "sentinel-secret"
    );
    let (out, _) = invoke(
        &["admin", "key-revoke", "sentinel-secret", "--json"],
        &[("DELETE /admin/api-keys/sentinel-secret", 502, keys)],
    )
    .await;
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("sentinel"));
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"]["status"],
        502
    );
}

#[tokio::test]
async fn cold_player_is_not_success() {
    let (out, bodies) = invoke(
        &["seek", "-10", "--json"],
        &[(
            "POST /playback/command",
            200,
            r#"{"ok":true,"ui_connected":false}"#,
        )],
    )
    .await;
    assert_eq!(bodies, [json!({"cmd":"seek_relative","secs":-10.0})]);
    assert!(!out.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["ui_connected"],
        false
    );
}

#[tokio::test]
async fn lookup_failure_never_becomes_play() {
    for (status, body) in [(502, "bad gateway"), (200, "invalid")] {
        let (out, _) = invoke(
            &["play", "abc", "--json"],
            &[("GET /items/abc", status, body)],
        )
        .await;
        assert!(!out.status.success() && out.stdout.is_empty());
        let err = serde_json::from_slice::<Value>(&out.stderr).unwrap();
        assert_ne!(
            err["error"]["message"],
            "could not reach runefind (GET); check the runefind user service"
        );
    }
}

#[tokio::test]
async fn season_resolves_only_series_and_preserves_specials() {
    let (out,_)=invoke(&["download","season","My Show","0","--json"],&[
        ("GET /items/My%20Show",404,""),
        ("GET /search?q=My%20Show&limit=501",200,r#"{"local":[{"id":"movie","item_type":"Movie"},{"id":"show","item_type":"Series"}]}"#),
        ("POST /downloads/season/show/0",200,r#"{"queued":["ep"]}"#),
    ]).await;
    assert!(out.status.success(), "{out:?}");
}

#[tokio::test]
async fn mal_preview_and_apply_use_distinct_wire_modes() {
    for (arg, applied) in [("--dry-run", false), ("--apply", true)] {
        let reply = json!({"ok":true,"applied":applied,"output":"fixture"}).to_string();
        let (out, bodies) =
            invoke(&["mal", arg, "--json"], &[("POST /mal/sync", 200, &reply)]).await;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(bodies, [json!({"apply":true,"dry_run":!applied})]);
    }
    let (out, _) = invoke(
        &["mal", "--apply"],
        &[(
            "POST /mal/sync",
            200,
            r#"{"ok":true,"output":"legacy preview"}"#,
        )],
    )
    .await;
    assert!(!out.status.success());
}

#[tokio::test]
async fn friendly_cast_dispatches_to_resolved_id() {
    let session = runefin_core::RemoteSession {
        id: "s1".into(),
        device_name: "Fire TV".into(),
        supports_remote_control: true,
        supported_commands: Some(vec!["SetVolume".into()]),
        now_playing_id: Some("abc".into()),
        ..Default::default()
    };
    let sessions = json!([session]).to_string();
    for (args, path, body) in [
        (
            vec!["cast", "fire", "volume", "40"],
            "POST /cast/s1/volume",
            json!({"volume":40}),
        ),
        (
            vec!["cast", "FIRE TV", "stop"],
            "POST /cast/s1/stop",
            json!({}),
        ),
    ] {
        let (out, bodies) = invoke(
            &args,
            &[
                ("GET /sessions", 200, &sessions),
                (path, 200, r#"{"ok":true,"dispatched":true}"#),
            ],
        )
        .await;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(bodies, [body]);
    }
}

#[tokio::test]
async fn screenshot_upload_is_opt_in() {
    for zipline in [false, true] {
        let mut args = vec!["screenshot", "--with-subs"];
        if zipline {
            args.push("--zipline");
        }
        let (out, bodies) = invoke(
            &args,
            &[
                ("GET /playback", 200, r#"{"active":true,"paused":true}"#),
                (
                    "POST /playback/command",
                    200,
                    r#"{"ok":true,"delivered":1,"ui_connected":true}"#,
                ),
            ],
        )
        .await;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            bodies,
            [json!({"cmd":"screenshot","with_subs":true,"upload_zipline":zipline})]
        );
    }
}

#[tokio::test]
async fn warm_launch_probes_before_single_dispatch() {
    let reply = r#"{"ok":true,"delivered":1,"ui_connected":true}"#;
    let (out, bodies) = invoke(
        &["open", "runefin://play/a%20b?at=20", "--launch"],
        &[
            ("POST /playback/command", 200, reply),
            ("POST /playback/command", 200, reply),
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        bodies,
        [
            json!({"cmd":"ping"}),
            json!({"cmd":"play","item_id":"a b","start_secs":20.0})
        ]
    );
}

#[tokio::test]
async fn status_reports_whether_the_ui_is_connected() {
    let playing = r#"{"active":true,"paused":true,"title":"Nichijou"}"#;
    for (field, line, value, active) in [
        (
            r#","ui_connected":true"#,
            "ui: connected",
            json!(true),
            true,
        ),
        (
            r#","ui_connected":false"#,
            "ui: disconnected",
            json!(false),
            false,
        ),
        ("", "ui: unknown", Value::Null, true),
    ] {
        let health = format!(r#"{{"ok":true{field}}}"#);
        let replies = [
            ("GET /health", 200, health.as_str()),
            ("GET /playback", 200, playing),
        ];
        let (out, _) = invoke(&["status"], &replies).await;
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.lines().any(|l| l.starts_with(line)), "{text}");

        let (out, _) = invoke(&["status", "--json"], &replies).await;
        assert!(out.status.success(), "{out:?}");
        let status: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(status["health"].get("ui_connected"), Some(&value));
        // A detached app cannot be playing anything.
        assert_eq!(status["playback"]["active"], active);
        assert_eq!(status["playback"]["stale"], !active);
    }
}

#[tokio::test]
async fn room_filter_users_is_an_alias_for_unwatched_by() {
    for flag in ["--unwatched-by", "--users"] {
        let (out, bodies) = invoke(
            &["room-filter", flag, "arav,sam", "--json"],
            &[("POST /room-filter", 200, "[]")],
        )
        .await;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(bodies[0]["other_users"], json!(["arav", "sam"]));
    }
}

#[tokio::test]
async fn bad_request_keeps_the_daemon_explanation() {
    let args = ["room-filter", "--users", "nobody"];
    let reply = r#"{"error":"unknown Jellyfin users: 'nobody'"}"#;
    let want = "runefind POST failed (400 Bad Request): unknown Jellyfin users: 'nobody'";

    let (out, _) = invoke(&args, &[("POST /room-filter", 400, reply)]).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        format!("error: {want}\n")
    );

    let (out, _) = invoke(
        &[&args[..], &["--json"]].concat(),
        &[("POST /room-filter", 400, reply)],
    )
    .await;
    assert!(!out.status.success() && out.stdout.is_empty());
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(err["error"]["message"], want);
    assert_eq!(err["error"]["status"], 400);
    assert_eq!(err["error"]["code"], "http_error");
}

#[tokio::test]
async fn bad_request_explanations_are_safe_to_print() {
    let bare = "error: runefind POST failed (400 Bad Request)";
    let hostile =
        json!({"error":"no\u{1b}[2J\nway http://jf/x?api_key=sentinel-secret"}).to_string();
    let long = json!({ "error": "x".repeat(5000) }).to_string();
    let huge = json!({ "error": "x".repeat(70_000) }).to_string();
    for (status, body, want) in [
        (
            400,
            hostile.as_str(),
            format!("{bare}: no [2J way http://jf/x?api_key=REDACTED"),
        ),
        (400, &long, format!("{bare}: {}...", "x".repeat(500))),
        (400, &huge, bare.into()),
        (400, "sentinel plain text", bare.into()),
        (400, r#"{"detail":"sentinel"}"#, bare.into()),
        (400, r#"{"error":" "}"#, bare.into()),
        // Only 400 describes the caller's own input.
        (
            502,
            r#"{"error":"sentinel"}"#,
            "error: runefind POST failed (502 Bad Gateway)".into(),
        ),
    ] {
        let (out, _) = invoke(
            &["room-filter", "--users", "sam"],
            &[("POST /room-filter", status, body)],
        )
        .await;
        assert!(!out.status.success());
        assert_eq!(String::from_utf8(out.stderr).unwrap(), want + "\n");
    }

    // Admin requests carry credentials, so their replies are never shown.
    let (out, _) = invoke(
        &["admin", "key-revoke", "sentinel-secret"],
        &[(
            "DELETE /admin/api-keys/sentinel-secret",
            400,
            r#"{"error":"bad key sentinel-secret"}"#,
        )],
    )
    .await;
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "error: runefind DELETE failed (400 Bad Request)\n"
    );
}

#[tokio::test]
async fn human_errors_have_one_prefix() {
    for args in [
        &["bogus"][..],
        &["room-filter", "--bogus"],
        &["play"],
        &["clip", "--item", "abc", "--start", "9", "--end", "1"],
        &["admin", "user-password", "user"],
    ] {
        let (out, _) = invoke(args, &[]).await;
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let text = String::from_utf8(out.stderr).unwrap();
        assert!(text.starts_with("error: "), "{text}");
        assert_eq!(text.matches("error:").count(), 1, "{text}");
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn has_ci(text: &str, needle: &str) -> bool {
    text.to_lowercase().contains(&needle.to_lowercase())
}

fn seerr_status_json() -> Value {
    json!({
        "configured": true,
        "active": true,
        "version": "3.4.1",
        "source": "jellyfin_enhanced",
        "seerr_user_id": 17,
        "error": null
    })
}

fn seerr_card(id: i64, media_type: &str, title: &str, year: &str) -> Value {
    json!({
        "id": id,
        "media_type": media_type,
        "title": title,
        "year": year,
        "overview": "fixture overview",
        "poster_path": "/poster.jpg",
        "status": "Available",
        "backdrop_path": null,
        "vote_average": 8.0,
        "jellyfin_media_id": null,
        "media_status_code": 5,
        "request_status_code": null,
        "is_in_library": false
    })
}

fn seerr_bundle_json() -> Value {
    json!({
        "status": seerr_status_json(),
        "trending": [seerr_card(101, "movie", "Trending Movie", "2001")],
        "movies": [seerr_card(102, "movie", "Movie Shelf", "2002")],
        "tv": [seerr_card(103, "tv", "TV Shelf", "2003")],
        "upcoming_movies": [seerr_card(104, "movie", "Upcoming Movie", "2004")],
        "upcoming_tv": [seerr_card(105, "tv", "Upcoming Show", "2005")]
    })
}

fn seerr_profiles_json() -> Value {
    json!([
        {"server_id": 5, "profile_id": 8, "name": "Standard", "is_default": true, "is_4k": false},
        {"server_id": 7, "profile_id": 9, "name": "Cinema", "is_default": false, "is_4k": true}
    ])
}

fn seerr_detail_json() -> Value {
    json!({
        "id": 693134,
        "media_type": "movie",
        "title": "Dune: Part Two",
        "tagline": "Long live the fighters.",
        "year": "2024",
        "overview": "Paul unites with Chani.",
        "runtime_mins": 166,
        "vote_average": 8.3,
        "status_text": "Released",
        "media_status": 5,
        "jellyfin_media_id": "local-movie-1",
        "poster_path": "/poster.jpg",
        "backdrop_path": null,
        "genres": ["Science Fiction"],
        "cast": ["Timothee Chalamet"],
        "directors": ["Denis Villeneuve"],
        "seasons": [],
        "requests": [{
            "id": 91,
            "request_status": 2,
            "requested_by": "sam",
            "created_at": "2026-01-01T00:00:00Z",
            "seasons": [],
            "can_remove": true
        }],
        "similar": [seerr_card(438631, "movie", "Dune", "2021")],
        "download_progress": null,
        "profiles": seerr_profiles_json()
    })
}

fn seerr_requests_json() -> Value {
    json!([{
        "id": 91,
        "media_type": "tv",
        "tmdb_id": 94997,
        "title": "Severance",
        "year": "2022",
        "poster_path": "/poster.jpg",
        "request_status": 1,
        "media_status": 2,
        "requested_by": "sam",
        "requested_by_id": 17,
        "created_at": "2026-02-01T00:00:00Z",
        "seasons": [1, 2],
        "jellyfin_media_id": "series-local",
        "download_progress": 42.0,
        "download_eta": "6m left",
        "can_remove": true
    }])
}

fn request_summary_json() -> Value {
    json!({
        "id": 77,
        "request_status": 1,
        "requested_by": "sam",
        "created_at": "2026-03-01T00:00:00Z",
        "seasons": [1, 2, 3],
        "can_remove": true
    })
}

#[tokio::test]
async fn discover_returns_the_bundle_and_projects_shelves() {
    let bundle = seerr_bundle_json().to_string();
    let replies = [("GET /seerr/discover", 200, bundle.as_str())];

    let (out, _) = invoke(&["discover", "--json"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        seerr_bundle_json()
    );

    let (out, _) = invoke(&["discover"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    for needle in [
        "Trending Movie",
        "Movie Shelf",
        "TV Shelf",
        "Upcoming Movie",
        "Upcoming Show",
        "3.4.1",
    ] {
        assert!(
            text.contains(needle),
            "missing {needle:?} in human output:\n{text}"
        );
    }

    for (selector, mut keys) in [
        ("trending", vec!["status", "trending"]),
        ("movies", vec!["status", "movies"]),
        ("tv", vec!["status", "tv"]),
        ("upcoming", vec!["status", "upcoming_movies", "upcoming_tv"]),
    ] {
        let (out, _) = invoke(&["discover", selector, "--json"], &replies).await;
        assert!(out.status.success(), "{selector}: {out:?}");
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        let mut got: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
        got.sort();
        keys.sort_unstable();
        assert_eq!(got, keys, "{selector}: {value}");
        assert_eq!(value["status"], seerr_status_json(), "{selector}");
    }

    let (out, _) = invoke(&["discover", "movies"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    assert!(text.contains("Movie Shelf"), "{text}");
    assert!(text.contains("3.4.1"), "{text}");
    assert!(!text.contains("TV Shelf"), "{text}");
}

#[tokio::test]
async fn seerr_status_shows_link_state_in_both_modes() {
    let status = seerr_status_json().to_string();
    let replies = [("GET /seerr/status", 200, status.as_str())];

    let (out, _) = invoke(&["seerr", "status"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    assert!(text.contains("3.4.1"), "{text}");
    assert!(has_ci(&text, "jellyfin"), "{text}");
    assert!(text.contains("17"), "{text}");

    let (out, _) = invoke(&["seerr", "status", "--json"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        seerr_status_json()
    );
}

#[tokio::test]
async fn seerr_search_joins_query_encodes_once_and_pages() {
    let results = json!([seerr_card(438631, "movie", "Dune", "2021")]).to_string();
    for (args, expected) in [
        (
            vec!["seerr", "search", "dune", "part", "two", "--json"],
            "GET /seerr/search?q=dune%20part%20two&page=1",
        ),
        (
            vec![
                "seerr", "search", "dune", "part", "two", "--page", "2", "--json",
            ],
            "GET /seerr/search?q=dune%20part%20two&page=2",
        ),
    ] {
        let replies = [(expected, 200, results.as_str())];
        let (out, _) = invoke(&args, &replies).await;
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap(),
            serde_json::from_str::<Value>(&results).unwrap()
        );
    }

    let replies = [(
        "GET /seerr/search?q=dune%20part%20two&page=1",
        200,
        results.as_str(),
    )];
    let (out, _) = invoke(&["seerr", "search", "dune", "part", "two"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    assert!(text.contains("Dune"), "{text}");
    assert!(text.contains("2021"), "{text}");
    assert!(text.contains("438631"), "{text}");
}

#[tokio::test]
async fn seerr_search_distinguishes_empty_results_from_remote_failure() {
    let replies = [("GET /seerr/search?q=nothing&page=1", 200, "[]")];
    let (out, _) = invoke(&["seerr", "search", "nothing"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out).trim().to_lowercase();
    assert!(
        text.contains("no") || text.contains('0'),
        "empty search should say so: {text}"
    );
    let (out, _) = invoke(&["seerr", "search", "nothing", "--json"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!([])
    );

    let fail = r#"{"error":"upstream search failed","code":"upstream_error"}"#;
    let replies = [("GET /seerr/search?q=nothing&page=1", 502, fail)];
    let (out, _) = invoke(&["seerr", "search", "nothing"], &replies).await;
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let text = stderr(&out);
    assert!(has_ci(&text, "failed") || text.contains("502"), "{text}");

    let (out, _) = invoke(&["seerr", "search", "nothing", "--json"], &replies).await;
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(err["error"]["status"], 502);
}

#[tokio::test]
async fn seerr_show_labels_unrequested_titles() {
    for status in [Value::Null, json!(1)] {
        let mut detail = seerr_detail_json();
        detail["media_status"] = status;
        let body = detail.to_string();
        let replies = [("GET /seerr/detail/movie/693134", 200, body.as_str())];
        let (out, _) = invoke(&["seerr", "show", "movie", "693134"], &replies).await;
        assert!(out.status.success(), "{out:?}");
        assert!(stdout(&out).contains("Not requested"));
    }
}

#[tokio::test]
async fn seerr_show_renders_detail_similar_requests_and_profiles() {
    let detail = seerr_detail_json().to_string();
    let replies = [("GET /seerr/detail/movie/693134", 200, detail.as_str())];

    let (out, _) = invoke(&["seerr", "show", "movie", "693134", "--json"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        seerr_detail_json()
    );

    let (out, _) = invoke(&["seerr", "show", "movie", "693134"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    for needle in [
        "Dune: Part Two",
        "2024",
        "693134",
        "local-movie-1",
        "Cinema",
        "91",
    ] {
        assert!(
            text.contains(needle),
            "missing {needle:?} in human detail:\n{text}"
        );
    }

    let tv = json!({
        "id": 94997,
        "media_type": "tv",
        "title": "Severance",
        "tagline": null,
        "year": "2022",
        "overview": "Work-life balance.",
        "runtime_mins": 50,
        "vote_average": 8.7,
        "status_text": "Returning Series",
        "media_status": 5,
        "jellyfin_media_id": null,
        "poster_path": null,
        "backdrop_path": null,
        "genres": ["Drama"],
        "cast": [],
        "directors": [],
        "seasons": [{
            "season_number": 2,
            "name": "Season 2",
            "episode_count": 10,
            "air_date": "2025-01-17",
            "media_status": 2
        }],
        "requests": [],
        "similar": [],
        "download_progress": null,
        "profiles": []
    })
    .to_string();
    let replies = [("GET /seerr/detail/tv/94997", 200, tv.as_str())];
    let (out, _) = invoke(&["seerr", "show", "tv", "94997", "--json"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["title"], "Severance");
    assert_eq!(value["seasons"][0]["name"], "Season 2");
}

#[tokio::test]
async fn seerr_requests_defaults_filters_and_take() {
    let items = seerr_requests_json().to_string();
    for (args, expected) in [
        (
            vec!["seerr", "requests", "--json"],
            "GET /seerr/requests?filter=all&take=200",
        ),
        (
            vec![
                "seerr", "requests", "--filter", "pending", "--take", "10", "--json",
            ],
            "GET /seerr/requests?filter=pending&take=10",
        ),
    ] {
        let replies = [(expected, 200, items.as_str())];
        let (out, _) = invoke(&args, &replies).await;
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap(),
            serde_json::from_str::<Value>(&items).unwrap()
        );
    }

    let replies = [(
        "GET /seerr/requests?filter=all&take=200",
        200,
        items.as_str(),
    )];
    let (out, _) = invoke(&["seerr", "requests"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    for needle in ["Severance", "2022", "91", "94997"] {
        assert!(
            text.contains(needle),
            "missing {needle:?} in human requests:\n{text}"
        );
    }
    assert!(has_ci(&text, "season"), "{text}");
    assert!(text.contains("42% · 6m left"), "{text}");
}

#[tokio::test]
async fn segments_renders_json_array_and_human_columns() {
    let body = json!([
        {"id":"seg-1","kind":"Intro","start_secs":12.0,"end_secs":102.0,"source":"jellyfin"},
        {"id":"seg-2","kind":"Outro","start_secs":1300.0,"end_secs":1365.0,"source":"chapter"}
    ])
    .to_string();
    let replies = [("GET /items/abc/segments", 200, body.as_str())];

    let (out, _) = invoke(&["segments", "abc", "--json"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        serde_json::from_str::<Value>(&body).unwrap()
    );

    let (out, _) = invoke(&["segments", "abc"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    for (kind, needles) in [
        ("Intro", &["0:12", "1:42", "1:30", "jellyfin"][..]),
        ("Outro", &["21:40", "22:45", "1:05", "chapter"]),
    ] {
        let line = text
            .lines()
            .find(|l| l.contains(kind))
            .unwrap_or_else(|| panic!("missing {kind} in:\n{text}"));
        for needle in needles {
            assert!(line.contains(needle), "{kind} missing {needle:?}: {line}");
        }
    }
}

#[tokio::test]
async fn list_favorites_filters_on_the_wire() {
    let libs = r#"[{"id":"lib1","name":"Movies","collection_type":"movies"}]"#;
    let items = r#"[{"id":"m1","name":"Favorite Film","item_type":"Movie","production_year":2001,"runtime_secs":7200.0}]"#;
    let replies = [
        ("GET /libraries", 200, libs),
        (
            "GET /libraries/lib1/items?unwatched=false&sort=title&favorites=true",
            200,
            items,
        ),
    ];

    let (out, _) = invoke(&["list", "movies", "--favorites"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).contains("Favorite Film"), "{out:?}");

    let (out, _) = invoke(&["list", "movies", "--favorites", "--json"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        serde_json::from_str::<Value>(items).unwrap()
    );
}

#[tokio::test]
async fn shader_and_tone_map_dispatch_core_names() {
    let ok = r#"{"ok":true,"delivered":1,"ui_connected":true}"#;
    for (args, cmd) in [
        (
            &["shader", "reference"][..],
            json!({"cmd": "shader", "preset": "reference"}),
        ),
        (
            &["shader", "anime4k-a"],
            json!({"cmd": "shader", "preset": "anime4k_a"}),
        ),
        (
            &["shader", "anime4k-b"],
            json!({"cmd": "shader", "preset": "anime4k_b"}),
        ),
        (
            &["shader", "anime4k-c"],
            json!({"cmd": "shader", "preset": "anime4k_c"}),
        ),
        (
            &["tone-map", "auto"],
            json!({"cmd": "tone_map", "mode": "auto"}),
        ),
        (
            &["tone-map", "bt.2446a"],
            json!({"cmd": "tone_map", "mode": "bt2446a"}),
        ),
        (
            &["tone-map", "spline"],
            json!({"cmd": "tone_map", "mode": "spline"}),
        ),
        (
            &["tone-map", "reinhard"],
            json!({"cmd": "tone_map", "mode": "reinhard"}),
        ),
        (
            &["tone-map", "clip"],
            json!({"cmd": "tone_map", "mode": "clip"}),
        ),
    ] {
        let (out, bodies) = invoke(args, &[("POST /playback/command", 200, ok)]).await;
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert_eq!(bodies.as_slice(), std::slice::from_ref(&cmd), "{args:?}");
        assert!(stdout(&out).contains("sent to runefin"), "{args:?}");

        let json_args = [args, &["--json"]].concat();
        let (out, bodies) = invoke(&json_args, &[("POST /playback/command", 200, ok)]).await;
        assert!(out.status.success(), "{json_args:?}: {out:?}");
        assert_eq!(bodies, [cmd], "{json_args:?}");
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(value["ui_connected"], true, "{json_args:?}");
        assert_eq!(value["launched"], false, "{json_args:?}");
    }
}

#[tokio::test]
async fn shader_and_tone_map_report_disconnected_ui() {
    let down = r#"{"ok":true,"delivered":0,"ui_connected":false}"#;
    for args in [&["shader", "anime4k-a"][..], &["tone-map", "spline"][..]] {
        let (out, bodies) = invoke(args, &[("POST /playback/command", 200, down)]).await;
        assert!(!out.status.success(), "{args:?}: {out:?}");
        assert!(stdout(&out).is_empty(), "{args:?}: {out:?}");
        assert!(stderr(&out).contains("not connected"), "{args:?}: {out:?}");
        assert_eq!(bodies.len(), 1, "{args:?}");

        let json_args = [args, &["--json"]].concat();
        let (out, _) = invoke(&json_args, &[("POST /playback/command", 200, down)]).await;
        assert!(!out.status.success(), "{json_args:?}: {out:?}");
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(value["ui_connected"], false, "{json_args:?}");
    }
}

#[tokio::test]
async fn combined_search_keeps_local_results_on_seerr_failure() {
    let reply = json!({
        "local": [{"id":"a","name":"Local film"}], "seerr":[],
        "seerr_error":"unavailable: X-Api-Key: sentinel-secret"
    })
    .to_string();
    let replies = [(
        "GET /search?q=a%26b&limit=25&seerr=true",
        200,
        reply.as_str(),
    )];
    for json in [false, true] {
        let mut args = vec!["search", "a&b", "--seerr"];
        if json {
            args.push("--json");
        }
        let (out, _) = invoke(&args, &replies).await;
        assert!(out.status.success(), "{out:?}");
        let text = stdout(&out);
        assert!(text.contains("Local film") && text.contains("unavailable"));
        assert!(!text.contains("sentinel"));
        if json {
            let value: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(value["local"][0]["id"], "a");
            assert_eq!(value["seerr"], json!([]));
        }
    }
}

#[tokio::test]
async fn invalid_seasons_never_reach_profile_lookup_or_post() {
    for (kind, seasons) in [("movie", "all"), ("movie", "1"), ("tv", "1,1"), ("tv", "0")] {
        let (out, _) = invoke(
            &[
                "--json",
                "seerr",
                "request",
                kind,
                "42",
                "--seasons",
                seasons,
                "--profile",
                "Cinema",
            ],
            &[],
        )
        .await;
        assert!(!out.status.success() && out.stdout.is_empty());
        let error: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("season"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn seerr_request_tv_sends_seasons_only_when_requested() {
    let reply = request_summary_json().to_string();
    for (seasons, expected) in [("all", None), ("1,2,3", Some(json!([1, 2, 3])))] {
        let args = vec![
            "seerr",
            "request",
            "tv",
            "94997",
            "--seasons",
            seasons,
            "--json",
        ];
        let replies = [("POST /seerr/request", 201, reply.as_str())];
        let (out, bodies) = invoke(&args, &replies).await;
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap(),
            request_summary_json()
        );
        assert_eq!(bodies.len(), 1, "{args:?}: {bodies:?}");
        let body = &bodies[0];
        assert_eq!(body["media_type"], "tv", "{args:?}: {body}");
        assert_eq!(body["tmdb_id"], 94997, "{args:?}: {body}");
        match &expected {
            Some(values) => assert_eq!(body["seasons"], *values, "{args:?}: {body}"),
            None => assert!(
                !body.as_object().unwrap().contains_key("seasons"),
                "seasons=all must omit seasons on the wire: {body}"
            ),
        }
    }

    let replies = [("POST /seerr/request", 201, reply.as_str())];
    let (out, _) = invoke(
        &["seerr", "request", "tv", "94997", "--seasons", "all"],
        &replies,
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    assert!(text.contains("77"), "{text}");
    assert!(
        has_ci(&text, "pending") || has_ci(&text, "status"),
        "{text}"
    );
}

#[tokio::test]
async fn seerr_request_resolves_profile_pair_by_id_or_case_insensitive_name() {
    let profiles = seerr_profiles_json().to_string();
    let reply = request_summary_json().to_string();
    for profile in ["9", "Cinema", "cInEmA"] {
        let args = vec![
            "seerr",
            "request",
            "movie",
            "693134",
            "--profile",
            profile,
            "--json",
        ];
        let replies = [
            ("GET /seerr/profiles/movie", 200, profiles.as_str()),
            ("POST /seerr/request", 201, reply.as_str()),
        ];
        let (out, bodies) = invoke(&args, &replies).await;
        assert!(out.status.success(), "{profile}: {out:?}");
        assert_eq!(bodies.len(), 1, "{profile}: {bodies:?}");
        let body = &bodies[0];
        assert_eq!(body["media_type"], "movie", "{profile}: {body}");
        assert_eq!(body["tmdb_id"], 693134, "{profile}: {body}");
        assert_eq!(body["server_id"], 7, "{profile}: {body}");
        assert_eq!(body["profile_id"], 9, "{profile}: {body}");
        assert!(
            !body.as_object().unwrap().contains_key("seasons"),
            "{profile}: {body}"
        );
    }
}

#[tokio::test]
async fn seerr_request_rejects_missing_or_ambiguous_profile_choices() {
    let missing = json!([
        {"server_id": 5, "profile_id": 8, "name": "Standard", "is_default": true, "is_4k": false}
    ])
    .to_string();
    let replies = [("GET /seerr/profiles/movie", 200, missing.as_str())];
    let (out, _) = invoke(
        &[
            "seerr",
            "request",
            "movie",
            "693134",
            "--profile",
            "IMAX",
            "--json",
        ],
        &replies,
    )
    .await;
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(has_ci(&stderr(&out), "profile"), "{out:?}");

    let ambiguous = json!([
        {"server_id": 5, "profile_id": 8, "name": "Cinema", "is_default": false, "is_4k": false},
        {"server_id": 6, "profile_id": 9, "name": "Cinema", "is_default": false, "is_4k": true}
    ])
    .to_string();
    let replies = [("GET /seerr/profiles/movie", 200, ambiguous.as_str())];
    let (out, _) = invoke(
        &[
            "seerr",
            "request",
            "movie",
            "693134",
            "--profile",
            "cinema",
            "--json",
        ],
        &replies,
    )
    .await;
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(has_ci(&stderr(&out), "profile"), "{out:?}");
}

#[tokio::test]
async fn seerr_cancel_prints_the_confirmed_receipt() {
    let reply = r#"{"id":91,"cancelled":true}"#;
    let replies = [("DELETE /seerr/request/91", 200, reply)];

    let (out, _) = invoke(&["seerr", "cancel", "91"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    assert!(text.contains("91"), "{text}");
    assert!(has_ci(&text, "cancel"), "{text}");

    let (out, _) = invoke(&["seerr", "cancel", "91", "--json"], &replies).await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!({"id": 91, "cancelled": true})
    );
}

#[tokio::test]
async fn seerr_daemon_errors_keep_safe_message_status_and_exit_code() {
    let body = r#"{"error":"no such title in Seerr","code":"not_found"}"#;
    let replies = [("GET /seerr/detail/movie/999", 404, body)];

    let (out, _) = invoke(&["seerr", "show", "movie", "999"], &replies).await;
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let text = stderr(&out);
    assert!(text.starts_with("error: "), "{text}");
    assert!(text.contains("no such title in Seerr"), "{text}");
    assert!(text.contains("404"), "{text}");

    let (out, _) = invoke(&["seerr", "show", "movie", "999", "--json"], &replies).await;
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(err["error"]["status"], 404);
    assert!(
        err["error"]["code"]
            .as_str()
            .is_some_and(|code| !code.is_empty())
    );
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no such title in Seerr")
    );

    for (args, path, status, reply, expected) in [
        (
            vec!["seerr", "cancel", "91", "--json"],
            "DELETE /seerr/request/91",
            403,
            r#"{"error":"request belongs to another user","code":"forbidden"}"#,
            "another user",
        ),
        (
            vec!["seerr", "request", "movie", "693134", "--json"],
            "POST /seerr/request",
            409,
            r#"{"error":"already requested","code":"conflict"}"#,
            "already requested",
        ),
    ] {
        let replies = [(path, status, reply)];
        let (out, _) = invoke(&args, &replies).await;
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{args:?}: {out:?}");
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(err["error"]["status"], status, "{args:?}");
        let message = err["error"]["message"].as_str().unwrap();
        assert!(message.contains(expected), "{args:?}: {message}");
    }
}
