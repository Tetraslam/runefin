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
