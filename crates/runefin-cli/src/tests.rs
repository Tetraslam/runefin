use std::collections::BTreeSet;

use super::control::*;
use super::*;

use clap::{ArgAction, CommandFactory, error::ErrorKind};
use runefin_core::RemoteSession;

fn parse(args: &[&str]) -> std::result::Result<Cli, clap::Error> {
    Cli::try_parse_from(std::iter::once("runefin").chain(args.iter().copied()))
}

#[track_caller]
fn accepts(args: &[&str]) {
    if let Err(e) = parse(args) {
        panic!("{args:?} should parse: {e}");
    }
}

#[track_caller]
fn rejects(args: &[&str]) {
    assert!(parse(args).is_err(), "{args:?} should be rejected");
}

fn session(id: &str, user: &str, client: &str, device: &str, controllable: bool) -> RemoteSession {
    RemoteSession {
        id: id.into(),
        user_name: user.into(),
        client: client.into(),
        device_name: device.into(),
        supports_remote_control: controllable,
        ..Default::default()
    }
}

#[test]
fn clap_definition_is_valid() {
    Cli::command().debug_assert();
}

/// One valid invocation per leaf command. `every_leaf_has_a_valid_invocation`
/// fails when a verb is added to clap without a row here, or the reverse.
const LEAVES: &[(&str, &[&str])] = &[
    ("status", &[]),
    ("sync", &[]),
    ("home", &[]),
    (
        "list",
        &["movies", "--unwatched", "--favorites", "--sort", "title"],
    ),
    ("search", &["blade", "runner", "--seerr", "--limit", "5"]),
    ("show", &["abc"]),
    ("segments", &["abc"]),
    ("person", &["Denis", "Villeneuve"]),
    ("studio", &["Ghibli"]),
    (
        "room-filter",
        &[
            "--unwatched-by",
            "arav,sam",
            "--max-mins",
            "120",
            "--exclude-anime",
            "--include-shows",
        ],
    ),
    (
        "play",
        &["abc", "--at", "120", "--audio", "2", "--sub", "4"],
    ),
    ("pause", &[]),
    ("resume", &[]),
    ("toggle", &[]),
    ("stop", &[]),
    ("next", &[]),
    ("seek", &["125"]),
    ("rewind-line", &[]),
    ("forward-line", &[]),
    ("tracks list", &[]),
    ("tracks decide", &["abc"]),
    ("tracks audio", &["2", "--item-id", "abc"]),
    ("tracks sub", &["3", "--item-id", "abc"]),
    ("tracks secondary-sub", &["4"]),
    ("tracks sub-delay", &["0.5", "--item-id", "abc"]),
    ("audio-devices", &[]),
    ("audio-devices list", &[]),
    ("audio-devices set", &["pipewire/hdmi"]),
    ("queue list", &[]),
    ("queue add", &["abc"]),
    ("queue remove", &["7"]),
    ("queue clear", &[]),
    ("queue next", &[]),
    ("download season", &["Frieren", "1"]),
    ("download list", &[]),
    ("download add", &["abc"]),
    ("download remove", &["abc"]),
    (
        "clip",
        &[
            "--item",
            "abc",
            "--start",
            "1.5",
            "--end",
            "9",
            "--burn-subs",
            "--zipline",
        ],
    ),
    ("sessions", &["--controllable"]),
    ("cast tv volume", &["40"]),
    (
        "cast tv play",
        &["abc", "--at", "120", "--audio", "2", "--sub", "4"],
    ),
    ("cast tv pause", &[]),
    ("cast tv unpause", &[]),
    ("cast tv stop", &[]),
    ("cast tv seek", &["90"]),
    ("cast tv message", &["hello", "dinner is ready"]),
    ("syncplay list", &[]),
    ("syncplay create", &["movie night"]),
    ("syncplay join", &["group"]),
    ("syncplay leave", &[]),
    ("syncplay play", &[]),
    ("syncplay pause", &[]),
    ("syncplay seek", &["90"]),
    ("discover", &["trending"]),
    ("seerr status", &[]),
    ("seerr search", &["dune", "part", "two", "--page", "2"]),
    ("seerr show", &["movie", "693134"]),
    ("seerr requests", &["--filter", "pending", "--take", "10"]),
    (
        "seerr request",
        &["tv", "94997", "--seasons", "1,2,3", "--profile", "Cinema"],
    ),
    ("seerr cancel", &["91"]),
    ("played", &["abc", "--unwatched"]),
    ("favorite", &["abc", "--remove"]),
    ("stats", &[]),
    ("screenshot", &["--with-subs", "--zipline"]),
    ("shader", &["anime4k-a"]),
    ("tone-map", &["bt.2446a"]),
    ("bazarr search", &["abc"]),
    ("mal", &["--dry-run"]),
    ("admin overview", &[]),
    ("admin scan", &[]),
    ("admin tasks", &[]),
    ("admin task-run", &["task"]),
    ("admin task-stop", &["task"]),
    ("admin users", &[]),
    ("admin user-create", &["sam", "example"]),
    ("admin user-delete", &["user"]),
    (
        "admin user-policy",
        &[
            "user",
            "--admin",
            "false",
            "--disabled",
            "false",
            "--video-transcoding",
            "true",
            "--remote-access",
            "true",
        ],
    ),
    ("admin api-keys", &["--reveal"]),
    ("admin user-password", &["user", "example"]),
    ("admin key-create", &["runefin"]),
    ("admin key-revoke", &["key"]),
    ("admin plugins", &[]),
    ("admin logs", &[]),
    ("admin log-read", &["log.txt", "--tail", "50"]),
    (
        "admin identify",
        &["--item-type", "Series", "--year", "2023", "Frieren"],
    ),
    ("admin refresh-item", &["abc"]),
    ("open", &["runefin://item/abc", "--launch"]),
];

