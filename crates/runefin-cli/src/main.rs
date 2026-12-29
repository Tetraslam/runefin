use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use runefin_core::config::{Config, ShaderPreset, ToneMapping};
use runefin_core::models::{format_duration, format_runtime_short};

mod api;
mod control;
mod format;
use format::Page;
mod power;
mod resolve;
mod seerr;
#[cfg(test)]
mod tests;
use api::Api;
use resolve::{finite, nonnegative, parse_deeplink, resolve_item, seek, subtitle};

#[derive(Parser)]
#[command(
    name = "runefin",
    about = "Agent-native CLI & remote control for Runefin and Jellyfin (via runefind)",
    version
)]
struct Cli {
    /// Emit machine-readable JSON output for every command
    #[arg(long, global = true)]
    json: bool,

    /// Override `runefind` daemon base URL (default: http://127.0.0.1:7878)
    #[arg(long, global = true, env = "RUNEFIN_DAEMON_URL")]
    daemon: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Daemon health, sync status, and active playback snapshot
    Status,
    /// Trigger an immediate Jellyfin catalog sync into runefind SQLite
    Sync,
    /// Show Home shelves (hero, continue watching, next up, queue)
    Home {
        #[arg(long)]
        compact: bool,
    },
    /// List libraries or items inside a library
    List {
        /// Library name/id (`movies`, `shows`, `youtube`) or `continue`, `next-up`, `recent`
        #[arg(default_value = "continue")]
        target: String,
        #[arg(long)]
        unwatched: bool,
        /// Only show items marked as favorites
        #[arg(long)]
        favorites: bool,
        #[arg(long,value_parser=["title","recent","date","year","runtime"])]
        sort: Option<String>,
        #[command(flatten)]
        page: Page,
    },
    /// List detected intro, outro, recap, preview, and sponsor segments for an item
    Segments {
        #[arg(value_parser=nonblank)]
        id: String,
    },
    /// Instant local FTS5 search (and optional live Seerr search)
    Search {
        #[arg(required=true,value_parser=nonblank)]
        query: Vec<String>,
        #[arg(long)]
        seerr: bool,
        #[command(flatten)]
        page: Page,
    },
    /// Browse Seerr Discover shelves (full bundle or one shelf)
    Discover {
        /// Project one shelf: `trending`, `movies`, `tv`, or `upcoming`
        #[arg(value_parser=["trending","movies","tv","upcoming"])]
        shelf: Option<String>,
        /// Bypass the daemon's Discover shelf cache
        #[arg(long)]
        refresh: bool,
    },
    /// Show full item metadata, streams, chapters, credits, and track decision
    Show {
        id: String,
        #[arg(long)]
        all: bool,
    },
    /// Find every movie/show in the library featuring a person (director, actor, composer)
    Person {
        #[arg(required=true,value_parser=nonblank)]
        name: Vec<String>,
        #[command(flatten)]
        page: Page,
    },
    /// Find every movie/show by a studio
    Studio {
        #[arg(required=true,value_parser=nonblank)]
        name: Vec<String>,
        #[command(flatten)]
        page: Page,
    },
    /// Switch the active playback video shader preset
    Shader {
        #[arg(value_parser=["reference","anime4k-a","anime4k-b","anime4k-c"])]
        preset: String,
    },
    /// Switch the HDR tone-mapping curve
    ToneMap {
        #[arg(value_parser=["auto","bt.2446a","spline","reinhard","clip"])]
        mode: String,
    },
    /// Filter movies/shows for a room watch-night (unwatched by you + named friends)
    RoomFilter {
        /// Comma-separated Jellyfin usernames who also shouldn't have seen it (e.g. arav)
        #[arg(long, visible_alias = "users", value_delimiter = ',')]
        unwatched_by: Vec<String>,
        #[arg(long)]
        max_mins: Option<f64>,
        #[arg(long)]
        exclude_anime: bool,
        #[arg(long)]
        include_shows: bool,
        #[command(flatten)]
        page: Page,
    },
    /// Play an item (by exact ID or search query) on local Runefin or a remote Jellyfin session
    Play {
        #[arg(required = true,value_parser=nonblank)]
        target: Vec<String>,
        /// Start runefin-app if disconnected (local playback only)
        #[arg(long, conflicts_with = "session")]
        launch: bool,
        #[arg(long,value_parser=nonnegative)]
        at: Option<f64>,
        #[arg(long, value_parser=clap::value_parser!(i32).range(0..))]
        audio: Option<i32>,
        #[arg(long,allow_negative_numbers=true,value_parser=subtitle)]
        sub: Option<i32>,
        /// Target a remote session by ID, device, client or username instead of local Runefin
        #[arg(long,value_parser=nonblank)]
        session: Option<String>,
    },
    /// Pause active playback
    Pause,
    /// Resume active playback
    Resume,
    /// Toggle play/pause
    Toggle,
    /// Stop active playback
    Stop,
    /// Advance to next item in queue or next episode
    Next,
    /// Seek to absolute seconds or relative offset (e.g. `+15`, `-10`, `125`)
    Seek {
        #[arg(allow_negative_numbers=true,value_parser=seek)]
        target: String,
    },
    /// Line-accurate subtitle rewind (jump to start of previous subtitle cue)
    RewindLine,
    /// Line-accurate subtitle forward (jump to start of next subtitle cue)
    ForwardLine,
    /// Inspect or override audio/subtitle tracks and run the pplx-decider track brain
    Tracks {
        #[command(subcommand)]
        action: TrackCmd,
    },
    /// List or switch PipeWire/mpv audio output devices
    AudioDevices {
        #[command(subcommand)]
        action: Option<AudioDevCmd>,
    },
    /// Manage the cross-library "Tonight" playback queue
    Queue {
        #[command(subcommand)]
        action: QueueCmd,
    },
    /// Manage offline downloads & local cache
    Download {
        #[command(subcommand)]
        action: DownloadCmd,
    },
    /// Export an A->B clip via ffmpeg (and optionally upload to Zipline)
    Clip {
        #[arg(long)]
        item: String,
        #[arg(long,value_parser=nonnegative)]
        start: f64,
        #[arg(long,value_parser=nonnegative)]
        end: f64,
        #[arg(long)]
        burn_subs: bool,
        #[arg(long)]
        zipline: bool,
    },
    /// List all active Jellyfin sessions (laptop, TV, friends)
    Sessions {
        #[arg(long)]
        controllable: bool,
    },
    /// Control any remote Jellyfin session (TV, web, mobile)
    Cast {
        target: String,
        #[command(subcommand)]
        action: CastCmd,
    },
    /// Jellyfin SyncPlay group control
    Syncplay {
        #[command(subcommand)]
        action: SyncplayCmd,
    },
    /// Search and request missing movies/shows via Seerr
    Seerr {
        #[command(subcommand)]
        action: SeerrCmd,
    },
    /// Set watched status
    Played {
        id: String,
        #[arg(long)]
        unwatched: bool,
    },
    /// Set favorite status
    Favorite {
        id: String,
        #[arg(long)]
        remove: bool,
    },
    /// Library counts and live player statistics
    Stats,
    /// Request a video frame from runefin-app
    Screenshot {
        #[arg(long)]
        with_subs: bool,
        #[arg(long)]
        zipline: bool,
    },
    /// Request subtitles from Bazarr
    Bazarr {
        #[command(subcommand)]
        action: BazarrCmd,
    },
    /// Fetch MAL data, preview changes (--dry-run), or write them (--apply)
    Mal {
        #[arg(long)]
        apply: bool,
        #[arg(long, conflicts_with = "apply")]
        dry_run: bool,
    },
    /// Full Jellyfin server admin controls (overview, scan, tasks, users, api-keys, identify, plugins, logs)
    Admin {
        #[command(subcommand)]
        action: AdminCmd,
    },
    /// Open a `runefin://` deeplink (`runefin://play/<id>?at=120`, `runefin://item/<id>`, `runefin://admin`)
    Open {
        uri: String,
        #[arg(long)]
        launch: bool,
    },
}