/// Runnable command paths: those with no subcommands, or an optional one.
fn leaf_paths(cmd: &clap::Command, prefix: &str, out: &mut BTreeSet<String>) {
    for sub in cmd.get_subcommands() {
        let path = format!("{prefix} {}", sub.get_name()).trim().to_string();
        if !sub.has_subcommands() || !sub.is_subcommand_required_set() {
            out.insert(path.clone());
        }
        leaf_paths(sub, &path, out);
    }
}

fn matched_path(args: &[&str]) -> String {
    let argv = std::iter::once("runefin").chain(args.iter().copied());
    let matches = Cli::command()
        .try_get_matches_from(argv)
        .unwrap_or_else(|e| panic!("{args:?} should parse: {e}"));
    let (mut path, mut at) = (Vec::new(), &matches);
    while let Some((name, sub)) = at.subcommand() {
        path.push(name.to_string());
        at = sub;
    }
    path.join(" ")
}

#[test]
fn every_leaf_has_a_valid_invocation() {
    let mut defined = BTreeSet::new();
    leaf_paths(&Cli::command(), "", &mut defined);

    let mut covered = BTreeSet::new();
    for (verb, rest) in LEAVES {
        let args: Vec<&str> = verb.split(' ').chain(rest.iter().copied()).collect();
        let path = matched_path(&args);
        assert_eq!(path, verb.replace("cast tv ", "cast "), "{args:?}");
        assert!(covered.insert(path), "duplicate row for {verb}");
        // Typed parsing too, with global flags on either side of the verb.
        accepts(&args);
        accepts(&[&["--json"], &args[..]].concat());
        accepts(&[&args[..], &["--json", "--daemon", "http://127.0.0.1:1"]].concat());
    }

    let missing: Vec<_> = defined.difference(&covered).collect();
    let stale: Vec<_> = covered.difference(&defined).collect();
    assert!(missing.is_empty(), "leaves without a row: {missing:?}");
    assert!(stale.is_empty(), "rows without a leaf: {stale:?}");
}

#[test]
fn verbs_reject_missing_arguments() {
    for args in [
        &["play"][..],
        &["seek"],
        &["played"],
        &["favorite"],
        &["segments"],
        &["shader"],
        &["tone-map"],
        &["open"],
        &["tracks"],
        &["bazarr"],
        &["bazarr", "search"],
        &["cast", "tv"],
        &["cast", "tv", "volume"],
        &["cast", "tv", "play"],
        &["cast", "tv", "message", "header"],
        &["download", "season"],
        &["download", "season", "Frieren"],
        &["admin", "user-password", "user"],
        &["seerr"],
        &["seerr", "search"],
        &["seerr", "show"],
        &["seerr", "show", "movie"],
        &["seerr", "request"],
        &["seerr", "request", "movie"],
        &["seerr", "cancel"],
        &["seerr", "requests", "--take"],
    ] {
        rejects(args);
    }
}

#[test]
fn segments_takes_one_id_and_list_accepts_favorites() {
    accepts(&["segments", "abc"]);
    accepts(&["segments", "abc", "--json"]);
    rejects(&["segments", "abc", "extra"]);
    accepts(&["list", "movies", "--favorites"]);
    accepts(&["list", "movies", "--favorites", "--json"]);
    rejects(&["list", "movies", "--favorites=maybe"]);
}

#[test]
fn shader_and_tone_map_validate_their_choices() {
    for preset in ["reference", "anime4k-a", "anime4k-b", "anime4k-c"] {
        accepts(&["shader", preset]);
        accepts(&["shader", preset, "--json"]);
    }
    for curve in ["auto", "bt.2446a", "spline", "reinhard", "clip"] {
        accepts(&["tone-map", curve]);
        accepts(&["tone-map", curve, "--json"]);
    }
    for bad in ["bogus", "anime4k_a", "anime4k-d", ""] {
        rejects(&["shader", bad]);
    }
    for bad in ["bogus", "bt2446a", "bt.2446-a", ""] {
        rejects(&["tone-map", bad]);
    }
}

#[test]
fn discover_accepts_an_optional_shelf_selector() {
    accepts(&["discover"]);
    for shelf in ["trending", "movies", "tv", "upcoming"] {
        accepts(&["discover", shelf]);
        accepts(&["discover", shelf, "--json"]);
    }
    rejects(&["discover", "bogus"]);
    rejects(&["discover", "movies", "extra"]);
}

#[test]
fn seerr_show_and_requests_validate_their_choices() {
    for media_type in ["movie", "tv"] {
        accepts(&["seerr", "show", media_type, "693134"]);
        accepts(&["seerr", "request", media_type, "693134"]);
    }
    for filter in ["all", "pending", "approved", "processing", "available"] {
        accepts(&["seerr", "requests", "--filter", filter]);
    }
    rejects(&["seerr", "show", "person", "693134"]);
    rejects(&["seerr", "request", "person", "693134"]);
    rejects(&["seerr", "requests", "--filter", "declined"]);
}

#[test]
fn seerr_positive_ids_are_enforced() {
    for id in ["1", "693134"] {
        accepts(&["seerr", "show", "movie", id]);
        accepts(&["seerr", "request", "movie", id]);
        accepts(&["seerr", "cancel", id]);
    }
    for id in ["0", "-1", "abc", ""] {
        rejects(&["seerr", "show", "movie", id]);
        rejects(&["seerr", "request", "tv", id]);
        rejects(&["seerr", "cancel", id]);
    }
}

#[test]
fn seerr_page_and_take_ranges_are_enforced() {
    for take in ["1", "50", "100", "200"] {
        accepts(&["seerr", "requests", "--take", take]);
    }
    for take in ["0", "201", "-1", "many"] {
        rejects(&["seerr", "requests", "--take", take]);
    }
    for page in ["1", "2", "500"] {
        accepts(&["seerr", "search", "dune", "--page", page]);
    }
    for page in ["0", "501", "-1", "next"] {
        rejects(&["seerr", "search", "dune", "--page", page]);
    }
}

#[test]
fn seerr_seasons_accept_all_or_a_positive_list() {
    accepts(&["seerr", "request", "tv", "94997"]);
    for seasons in ["all", "1", "1,2,3"] {
        accepts(&["seerr", "request", "tv", "94997", "--seasons", seasons]);
    }
    for bad in ["", "0", "1,0", "1,1", "1,,2", "abc", "all,1"] {
        rejects(&["seerr", "request", "tv", "94997", "--seasons", bad]);
    }
}