#[derive(Subcommand)]
enum BazarrCmd {
    Search { item_id: String },
}

#[derive(Subcommand)]
enum TrackCmd {
    /// Live mpv track IDs and selections
    List,
    /// Ask pplx-decider / cached track brain for an item's ideal audio + sub tracks
    Decide { item_id: String },
    /// Switch active audio track (and optionally save per-series)
    Audio {
        index: i32,
        #[arg(long)]
        item_id: Option<String>,
    },
    /// Switch active subtitle track (`-1` for off)
    Sub {
        #[arg(allow_negative_numbers=true,value_parser=subtitle)]
        index: i32,
        #[arg(long)]
        item_id: Option<String>,
    },
    /// Switch secondary dual-subtitle track (`-1` for off)
    SecondarySub {
        #[arg(allow_negative_numbers=true,value_parser=subtitle)]
        index: i32,
    },
    /// Set subtitle delay in seconds (saved per episode)
    SubDelay {
        #[arg(allow_negative_numbers=true,value_parser=finite)]
        secs: f64,
        #[arg(long)]
        item_id: Option<String>,
    },
}

#[derive(Subcommand)]
enum AudioDevCmd {
    List,
    Set { device: String },
}

#[derive(Subcommand)]
enum QueueCmd {
    List,
    Add { item_id: String },
    Remove { entry_id: i64 },
    Clear,
    Next,
}

#[derive(Subcommand)]
enum DownloadCmd {
    /// Queue all episodes of a season (0 for specials)
    Season {
        series: String,
        #[arg(value_parser=clap::value_parser!(i32).range(0..))]
        season_number: i32,
    },
    List,
    Add {
        item_id: String,
    },
    Remove {
        item_id: String,
    },
}

#[derive(Subcommand)]
enum CastCmd {
    Volume {
        #[arg(value_parser=clap::value_parser!(u8).range(0..=100))]
        level: u8,
    },
    Play {
        item_id: String,
        #[arg(long,value_parser=nonnegative)]
        at: Option<f64>,
        #[arg(long, value_parser=clap::value_parser!(i32).range(0..))]
        audio: Option<i32>,
        #[arg(long,allow_negative_numbers=true,value_parser=subtitle)]
        sub: Option<i32>,
    },
    Pause,
    #[command(alias = "resume")]
    Unpause,
    Stop,
    Seek {
        #[arg(allow_negative_numbers=true,value_parser=seek)]
        secs: String,
    },
    Message {
        header: String,
        text: String,
    },
}

#[derive(Subcommand)]
enum SyncplayCmd {
    List,
    Create {
        name: String,
    },
    Join {
        group_id: String,
    },
    Leave,
    Play,
    Pause,
    Seek {
        #[arg(value_parser=nonnegative)]
        secs: f64,
    },
}

#[derive(Subcommand)]
enum SeerrCmd {
    /// Show Seerr connection source, version, and account link status
    Status,
    /// Search Seerr's TMDB catalog
    Search {
        #[arg(required=true,value_parser=nonblank)]
        query: Vec<String>,
        #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u32).range(1..=500))]
        page: u32,
    },
    /// Show a movie or TV detail with similar titles, requests, and profiles
    Show {
        #[arg(value_parser=["movie","tv"])]
        media_type: String,
        #[arg(value_parser=clap::value_parser!(i64).range(1..))]
        tmdb_id: i64,
    },
    /// List Seerr requests, newest first
    Requests {
        #[arg(long,default_value="all",value_parser=["all","pending","approved","processing","available"])]
        filter: String,
        #[arg(long,default_value_t=200,value_parser=clap::value_parser!(u32).range(1..=200))]
        take: u32,
    },
    /// Request a movie or TV show
    Request {
        #[arg(value_parser=["movie","tv"])]
        media_type: String,
        #[arg(value_parser=clap::value_parser!(i64).range(1..))]
        tmdb_id: i64,
        /// TV seasons: `all` missing regular seasons (default) or numbers like `1,2`
        #[arg(long,value_parser=seerr::parse_seasons)]
        seasons: Option<seerr::Seasons>,
        /// Profile by exact case-insensitive name or numeric ID
        #[arg(long,value_parser=nonblank)]
        profile: Option<String>,
    },
    /// Cancel one of your removable pending or approved Seerr requests
    Cancel {
        #[arg(value_parser=clap::value_parser!(i64).range(1..))]
        request_id: i64,
    },
}