#[test]
fn seerr_profile_accepts_names_and_numeric_ids() {
    for profile in ["standard", "Cinema", "cInEmA", "8", "9"] {
        accepts(&["seerr", "request", "movie", "693134", "--profile", profile]);
        accepts(&["seerr", "request", "tv", "94997", "--profile", profile]);
    }
}

#[test]
fn status_setters_default_to_on() {
    for (args, flag) in [
        (&["played", "abc"][..], false),
        (&["played", "abc", "--unwatched"], true),
    ] {
        match parse(args).unwrap().command {
            Commands::Played { id, unwatched } => {
                assert_eq!((id.as_str(), unwatched), ("abc", flag))
            }
            _ => panic!("{args:?} parsed as another command"),
        }
    }
    for (args, flag) in [
        (&["favorite", "abc"][..], false),
        (&["favorite", "abc", "--remove"], true),
    ] {
        match parse(args).unwrap().command {
            Commands::Favorite { id, remove } => assert_eq!((id.as_str(), remove), ("abc", flag)),
            _ => panic!("{args:?} parsed as another command"),
        }
    }
}

#[test]
fn side_effects_are_opt_in() {
    assert!(matches!(
        parse(&["screenshot"]).unwrap().command,
        Commands::Screenshot {
            with_subs: false,
            zipline: false
        }
    ));
    assert!(matches!(
        parse(&["mal"]).unwrap().command,
        Commands::Mal {
            apply: false,
            dry_run: false
        }
    ));
    assert!(matches!(
        parse(&["admin", "api-keys"]).unwrap().command,
        Commands::Admin {
            action: AdminCmd::ApiKeys { reveal: false }
        }
    ));
    assert!(matches!(
        parse(&["open", "runefin://admin"]).unwrap().command,
        Commands::Open { launch: false, .. }
    ));
}

#[test]
fn numeric_ranges_are_enforced() {
    for level in ["0", "100"] {
        accepts(&["cast", "tv", "volume", level]);
    }
    for level in ["101", "256", "-1", "loud"] {
        rejects(&["cast", "tv", "volume", level]);
    }
    accepts(&["download", "season", "Frieren", "0"]);
    rejects(&["download", "season", "Frieren", "-1"]);
    rejects(&["download", "season", "Frieren", "one"]);

    for prefix in [&["play", "abc"][..], &["cast", "tv", "play", "abc"]] {
        accepts(&[prefix, &["--sub", "-1"]].concat());
        accepts(&[prefix, &["--sub", "off"]].concat());
        rejects(&[prefix, &["--sub", "-2"]].concat());
        accepts(&[prefix, &["--at", "0"]].concat());
        for at in ["--at=-1", "--at=NaN", "--at=inf"] {
            rejects(&[prefix, &[at]].concat());
        }
    }
    accepts(&["tracks", "sub", "off"]);
    accepts(&["tracks", "secondary-sub", "off"]);
    rejects(&["tracks", "sub", "-2"]);
    rejects(&["tracks", "secondary-sub", "-2"]);
    for bad in ["NaN", "inf", "later"] {
        rejects(&["seek", bad]);
        rejects(&["cast", "tv", "seek", bad]);
        rejects(&["tracks", "sub-delay", bad]);
    }
}

#[test]
fn cast_resume_is_an_alias_for_unpause() {
    assert_eq!(matched_path(&["cast", "tv", "resume"]), "cast unpause");
}

#[test]
fn seek_accepts_signed_and_absolute_values() {
    for value in ["-10", "+15", "125", "-2.5"] {
        match parse(&["seek", value]).map(|c| c.command) {
            Ok(Commands::Seek { target }) => assert_eq!(target, value),
            Ok(_) => panic!("seek {value} parsed as another command"),
            Err(e) => panic!("seek {value} should parse: {e}"),
        }
    }
    accepts(&["cast", "tv", "seek", "-5"]);
    accepts(&["cast", "tv", "seek", "+5"]);
    accepts(&["cast", "tv", "seek", "90"]);
}

#[test]
fn subtitle_off_and_negative_delay_need_no_separator() {
    accepts(&["play", "abc", "--sub", "-1"]);
    accepts(&["tracks", "sub", "-1"]);
    accepts(&["tracks", "secondary-sub", "-1"]);
    accepts(&["tracks", "sub-delay", "-0.5"]);
    accepts(&["tracks", "sub-delay", "-0.5", "--item-id", "abc"]);
}

#[test]
fn unknown_flags_are_not_swallowed_as_values() {
    rejects(&["seek", "--bogus"]);
    rejects(&["tracks", "sub", "--bogus"]);
    rejects(&["tracks", "sub-delay", "--bogus"]);
}

#[test]
fn play_launch_conflicts_with_session() {
    accepts(&["play", "abc", "--launch"]);
    accepts(&["play", "abc", "--session", "tv"]);
    for args in [
        ["play", "abc", "--launch", "--session", "tv"],
        ["play", "abc", "--session", "tv", "--launch"],
    ] {
        let kind = parse(&args).err().map(|e| e.kind());
        assert_eq!(kind, Some(ErrorKind::ArgumentConflict), "{args:?}");
    }
}

#[test]
fn sessions_accepts_controllable() {
    accepts(&["sessions"]);
    accepts(&["sessions", "--controllable"]);
    accepts(&["sessions", "--controllable", "--json"]);
}

#[test]
fn mal_flags_are_mutually_exclusive() {
    let root = Cli::command();
    let mal = root.find_subcommand("mal").expect("mal subcommand");
    let flags: Vec<String> = mal
        .get_arguments()
        .filter(|a| matches!(a.get_action(), ArgAction::SetTrue))
        .filter_map(|a| a.get_long())
        .filter(|name| *name != "json")
        .map(|name| format!("--{name}"))
        .collect();
    assert!(flags.iter().any(|f| f == "--apply"), "{flags:?}");
    assert!(flags.len() >= 2, "need modes to exclude: {flags:?}");

    for (i, a) in flags.iter().enumerate() {
        accepts(&["mal", a]);
        for b in &flags[i + 1..] {
            let kind = parse(&["mal", a, b]).err().map(|e| e.kind());
            assert_eq!(kind, Some(ErrorKind::ArgumentConflict), "{a} {b}");
        }
    }
}

#[test]
fn session_full_id_beats_device_name() {
    let sessions = [
        session("other", "arav", "Web", "s1", true),
        session("s1", "sam", "Android TV", "Living Room", true),
    ];
    assert_eq!(resolve_session(&sessions, "s1").unwrap(), "s1");
}

#[test]
fn session_resolves_device_user_and_words() {
    let sessions = [
        session("s1", "sam", "Android TV", "Living Room", true),
        session("s2", "arav", "Jellyfin Web", "Firefox", true),
    ];
    for (target, id) in [
        ("Living Room", "s1"),
        ("living room", "s1"),
        ("  Firefox  ", "s2"),
        ("arav", "s2"),
        ("room sam", "s1"),
        ("ARAV web", "s2"),
    ] {
        assert_eq!(resolve_session(&sessions, target).unwrap(), id, "{target}");
    }
}

#[test]
fn session_exact_device_beats_partial_match() {
    let sessions = [
        session("s1", "sam", "Android", "TV", true),
        session("s2", "sam", "Android", "Bedroom TV", true),
    ];
    assert_eq!(resolve_session(&sessions, "TV").unwrap(), "s1");
}

#[test]
fn session_rejects_blank_missing_and_empty() {
    let sessions = [session("s1", "sam", "Android TV", "Living Room", true)];
    for target in ["", "   ", "kitchen", "living kitchen"] {
        assert!(resolve_session(&sessions, target).is_err(), "{target:?}");
    }
    assert!(resolve_session(&[], "s1").is_err());
}

#[test]
fn session_ambiguity_is_not_broken_by_playback() {
    let mut playing = session("s1", "sam", "Android", "TV", true);
    playing.now_playing_id = Some("movie".into());
    let sessions = [playing, session("s2", "arav", "Android", "TV", true)];
    assert!(resolve_session(&sessions, "TV").is_err());
}