#[derive(Subcommand)]
enum AdminCmd {
    /// Server info, active streams (flagging transcodes), libraries, tasks, users
    Overview,
    /// Trigger full Jellyfin library scan
    Scan,
    /// List scheduled tasks
    Tasks,
    /// Run a scheduled task by ID
    TaskRun { task_id: String },
    /// Stop a running scheduled task
    TaskStop { task_id: String },
    /// List Jellyfin users
    Users,
    /// Create a new Jellyfin user
    UserCreate { name: String, password: String },
    /// Delete a Jellyfin user
    UserDelete { user_id: String },
    /// Update user policy flags
    UserPolicy {
        user_id: String,
        #[arg(long)]
        admin: Option<bool>,
        #[arg(long)]
        disabled: Option<bool>,
        #[arg(long)]
        video_transcoding: Option<bool>,
        #[arg(long)]
        remote_access: Option<bool>,
    },
    /// List API keys
    ApiKeys {
        /// Print full access tokens, including in JSON
        #[arg(long)]
        reveal: bool,
    },
    /// Reset a Jellyfin user password
    UserPassword { user_id: String, password: String },
    /// Create a new API key
    KeyCreate { app_name: String },
    /// Revoke an API key
    KeyRevoke { key: String },
    /// List installed plugins
    Plugins,
    /// List server log files
    Logs,
    /// Read the tail of a server log file
    LogRead {
        name: String,
        #[arg(long, default_value_t = 120)]
        tail: usize,
    },
    /// Search TMDb/OMDb metadata candidates to fix a mismatch
    Identify {
        #[arg(long, default_value = "Movie")]
        item_type: String,
        name: Vec<String>,
        #[arg(long)]
        year: Option<i32>,
    },
    /// Refresh metadata & images for a specific item
    RefreshItem { item_id: String },
}

fn emit(json_mode: bool, val: &Value, human: impl FnOnce(&Value)) {
    if json_mode {
        println!("{}", serde_json::to_string_pretty(val).unwrap_or_default());
    } else {
        human(val);
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    // Allow piping `runefin ... | head` without Rust broken-pipe panics.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) if !err.use_stderr() => err.exit(),
        Err(err) => {
            let args: Vec<_> = std::env::args_os().take_while(|a| a != "--").collect();
            let sensitive = args
                .iter()
                .any(|a| a == "user-password" || a == "user-create" || a == "key-revoke");
            let message = if sensitive {
                "invalid admin arguments; see --help".to_owned()
            } else {
                err.to_string()
            };
            report_error(
                args.iter().any(|a| a == "--json"),
                "invalid_arguments",
                &message,
                None,
            );
            return ExitCode::from(2);
        }
    };
    let j = cli.json;
    if matches!(&cli.command, Commands::Clip {start,end,..} if start>=end) {
        report_error(
            j,
            "invalid_arguments",
            "--start must be less than --end",
            None,
        );
        return ExitCode::from(2);
    }
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let status = error
                .downcast_ref::<reqwest::StatusCode>()
                .map(|s| s.as_u16());
            report_error(
                j,
                if status.is_some() {
                    "http_error"
                } else {
                    "command_failed"
                },
                &error.to_string(),
                status,
            );
            ExitCode::FAILURE
        }
    }
}

fn nonblank(raw: &str) -> Result<String> {
    anyhow::ensure!(!raw.trim().is_empty(), "expected nonblank text");
    Ok(raw.to_owned())
}

fn report_error(j: bool, code: &str, message: &str, status: Option<u16>) {
    let message = runefin_core::sanitize_url_secrets(message);
    if j {
        eprintln!(
            "{}",
            json!({"error":{"code":code,"message":message,"status":status,"retryable":false}})
        );
    } else {
        // clap's messages already start with the prefix.
        let message = message.strip_prefix("error: ").unwrap_or(&message);
        eprintln!("error: {}", message.trim_end());
    }
}