#[test]
fn session_uses_only_controllable_match() {
    let sessions = [
        session("s1", "sam", "Android", "TV", false),
        session("s2", "arav", "Android", "TV", true),
    ];
    assert_eq!(resolve_session(&sessions, "TV").unwrap(), "s2");
}

#[test]
fn uncontrollable_exact_match_is_never_retargeted() {
    let sessions = [
        session("s1", "sam", "Android", "TV", false),
        session("s2", "arav", "Android", "Bedroom TV", true),
    ];
    assert!(resolve_session(&sessions, "s1").is_err());
    assert!(resolve_session(&sessions, "TV").is_err());
}

#[test]
fn mask_keys_removes_every_nested_token() {
    let mut value = json!({
        "access_token": "raw-secret-root",
        "api_keys": [
            { "app_name": "runefin", "access_token": "raw-secret-list" },
            { "nested": { "deep": [{ "access_token": "raw-secret-deep" }] } }
        ],
        "count": 2,
        "enabled": true
    });
    mask_keys(&mut value);
    let out = value.to_string();
    assert!(!out.contains("raw-secret"), "token leaked: {out}");
    assert_eq!(value["api_keys"][0]["app_name"], "runefin");
    assert_eq!(value["count"], 2);
    assert_eq!(value["enabled"], true);
}

#[test]
fn mask_keys_handles_root_arrays_and_short_tokens() {
    let mut value = json!([{ "access_token": "zq7" }, { "access_token": "\u{e9}\u{e8}\u{ea}" }]);
    mask_keys(&mut value);
    let out = value.to_string();
    assert!(!out.contains("zq7"), "short token leaked: {out}");
    assert!(!out.contains("\u{e9}\u{e8}\u{ea}"), "token leaked: {out}");
}

#[test]
fn mask_keys_leaves_other_values_alone() {
    for original in [
        json!(null),
        json!("text"),
        json!({ "name": "x", "list": [1, null] }),
    ] {
        let mut value = original.clone();
        mask_keys(&mut value);
        assert_eq!(value, original);
    }
}

#[test]
fn deeplinks_map_to_commands() {
    let play = parse_deeplink("runefin://play/abc123?at=120.5").unwrap();
    assert_eq!(play["cmd"], "play");
    assert_eq!(play["item_id"], "abc123");
    assert_eq!(play["start_secs"].as_f64(), Some(120.5));

    let play = parse_deeplink("runefin://play/abc123").unwrap();
    assert_eq!(play["cmd"], "play");
    assert!(play["start_secs"].is_null());

    let play = parse_deeplink("runefin://play/abc123?at=0").unwrap();
    assert_eq!(play["start_secs"].as_f64(), Some(0.0));

    let item = parse_deeplink("runefin://item/abc123").unwrap();
    assert_eq!(item["cmd"], "navigate");
    assert_eq!(item["route"], "detail");
    assert_eq!(item["item_id"], "abc123");

    let admin = parse_deeplink("runefin://admin").unwrap();
    assert_eq!(admin["cmd"], "navigate");
    assert_eq!(admin["route"], "admin");
}

#[test]
fn deeplinks_reject_anything_unexpected() {
    for uri in [
        "",
        "play/abc",
        "https://play/abc",
        "runefin://",
        "runefin://unknown/abc",
        "runefin://play",
        "runefin://play/",
        "runefin://item/",
        "runefin://play/abc/extra",
        "runefin://item/abc/extra",
        "runefin://admin/users",
        "runefin://play/abc%2Fdef",
        "runefin://user:pass@play/abc",
        "runefin://play:80/abc",
        "runefin://play/abc#frag",
        "runefin://play/abc?at=",
        "runefin://play/abc?at=soon",
        "runefin://play/abc?at=-1",
        "runefin://play/abc?at=NaN",
        "runefin://play/abc?at=inf",
        "runefin://play/abc?at=1&at=2",
        "runefin://play/abc?other=1",
        "runefin://item/abc?at=1",
        "runefin://admin?at=1",
    ] {
        assert!(parse_deeplink(uri).is_err(), "{uri:?} should be rejected");
    }
}