async fn run(cli: Cli) -> Result<()> {
    let cfg = Config::load_or_default();
    let base = cli.daemon.unwrap_or_else(|| cfg.daemon_base_url());
    let api = Api::new(base)?;
    let j = cli.json;

    match cli.command {
        Commands::Status => {
            let mut health = api.get("/health").await?;
            let mut playback = api.get("/playback").await?;
            anyhow::ensure!(playback["active"].is_boolean(), "invalid playback snapshot");
            // Older daemons omit this. Report null rather than guess.
            if let Some(map) = health.as_object_mut() {
                map.entry("ui_connected").or_insert(Value::Null);
            }
            let disconnected = health["ui_connected"] == false;
            playback["stale"] =
                json!(playback["active"] == true && (disconnected || power::stale(&playback)));
            if playback["stale"] == true {
                playback["active"] = json!(false);
            }
            let combined = json!({ "health": health, "playback": playback });
            emit(j, &combined, |v| {
                let ok = v["health"]["ok"].as_bool().unwrap_or(false);
                println!("runefind: {}", if ok { "running" } else { "down" });
                let health = &v["health"];
                println!(
                    "jellyfin configured: {} · last sync (epoch ms): {}",
                    health["jellyfin_configured"], health["last_sync_epoch_ms"]
                );
                println!(
                    "ui: {}",
                    match health["ui_connected"].as_bool() {
                        Some(true) => "connected",
                        Some(false) => "disconnected",
                        None => "unknown (runefind does not report it)",
                    }
                );
                let pb = &v["playback"];
                if pb["stale"] == true {
                    println!("playback: stale snapshot; player activity unknown");
                    return;
                }
                if pb["active"].as_bool().unwrap_or(false) {
                    let pos = pb["position_secs"].as_f64().unwrap_or(0.0);
                    let dur = pb["duration_secs"].as_f64().unwrap_or(0.0);
                    let state = if pb["paused"].as_bool().unwrap_or(false) {
                        "paused"
                    } else {
                        "playing"
                    };
                    println!(
                        "playback: {state} · {} ({} / {}) · {} · {}us gpu",
                        pb["title"].as_str().unwrap_or(""),
                        format_duration(pos),
                        format_duration(dur),
                        pb["backend"].as_str().unwrap_or(""),
                        pb["gpu_pass_us"].as_u64().unwrap_or(0),
                    );
                } else {
                    println!("playback: idle");
                }
            });
        }
        Commands::Sync => {
            let res = api.post("/sync", json!({})).await?;
            emit(j, &res, |v| {
                println!("synced {} items", v["synced_items"].as_u64().unwrap_or(0));
            });
        }
        Commands::Home { compact } => {
            let mut res = api.get("/home").await?;
            if compact {
                format::compact(&mut res["hero"]);
                for key in ["continue_watching", "next_up", "recently_added"] {
                    Page {
                        compact: true,
                        ..Default::default()
                    }
                    .apply(&mut res[key])?;
                }
            }
            emit(j, &res, |v| {
                if let Some(h) = v.get("hero").filter(|h| !h.is_null()) {
                    println!(
                        "hero: {} [{}]",
                        h["name"].as_str().unwrap_or(""),
                        h["id"].as_str().unwrap_or("")
                    );
                }
                if let Some(entries) = v["queue"].as_array().filter(|a| !a.is_empty()) {
                    println!("\nqueue:");
                    for entry in entries {
                        println!(
                            "  #{}  {}  {}",
                            entry["id"],
                            entry["item_id"].as_str().unwrap_or_default(),
                            entry["title"].as_str().unwrap_or_default()
                        );
                    }
                }
                for (label, key) in [
                    ("continue watching", "continue_watching"),
                    ("next up", "next_up"),
                    ("recently added", "recently_added"),
                ] {
                    if let Some(arr) = v[key].as_array().filter(|a| !a.is_empty()) {
                        println!("\n{label}:");
                        for it in arr.iter().take(8) {
                            println!(
                                "  {}  {}  {}",
                                it["id"].as_str().unwrap_or(""),
                                it["series_name"]
                                    .as_str()
                                    .map(|s| format!("{s} — "))
                                    .unwrap_or_default(),
                                it["name"].as_str().unwrap_or("")
                            );
                        }
                    }
                }
            });
        }
        Commands::List {
            target,
            unwatched,
            favorites,
            sort,
            page,
        } => {
            let lower = target.to_ascii_lowercase();
            if matches!(lower.as_str(), "continue" | "next-up" | "recent") {
                let home = api.get("/home").await?;
                let key = match lower.as_str() {
                    "continue" => "continue_watching",
                    "next-up" => "next_up",
                    _ => "recently_added",
                };
                let mut arr = home[key].clone();
                format::shelf(&mut arr, unwatched, favorites, sort.as_deref())?;
                page.apply(&mut arr)?;
                emit(j, &arr, print_items_table);
            } else {
                let libs = api.get("/libraries").await?;
                let lib_id = libs
                    .as_array()
                    .and_then(|a| {
                        a.iter().find(|l| {
                            l["id"].as_str() == Some(target.as_str())
                                || l["name"]
                                    .as_str()
                                    .is_some_and(|n| n.eq_ignore_ascii_case(&target))
                                || l["collection_type"]
                                    .as_str()
                                    .is_some_and(|c| c.eq_ignore_ascii_case(&target))
                        })
                    })
                    .and_then(|l| l["id"].as_str())
                    .map(ToString::to_string)
                    .with_context(|| format!("library '{target}' not found"))?;
                let mut path = format!(
                    "/libraries/{}/items?unwatched={}&sort={}",
                    urlencoding::encode(&lib_id),
                    unwatched,
                    sort.as_deref().unwrap_or("title")
                );
                if favorites {
                    path.push_str("&favorites=true");
                }
                let mut items = api.get(&path).await?;
                page.apply(&mut items)?;
                emit(j, &items, print_items_table);
            }
        }
        Commands::Segments { id } => {
            let res = api
                .get(&format!("/items/{}/segments", urlencoding::encode(&id)))
                .await?;
            let rows = res.as_array().context("invalid segment list")?;
            emit(j, &res, |_| format::segments(rows));
        }
        Commands::Search {
            query,
            seerr,
            mut page,
        } => {
            let limit = u64::from(page.offset) + u64::from(*page.limit.get_or_insert(25));
            let q = query.join(" ");
            let path = format!(
                "/search?q={}&limit={}&seerr={}",
                urlencoding::encode(&q),
                limit,
                seerr
            );
            let mut res = api.get(&path).await?;
            page.apply(&mut res["local"])?;
            emit(j, &res, |v| {
                if let Some(local) = v["local"].as_array() {
                    println!("local ({}):", local.len());
                    print_items_table(&Value::Array(local.clone()));
                }
                if let Some(err) = v["seerr_error"].as_str().filter(|err| !err.is_empty()) {
                    println!(
                        "\nseerr unavailable: {}",
                        err.trim().replace(char::is_control, " ")
                    );
                } else if seerr && let Some(rows) = v["seerr"].as_array() {
                    println!("\nseerr ({}):", rows.len());
                    format::seerr_cards(&v["seerr"]);
                }
            });
        }
        Commands::Discover { shelf, refresh } => {
            let res = api
                .get(if refresh {
                    "/seerr/discover?refresh=1"
                } else {
                    "/seerr/discover"
                })
                .await?;
            let res = seerr::project_discover(&res, shelf.as_deref())?;
            emit(j, &res, format::seerr_discover);
        }
        Commands::Show { id, all } => {
            let res = api
                .get(&format!("/items/{}", urlencoding::encode(&id)))
                .await?;
            emit(j, &res, |v| {
                let it = &v["item"];
                println!(
                    "{} ({}) [{}]",
                    it["name"].as_str().unwrap_or(""),
                    it["production_year"]
                        .as_i64()
                        .map(|y| y.to_string())
                        .unwrap_or_else(|| "?".into()),
                    it["id"].as_str().unwrap_or("")
                );
                if let Some(ov) = it["overview"].as_str().filter(|s| !s.is_empty()) {
                    println!("{ov}");
                }
                if let Some(streams) = it["streams"].as_array().filter(|a| !a.is_empty()) {
                    println!("\nstreams:");
                    for s in streams {
                        println!(
                            "  #{} {:8} {:8} {:4} {}",
                            s["index"].as_i64().unwrap_or(0),
                            s["stream_type"].as_str().unwrap_or(""),
                            s["codec"].as_str().unwrap_or(""),
                            s["language"].as_str().unwrap_or("-"),
                            s["display_title"].as_str().unwrap_or("")
                        );
                    }
                }
                for chapter in it["chapters"].as_array().into_iter().flatten() {
                    println!(
                        "  {}  {}",
                        format_duration(chapter["start_secs"].as_f64().unwrap_or_default()),
                        chapter["name"].as_str().unwrap_or_default()
                    );
                }
                for credit in it["people"].as_array().into_iter().flatten() {
                    println!(
                        "  {}  {}  {}",
                        credit["kind"].as_str().unwrap_or_default(),
                        credit["name"].as_str().unwrap_or_default(),
                        credit["role"].as_str().unwrap_or_default()
                    );
                }
                if v["track_decision"].is_object() {
                    format::decision(&v["track_decision"]);
                }
                if let Some(eps) = v["episodes"].as_array().filter(|a| !a.is_empty()) {
                    println!("\nepisodes ({}):", eps.len());
                    if !all && eps.len() > 20 {
                        println!("showing first 20; use --all for the rest");
                    }
                    for ep in eps.iter().take(if all { eps.len() } else { 20 }) {
                        println!(
                            "  {}  S{:02}E{:02}  {}",
                            ep["id"].as_str().unwrap_or(""),
                            ep["season_number"].as_i64().unwrap_or(1),
                            ep["episode_number"].as_i64().unwrap_or(0),
                            ep["name"].as_str().unwrap_or("")
                        );
                    }
                }
            });
        }
        Commands::Person { name, page } => {
            let n = name.join(" ");
            let mut res = api
                .get(&format!("/people/{}", urlencoding::encode(&n)))
                .await?;
            page.apply(&mut res["items"])?;
            emit(j, &res, |v| print_items_table(&v["items"]));
        }
        Commands::Studio { name, page } => {
            let n = name.join(" ");
            let mut res = api
                .get(&format!("/studios/{}", urlencoding::encode(&n)))
                .await?;
            page.apply(&mut res["items"])?;
            emit(j, &res, |v| print_items_table(&v["items"]));
        }
        Commands::Shader { preset } => {
            let preset = match preset.as_str() {
                "reference" => ShaderPreset::Reference,
                "anime4k-a" => ShaderPreset::Anime4kA,
                "anime4k-b" => ShaderPreset::Anime4kB,
                "anime4k-c" => ShaderPreset::Anime4kC,
                _ => anyhow::bail!("invalid shader preset"),
            };
            dispatch_simple(&api, j, json!({ "cmd": "shader", "preset": preset })).await?;
        }
        Commands::ToneMap { mode } => {
            let mode = ToneMapping::ALL
                .into_iter()
                .find(|curve| curve.mpv_value() == mode)
                .context("invalid tone-mapping mode")?;
            dispatch_simple(&api, j, json!({ "cmd": "tone_map", "mode": mode })).await?;
        }
        Commands::RoomFilter {
            unwatched_by,
            max_mins,
            exclude_anime,
            include_shows,
            page,
        } => {
            anyhow::ensure!(
                max_mins.is_none_or(|m| m.is_finite() && m > 0.0),
                "--max-mins must be positive and finite"
            );
            let mut res = api
                .post(
                    "/room-filter",
                    json!({
                        "other_users": unwatched_by,
                        "max_runtime_mins": max_mins,
                        "exclude_anime": exclude_anime,
                        "movies_only": !include_shows,
                    }),
                )
                .await?;
            if max_mins.is_some()
                && let Some(items) = res.as_array_mut()
            {
                items.retain(|it| it["runtime_secs"].as_f64().is_some_and(|n| n > 0.0));
            }
            page.apply(&mut res)?;
            emit(j, &res, print_items_table);
        }
        Commands::Play {
            target,
            at,
            audio,
            sub,
            session,
            launch,
        } => {
            let item_id = resolve_item(&api, &target.join(" "), false).await?;
            if let Some(target) = session {
                control::cast(
                    &api,
                    j,
                    &target,
                    CastCmd::Play {
                        item_id,
                        at,
                        audio,
                        sub,
                    },
                )
                .await?;
            } else {
                let cmd = json!({
                    "cmd":"play", "item_id":item_id, "start_secs":at,
                    "audio_index":audio, "subtitle_index":sub,
                });
                control::dispatch(&api, j, cmd, launch).await?;
            }
        }
        Commands::Pause => dispatch_simple(&api, j, json!({ "cmd": "pause" })).await?,
        Commands::Resume => dispatch_simple(&api, j, json!({ "cmd": "resume" })).await?,
        Commands::Toggle => dispatch_simple(&api, j, json!({ "cmd": "toggle" })).await?,
        Commands::Stop => dispatch_simple(&api, j, json!({ "cmd": "stop" })).await?,
        Commands::Next => dispatch_simple(&api, j, json!({ "cmd": "next" })).await?,
        Commands::Seek { target } => {
            let cmd = if target.starts_with('+') || target.starts_with('-') {
                let delta: f64 = target.parse().context("invalid relative seek offset")?;
                json!({ "cmd": "seek_relative", "secs": delta })
            } else {
                let pos: f64 = target.parse().context("invalid seek seconds")?;
                json!({ "cmd": "seek_absolute", "secs": pos })
            };
            dispatch_simple(&api, j, cmd).await?;
        }
        Commands::RewindLine => {
            dispatch_simple(&api, j, json!({ "cmd": "sub_seek", "dir": -1 })).await?
        }
        Commands::ForwardLine => {
            dispatch_simple(&api, j, json!({ "cmd": "sub_seek", "dir": 1 })).await?
        }
        Commands::Tracks { action } => match action {
            TrackCmd::List => power::tracks(&api, j).await?,
            TrackCmd::Decide { item_id } => {
                let res = api
                    .get(&format!("/tracks/{}/decide", urlencoding::encode(&item_id)))
                    .await?;
                emit(j, &res, format::decision);
            }
            TrackCmd::Audio { index, item_id } => {
                control::preference(&api, j, item_id, json!({"cmd":"set_audio","index":index}))
                    .await?;
            }
            TrackCmd::Sub { index, item_id } => {
                control::preference(
                    &api,
                    j,
                    item_id,
                    json!({"cmd":"set_sub","index":(index>=0).then_some(index)}),
                )
                .await?;
            }
            TrackCmd::SecondarySub { index } => {
                let idx_val = if index < 0 { Value::Null } else { json!(index) };
                dispatch_simple(
                    &api,
                    j,
                    json!({ "cmd": "set_secondary_sub", "index": idx_val }),
                )
                .await?;
            }
            TrackCmd::SubDelay { secs, item_id } => {
                control::preference(&api, j, item_id, json!({"cmd":"set_sub_delay","secs":secs}))
                    .await?;
            }
        },
        Commands::AudioDevices { action } => match action.unwrap_or(AudioDevCmd::List) {
            AudioDevCmd::List => {
                let res = api.get("/audio-devices").await?;
                emit(j, &res, |v| {
                    for d in v.as_array().cloned().unwrap_or_default() {
                        println!(
                            "  {:45} {}",
                            d["name"].as_str().unwrap_or(""),
                            d["description"].as_str().unwrap_or("")
                        );
                    }
                });
            }
            AudioDevCmd::Set { device } => {
                dispatch_simple(
                    &api,
                    j,
                    json!({ "cmd": "set_audio_device", "device": device }),
                )
                .await?;
            }
        },
        Commands::Queue { action } => match action {
            QueueCmd::List => {
                let res = api.get("/queue").await?;
                emit(j, &res, |v| {
                    for q in v.as_array().cloned().unwrap_or_default() {
                        println!(
                            "  #{}  {}  {} ({})",
                            q["id"].as_i64().unwrap_or(0),
                            q["title"].as_str().unwrap_or(""),
                            q["subtitle"].as_str().unwrap_or(""),
                            q["item_id"].as_str().unwrap_or("")
                        );
                    }
                });
            }
            QueueCmd::Add { item_id } => {
                let res = api.post("/queue", json!({ "item_id": item_id })).await?;
                emit(j, &res, |v| {
                    println!("queued {}", v["title"].as_str().unwrap_or(""))
                });
            }
            QueueCmd::Remove { entry_id } => {
                let res = api.delete(&format!("/queue/{entry_id}")).await?;
                emit(j, &res, |_| println!("removed queue entry {entry_id}"));
            }
            QueueCmd::Clear => {
                let res = api.post("/queue/clear", json!({})).await?;
                emit(j, &res, |_| println!("queue cleared"));
            }
            QueueCmd::Next => {
                let res = api.post("/queue/next", json!({})).await?;
                emit(j, &res, |v| {
                    if v["empty"].as_bool().unwrap_or(false) {
                        println!("queue is empty");
                    } else {
                        println!("requested next: {}", v["title"].as_str().unwrap_or(""));
                    }
                });
            }
        },
        Commands::Download { action } => match action {
            DownloadCmd::Season {
                series,
                season_number,
            } => {
                let id = resolve_item(&api, &series, true).await?;
                power::season(&api, j, &id, season_number).await?;
            }
            DownloadCmd::List => {
                let res = api.get("/downloads").await?;
                emit(j, &res, |v| {
                    for d in v.as_array().cloned().unwrap_or_default() {
                        let got = d["bytes_downloaded"].as_u64().unwrap_or(0) / (1024 * 1024);
                        let tot = d["total_bytes"].as_u64().unwrap_or(0) / (1024 * 1024);
                        println!(
                            "  [{:11}] {} ({} / {} MiB) {}",
                            d["status"].as_str().unwrap_or(""),
                            d["title"].as_str().unwrap_or(""),
                            got,
                            tot,
                            d["item_id"].as_str().unwrap_or("")
                        );
                    }
                });
            }
            DownloadCmd::Add { item_id } => {
                let res = api
                    .post(
                        &format!("/downloads/{}", urlencoding::encode(&item_id)),
                        json!({}),
                    )
                    .await?;
                emit(j, &res, |v| {
                    println!("downloading {}", v["title"].as_str().unwrap_or(""))
                });
            }
            DownloadCmd::Remove { item_id } => {
                let res = api
                    .delete(&format!("/downloads/{}", urlencoding::encode(&item_id)))
                    .await?;
                emit(j, &res, |_| println!("deleted offline file for {item_id}"));
            }
        },
        Commands::Clip {
            item,
            start,
            end,
            burn_subs,
            zipline,
        } => {
            let res = api
                .post(
                    "/clips/export",
                    json!({
                        "item_id": item,
                        "start_secs": start,
                        "end_secs": end,
                        "burn_subs": burn_subs,
                        "subtitle_index": Value::Null,
                        "upload_zipline": zipline,
                    }),
                )
                .await?;
            emit(j, &res, |v| {
                println!("clip: {}", v["local_path"].as_str().unwrap_or(""));
                if let Some(u) = v["zipline_url"].as_str() {
                    println!("zipline: {u}");
                }
            });
        }
        Commands::Sessions { controllable } => {
            let mut res = api.get("/sessions").await?;
            let sessions = res.as_array_mut().context("invalid session list")?;
            if controllable {
                sessions.retain(|s| s["supports_remote_control"] == true);
            }
            emit(j, &res, |v| {
                for s in v.as_array().into_iter().flatten() {
                    let text = |k: &str| s[k].as_str().unwrap_or("");
                    let state = if s["now_playing_id"].is_null() {
                        "idle"
                    } else if s["is_paused"] == true {
                        "paused"
                    } else {
                        "playing"
                    };
                    println!(
                        "{}  {}  {}  {}  remote={}  {} {} {} {} {}",
                        text("id"),
                        text("device_name"),
                        text("client"),
                        text("user_name"),
                        s["supports_remote_control"],
                        state,
                        text("now_playing_series"),
                        text("now_playing_name"),
                        format_duration(s["position_secs"].as_f64().unwrap_or_default()),
                        text("play_method")
                    );
                }
            });
        }
        Commands::Cast { target, mut action } => {
            if let CastCmd::Play { item_id, .. } = &mut action {
                *item_id = resolve_item(&api, item_id, false).await?;
            }
            control::cast(&api, j, &target, action).await?;
        }
        Commands::Syncplay { action } => {
            let res = match action {
                SyncplayCmd::List => api.get("/syncplay").await?,
                SyncplayCmd::Create { name } => {
                    api.post("/syncplay/new", json!({ "name": name })).await?
                }
                SyncplayCmd::Join { group_id } => {
                    api.post("/syncplay/join", json!({ "group_id": group_id }))
                        .await?
                }
                SyncplayCmd::Leave => api.post("/syncplay/leave", json!({})).await?,
                SyncplayCmd::Play => api.post("/syncplay/play", json!({})).await?,
                SyncplayCmd::Pause => api.post("/syncplay/pause", json!({})).await?,
                SyncplayCmd::Seek { secs } => {
                    api.post("/syncplay/seek", json!({ "value": secs })).await?
                }
            };
            emit(j, &res, |v| {
                println!("{}", serde_json::to_string_pretty(v).unwrap_or_default())
            });
        }
        Commands::Seerr { action } => match action {
            SeerrCmd::Status => {
                let res = api.get("/seerr/status").await?;
                emit(j, &res, format::seerr_status);
            }
            SeerrCmd::Search { query, page } => {
                let query = query.join(" ");
                let q = query.trim();
                anyhow::ensure!(
                    q.chars().count() <= 256,
                    "Seerr search is limited to 256 characters"
                );
                let res = api
                    .get(&format!(
                        "/seerr/search?q={}&page={page}",
                        urlencoding::encode(q)
                    ))
                    .await?;
                emit(j, &res, format::seerr_cards);
            }
            SeerrCmd::Show {
                media_type,
                tmdb_id,
            } => {
                let res = api
                    .get(&format!("/seerr/detail/{media_type}/{tmdb_id}"))
                    .await?;
                emit(j, &res, format::seerr_detail);
            }
            SeerrCmd::Requests { filter, take } => {
                let res = api
                    .get(&format!("/seerr/requests?filter={filter}&take={take}"))
                    .await?;
                emit(j, &res, format::seerr_requests);
            }
            SeerrCmd::Request {
                media_type,
                tmdb_id,
                seasons,
                profile,
            } => {
                anyhow::ensure!(
                    media_type != "movie" || seasons.is_none(),
                    "--seasons is only valid for tv requests"
                );
                let seasons = seasons.and_then(|s| s.0);
                let profile = match profile {
                    Some(choice) => {
                        let profiles = api.get(&format!("/seerr/profiles/{media_type}")).await?;
                        Some(seerr::resolve_profile(&profiles, &choice)?)
                    }
                    None => None,
                };
                let body = seerr::request_body(&media_type, tmdb_id, seasons, profile)?;
                let res = api.post("/seerr/request", body).await?;
                seerr::ensure_request_receipt(&res)?;
                emit(j, &res, format::seerr_receipt);
            }
            SeerrCmd::Cancel { request_id } => {
                let res = api.delete(&format!("/seerr/request/{request_id}")).await?;
                seerr::ensure_cancel_receipt(&res, request_id)?;
                emit(j, &res, format::seerr_cancel);
            }
        },
        Commands::Played { id, unwatched } => {
            power::flag(&api, j, &id, "played", !unwatched).await?
        }
        Commands::Favorite { id, remove } => power::flag(&api, j, &id, "favorite", !remove).await?,
        Commands::Stats => power::stats(&api, j).await?,
        Commands::Screenshot { with_subs, zipline } => {
            power::screenshot(&api, j, with_subs, zipline).await?
        }
        Commands::Bazarr {
            action: BazarrCmd::Search { item_id },
        } => power::bazarr(&api, j, &item_id).await?,
        Commands::Mal { apply, dry_run } => power::mal(&api, j, apply, dry_run).await?,
        Commands::Admin { action } => match action {
            AdminCmd::Overview => {
                let mut res = api.get("/admin/overview").await?;
                control::mask_keys(&mut res);
                emit(j, &res, |v| {
                    println!(
                        "server: {} v{} · {} sessions ({} transcoding) · {} users · {} plugins",
                        v["server"]["server_name"].as_str().unwrap_or(""),
                        v["server"]["version"].as_str().unwrap_or(""),
                        v["sessions"].as_array().map(Vec::len).unwrap_or(0),
                        v["transcoding_count"].as_u64().unwrap_or(0),
                        v["users"].as_array().map(Vec::len).unwrap_or(0),
                        v["plugins"].as_array().map(Vec::len).unwrap_or(0),
                    );
                });
            }
            AdminCmd::Scan => {
                let res = api.post("/admin/scan", json!({})).await?;
                emit(j, &res, |_| println!("library scan triggered"));
            }
            AdminCmd::Tasks => {
                let res = api.get("/admin/tasks").await?;
                emit(j, &res, |v| {
                    for t in v.as_array().cloned().unwrap_or_default() {
                        println!(
                            "  {}  [{:7}] {}",
                            t["id"].as_str().unwrap_or(""),
                            t["state"].as_str().unwrap_or(""),
                            t["name"].as_str().unwrap_or("")
                        );
                    }
                });
            }
            AdminCmd::TaskRun { task_id } => {
                let res = api
                    .post(
                        &format!("/admin/tasks/{}/run", urlencoding::encode(&task_id)),
                        json!({}),
                    )
                    .await?;
                emit(j, &res, |_| println!("task {task_id} started"));
            }
            AdminCmd::TaskStop { task_id } => {
                let res = api
                    .post(
                        &format!("/admin/tasks/{}/stop", urlencoding::encode(&task_id)),
                        json!({}),
                    )
                    .await?;
                emit(j, &res, |_| println!("task {task_id} stopped"));
            }
            AdminCmd::Users => {
                let res = api.get("/admin/users").await?;
                emit(j, &res, |v| {
                    for u in v.as_array().cloned().unwrap_or_default() {
                        println!(
                            "  {}  {:16} admin={} transcode={}",
                            u["id"].as_str().unwrap_or(""),
                            u["name"].as_str().unwrap_or(""),
                            u["is_admin"].as_bool().unwrap_or(false),
                            u["enable_video_transcoding"].as_bool().unwrap_or(true),
                        );
                    }
                });
            }
            AdminCmd::UserCreate { name, password } => {
                let res = api
                    .post(
                        "/admin/users",
                        json!({ "name": name, "password": password }),
                    )
                    .await?;
                emit(j, &res, |v| {
                    println!("created user {} ({})", v["name"], v["id"])
                });
            }
            AdminCmd::UserDelete { user_id } => {
                let res = api
                    .delete(&format!("/admin/users/{}", urlencoding::encode(&user_id)))
                    .await?;
                emit(j, &res, |_| println!("deleted user {user_id}"));
            }
            AdminCmd::UserPolicy {
                user_id,
                admin,
                disabled,
                video_transcoding,
                remote_access,
            } => {
                let res = api
                    .post(
                        &format!("/admin/users/{}/policy", urlencoding::encode(&user_id)),
                        json!({
                            "is_admin": admin,
                            "is_disabled": disabled,
                            "enable_video_transcoding": video_transcoding,
                            "enable_remote_access": remote_access,
                        }),
                    )
                    .await?;
                emit(j, &res, |_| println!("updated policy for {user_id}"));
            }
            AdminCmd::UserPassword { user_id, password } => {
                power::password(&api, j, &user_id, &password).await?
            }
            AdminCmd::ApiKeys { reveal } => {
                let mut res = api
                    .get(if reveal {
                        "/admin/api-keys?reveal=true"
                    } else {
                        "/admin/api-keys"
                    })
                    .await?;
                if !reveal {
                    control::mask_keys(&mut res);
                } else {
                    let keys = res.as_array().context("invalid API key list")?;
                    anyhow::ensure!(
                        keys.iter().all(|k| k["access_token"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && !s.starts_with('•'))),
                        "runefind only returned masked keys; this daemon does not permit --reveal"
                    );
                }
                emit(j, &res, |v| {
                    for k in v.as_array().cloned().unwrap_or_default() {
                        println!(
                            "  {:24} {}",
                            k["app_name"].as_str().unwrap_or(""),
                            k["access_token"].as_str().unwrap_or("")
                        );
                    }
                });
            }
            AdminCmd::KeyCreate { app_name } => {
                api.post("/admin/api-keys", json!({ "name": app_name }))
                    .await?;
                let res = json!({"ok":true});
                emit(j, &res, |_| println!("created api key for {app_name}"));
            }
            AdminCmd::KeyRevoke { key } => {
                api.delete(&format!("/admin/api-keys/{}", urlencoding::encode(&key)))
                    .await?;
                emit(j, &json!({"ok":true}), |_| println!("revoked api key"));
            }
            AdminCmd::Plugins => {
                let res = api.get("/admin/plugins").await?;
                emit(j, &res, |v| {
                    for p in v.as_array().cloned().unwrap_or_default() {
                        println!(
                            "  {:32} v{} [{}]",
                            p["name"].as_str().unwrap_or(""),
                            p["version"].as_str().unwrap_or(""),
                            p["status"].as_str().unwrap_or("")
                        );
                    }
                });
            }
            AdminCmd::Logs => {
                let res = api.get("/admin/logs").await?;
                emit(j, &res, |v| {
                    for l in v.as_array().cloned().unwrap_or_default() {
                        println!(
                            "  {:40} {} KB",
                            l["name"].as_str().unwrap_or(""),
                            l["size"].as_u64().unwrap_or(0) / 1024
                        );
                    }
                });
            }
            AdminCmd::LogRead { name, tail } => {
                let mut res = api
                    .get(&format!(
                        "/admin/logs/{}?tail={}",
                        urlencoding::encode(&name),
                        tail
                    ))
                    .await?;
                res["content"] = json!(runefin_core::sanitize_url_secrets(
                    res["content"].as_str().context("missing log content")?
                ));
                emit(j, &res, |v| {
                    println!("{}", v["content"].as_str().unwrap_or(""))
                });
            }
            AdminCmd::Identify {
                item_type,
                name,
                year,
            } => {
                let res = api
                    .post(
                        "/admin/identify/search",
                        json!({ "item_type": item_type, "name": name.join(" "), "year": year }),
                    )
                    .await?;
                emit(j, &res, |v| {
                    for (i, r) in v.as_array().cloned().unwrap_or_default().iter().enumerate() {
                        println!(
                            "  [{}] {} ({}) via {}",
                            i,
                            r["name"].as_str().unwrap_or(""),
                            r["production_year"]
                                .as_i64()
                                .map(|y| y.to_string())
                                .unwrap_or_else(|| "?".into()),
                            r["search_provider_name"].as_str().unwrap_or("")
                        );
                    }
                });
            }
            AdminCmd::RefreshItem { item_id } => {
                let res = api
                    .post(
                        &format!("/admin/items/{}/refresh", urlencoding::encode(&item_id)),
                        json!({}),
                    )
                    .await?;
                emit(j, &res, |_| println!("refreshed metadata for {item_id}"));
            }
        },
        Commands::Open { uri, launch } => {
            control::dispatch(&api, j, parse_deeplink(&uri)?, launch).await?
        }
    }
    Ok(())
}

async fn dispatch_simple(api: &Api, json_mode: bool, cmd: Value) -> Result<()> {
    control::dispatch(api, json_mode, cmd, false).await
}

fn print_items_table(v: &Value) {
    for it in v.as_array().into_iter().flatten() {
        let id = it["id"].as_str().unwrap_or("");
        let year = it["production_year"]
            .as_i64()
            .or_else(|| it["year"].as_i64())
            .map(|y| y.to_string())
            .unwrap_or_else(|| "----".into());
        let rt = it["runtime_secs"].as_f64().unwrap_or(0.0);
        let rt_str = if rt > 0.0 {
            format_runtime_short(rt)
        } else {
            "-".into()
        };
        let series = it["series_name"]
            .as_str()
            .map(|s| {
                format!(
                    "{s} S{:02}E{:02}  ",
                    it["season_number"].as_i64().unwrap_or(1),
                    it["episode_number"].as_i64().unwrap_or(0)
                )
            })
            .unwrap_or_default();
        println!(
            "  {:10}  {:7}  {:4}  {:6}  {series}{}",
            id,
            it["item_type"].as_str().unwrap_or(""),
            year,
            rt_str,
            it["name"].as_str().unwrap_or("")
        );
    }
}
