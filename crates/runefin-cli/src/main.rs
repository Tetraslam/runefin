use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use runefin_core::config::Config;
use runefin_core::models::{format_duration, format_runtime_short};

#[derive(Parser)]
#[command(
    name = "runefin",
    about = "Agent-native CLI & remote control for Runefin and Jellyfin (via runefind)",
    version
)]
struct Cli {
    /// Emit raw machine-readable JSON output for every command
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
    Home,
    /// List libraries or items inside a library
    List {
        /// Library name/id (`movies`, `shows`, `youtube`) or `continue`, `next-up`, `recent`
        #[arg(default_value = "continue")]
        target: String,
        #[arg(long)]
        unwatched: bool,
        #[arg(long, default_value = "title")]
        sort: String,
    },
    /// Instant local FTS5 search (and optional live Seerr search)
    Search {
        query: Vec<String>,
        #[arg(long)]
        seerr: bool,
        #[arg(long, default_value_t = 25)]
        limit: usize,
    },
    /// Show full item metadata, streams, chapters, credits, and track decision
    Show { id: String },
    /// Find every movie/show in the library featuring a person (director, actor, composer)
    Person { name: Vec<String> },
    /// Find every movie/show by a studio
    Studio { name: Vec<String> },
    /// Filter movies/shows for a room watch-night (unwatched by you + named friends)
    RoomFilter {
        /// Comma-separated Jellyfin usernames who also shouldn't have seen it (e.g. arav)
        #[arg(long, value_delimiter = ',')]
        unwatched_by: Vec<String>,
        #[arg(long)]
        max_mins: Option<f64>,
        #[arg(long)]
        exclude_anime: bool,
        #[arg(long)]
        include_shows: bool,
    },
    /// Play an item (by exact ID or search query) on local Runefin or a remote Jellyfin session
    Play {
        target: Vec<String>,
        #[arg(long)]
        at: Option<f64>,
        #[arg(long)]
        audio: Option<i32>,
        #[arg(long)]
        sub: Option<i32>,
        /// Target a remote Jellyfin session ID (e.g. TV) instead of local Runefin
        #[arg(long)]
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
    Seek { target: String },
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
        #[arg(long)]
        start: f64,
        #[arg(long)]
        end: f64,
        #[arg(long)]
        burn_subs: bool,
        #[arg(long)]
        zipline: bool,
    },
    /// List all active Jellyfin sessions (laptop, TV, friends)
    Sessions,
    /// Control any remote Jellyfin session (TV, web, mobile)
    Cast {
        session_id: String,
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
    /// Trigger mal-sync fetch or dry-run apply
    Mal {
        #[arg(long)]
        apply: bool,
    },
    /// Full Jellyfin server admin controls (overview, scan, tasks, users, api-keys, identify, plugins, logs)
    Admin {
        #[command(subcommand)]
        action: AdminCmd,
    },
    /// Open a `runefin://` deeplink (`runefin://play/<id>?at=120`, `runefin://item/<id>`, `runefin://admin`)
    Open { uri: String },
}

#[derive(Subcommand)]
enum TrackCmd {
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
        index: i32,
        #[arg(long)]
        item_id: Option<String>,
    },
    /// Switch secondary dual-subtitle track (`-1` for off)
    SecondarySub { index: i32 },
    /// Set subtitle delay in seconds (saved per episode)
    SubDelay {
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
    List,
    Add { item_id: String },
    Remove { item_id: String },
}

#[derive(Subcommand)]
enum CastCmd {
    Play {
        item_id: String,
        #[arg(long)]
        at: Option<f64>,
    },
    Pause,
    Unpause,
    Stop,
    Seek {
        secs: f64,
    },
    Message {
        header: String,
        text: String,
    },
}

#[derive(Subcommand)]
enum SyncplayCmd {
    List,
    Create { name: String },
    Join { group_id: String },
    Leave,
    Play,
    Pause,
    Seek { secs: f64 },
}

#[derive(Subcommand)]
enum SeerrCmd {
    Search { query: Vec<String> },
    Request { media_type: String, tmdb_id: i64 },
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
    ApiKeys,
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

struct Api {
    base: String,
    http: reqwest::Client,
}

impl Api {
    fn new(base: String) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(60))
            .build()?;
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            http,
        })
    }

    async fn get(&self, path: &str) -> Result<Value> {
        let url = format!("{}{}", self.base, path);
        let resp = self.http.get(&url).send().await.with_context(|| {
            format!(
                "could not reach runefind at {} (is runefind running?)",
                self.base
            )
        })?;
        let status = resp.status();
        let val: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            anyhow::bail!("GET {path} failed ({status}): {val}");
        }
        Ok(val)
    }

    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        let url = format!("{}{}", self.base, path);
        let resp = self
            .http
            .post(&url)
            .json(&body)
            .send()
            .await
            .with_context(|| format!("could not reach runefind at {}", self.base))?;
        let status = resp.status();
        let val: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            anyhow::bail!("POST {path} failed ({status}): {val}");
        }
        Ok(val)
    }

    async fn delete(&self, path: &str) -> Result<Value> {
        let url = format!("{}{}", self.base, path);
        let resp = self.http.delete(&url).send().await?;
        let status = resp.status();
        let val: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            anyhow::bail!("DELETE {path} failed ({status}): {val}");
        }
        Ok(val)
    }
}

fn emit(json_mode: bool, val: &Value, human: impl FnOnce(&Value)) {
    if json_mode {
        println!("{}", serde_json::to_string_pretty(val).unwrap_or_default());
    } else {
        human(val);
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // Allow piping `runefin ... | head` without Rust broken-pipe panics.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    let cfg = Config::load_or_default();
    let base = cli.daemon.unwrap_or_else(|| cfg.daemon_base_url());
    let api = Api::new(base)?;
    let j = cli.json;

    match cli.command {
        Commands::Status => {
            let health = api.get("/health").await?;
            let playback = api.get("/playback").await?;
            let combined = json!({ "health": health, "playback": playback });
            emit(j, &combined, |v| {
                let ok = v["health"]["ok"].as_bool().unwrap_or(false);
                println!("runefind: {}", if ok { "running" } else { "down" });
                let pb = &v["playback"];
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
        Commands::Home => {
            let res = api.get("/home").await?;
            emit(j, &res, |v| {
                if let Some(h) = v.get("hero").filter(|h| !h.is_null()) {
                    println!(
                        "hero: {} [{}]",
                        h["name"].as_str().unwrap_or(""),
                        h["id"].as_str().unwrap_or("")
                    );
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
                                &it["id"].as_str().unwrap_or("")
                                    [..8.min(it["id"].as_str().unwrap_or("").len())],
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
            sort,
        } => {
            let lower = target.to_ascii_lowercase();
            if matches!(lower.as_str(), "continue" | "next-up" | "recent") {
                let home = api.get("/home").await?;
                let key = match lower.as_str() {
                    "continue" => "continue_watching",
                    "next-up" => "next_up",
                    _ => "recently_added",
                };
                let arr = home[key].clone();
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
                let path = format!(
                    "/libraries/{}/items?unwatched={}&sort={}",
                    urlencoding::encode(&lib_id),
                    unwatched,
                    urlencoding::encode(&sort)
                );
                let items = api.get(&path).await?;
                emit(j, &items, print_items_table);
            }
        }
        Commands::Search {
            query,
            seerr,
            limit,
        } => {
            let q = query.join(" ");
            let path = format!(
                "/search?q={}&limit={}&seerr={}",
                urlencoding::encode(&q),
                limit,
                seerr
            );
            let res = api.get(&path).await?;
            emit(j, &res, |v| {
                if let Some(local) = v["local"].as_array() {
                    println!("local ({}):", local.len());
                    print_items_table(&Value::Array(local.clone()));
                }
                if let Some(sr) = v["seerr"].as_array().filter(|a| !a.is_empty()) {
                    println!("\nseerr ({}):", sr.len());
                    for r in sr.iter().take(10) {
                        println!(
                            "  [{}:{}] {} ({}) {}",
                            r["media_type"].as_str().unwrap_or(""),
                            r["id"].as_i64().unwrap_or(0),
                            r["title"].as_str().unwrap_or(""),
                            r["year"].as_str().unwrap_or("?"),
                            r["status"].as_str().unwrap_or("available to request")
                        );
                    }
                }
            });
        }
        Commands::Show { id } => {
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
                if let Some(eps) = v["episodes"].as_array().filter(|a| !a.is_empty()) {
                    println!("\nepisodes ({}):", eps.len());
                    for ep in eps.iter().take(20) {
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
        Commands::Person { name } => {
            let n = name.join(" ");
            let res = api
                .get(&format!("/people/{}", urlencoding::encode(&n)))
                .await?;
            emit(j, &res, |v| print_items_table(&v["items"]));
        }
        Commands::Studio { name } => {
            let n = name.join(" ");
            let res = api
                .get(&format!("/studios/{}", urlencoding::encode(&n)))
                .await?;
            emit(j, &res, |v| print_items_table(&v["items"]));
        }
        Commands::RoomFilter {
            unwatched_by,
            max_mins,
            exclude_anime,
            include_shows,
        } => {
            let res = api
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
            emit(j, &res, print_items_table);
        }
        Commands::Play {
            target,
            at,
            audio,
            sub,
            session,
        } => {
            let raw = target.join(" ");
            // Resolve by exact ID first, else FTS5 top match.
            let item_id = if api
                .get(&format!("/items/{}", urlencoding::encode(&raw)))
                .await
                .is_ok()
            {
                raw
            } else {
                let s = api
                    .get(&format!("/search?q={}&limit=1", urlencoding::encode(&raw)))
                    .await?;
                s["local"]
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|i| i["id"].as_str())
                    .map(ToString::to_string)
                    .with_context(|| format!("no item matching '{raw}'"))?
            };
            let res = if let Some(sid) = session {
                api.post(
                    &format!("/cast/{}/play", urlencoding::encode(&sid)),
                    json!({ "item_ids": [item_id], "start_secs": at }),
                )
                .await?
            } else {
                api.post(
                    "/playback/command",
                    json!({
                        "cmd": "play",
                        "item_id": item_id,
                        "start_secs": at,
                        "audio_index": audio,
                        "subtitle_index": sub,
                    }),
                )
                .await?
            };
            emit(j, &res, |_| println!("playing {item_id}"));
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
            TrackCmd::Decide { item_id } => {
                let res = api
                    .get(&format!("/tracks/{}/decide", urlencoding::encode(&item_id)))
                    .await?;
                emit(j, &res, |v| {
                    println!(
                        "audio={:?} sub={:?} ({}) — {}",
                        v["audio_index"],
                        v["subtitle_index"],
                        v["source"].as_str().unwrap_or(""),
                        v["reason"].as_str().unwrap_or("")
                    );
                });
            }
            TrackCmd::Audio { index, item_id } => {
                dispatch_simple(&api, j, json!({ "cmd": "set_audio", "index": index })).await?;
                if let Some(id) = item_id {
                    let _ = api
                        .post(
                            &format!("/tracks/{}/override", urlencoding::encode(&id)),
                            json!({ "audio_index": index, "series_wide": true }),
                        )
                        .await;
                }
            }
            TrackCmd::Sub { index, item_id } => {
                let idx_val = if index < 0 { Value::Null } else { json!(index) };
                dispatch_simple(&api, j, json!({ "cmd": "set_sub", "index": idx_val })).await?;
                if let Some(id) = item_id {
                    let _ = api
                        .post(
                            &format!("/tracks/{}/override", urlencoding::encode(&id)),
                            json!({ "subtitle_index": idx_val, "series_wide": true }),
                        )
                        .await;
                }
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
                dispatch_simple(&api, j, json!({ "cmd": "set_sub_delay", "secs": secs })).await?;
                if let Some(id) = item_id {
                    let _ = api
                        .post(
                            &format!("/prefs/sub-delay/{}", urlencoding::encode(&id)),
                            json!({ "value": secs }),
                        )
                        .await;
                }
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
                        println!("playing next: {}", v["title"].as_str().unwrap_or(""));
                    }
                });
            }
        },
        Commands::Download { action } => match action {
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
        Commands::Sessions => {
            let res = api.get("/sessions").await?;
            emit(j, &res, |v| {
                for s in v.as_array().cloned().unwrap_or_default() {
                    let flag = if s["is_transcoding"].as_bool().unwrap_or(false) {
                        "TRANSCODE!"
                    } else {
                        "direct"
                    };
                    println!(
                        "  {}  {:12} {:18} {:10} {}",
                        s["id"].as_str().unwrap_or(""),
                        s["user_name"].as_str().unwrap_or(""),
                        s["device_name"].as_str().unwrap_or(""),
                        flag,
                        s["now_playing_name"].as_str().unwrap_or("idle")
                    );
                }
            });
        }
        Commands::Cast { session_id, action } => {
            let sid = urlencoding::encode(&session_id);
            let res = match action {
                CastCmd::Play { item_id, at } => {
                    api.post(
                        &format!("/cast/{sid}/play"),
                        json!({ "item_ids": [item_id], "start_secs": at }),
                    )
                    .await?
                }
                CastCmd::Pause => {
                    api.post(
                        &format!("/cast/{sid}/playstate"),
                        json!({ "command": "Pause" }),
                    )
                    .await?
                }
                CastCmd::Unpause => {
                    api.post(
                        &format!("/cast/{sid}/playstate"),
                        json!({ "command": "Unpause" }),
                    )
                    .await?
                }
                CastCmd::Stop => {
                    api.post(
                        &format!("/cast/{sid}/playstate"),
                        json!({ "command": "Stop" }),
                    )
                    .await?
                }
                CastCmd::Seek { secs } => {
                    api.post(
                        &format!("/cast/{sid}/playstate"),
                        json!({ "command": "Seek", "seek_secs": secs }),
                    )
                    .await?
                }
                CastCmd::Message { header, text } => {
                    api.post(
                        &format!("/cast/{sid}/message"),
                        json!({ "header": header, "text": text }),
                    )
                    .await?
                }
            };
            emit(j, &res, |_| println!("cast ok"));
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
            SeerrCmd::Search { query } => {
                let q = query.join(" ");
                let res = api
                    .get(&format!("/seerr/search?q={}", urlencoding::encode(&q)))
                    .await?;
                emit(j, &res, |v| {
                    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default())
                });
            }
            SeerrCmd::Request {
                media_type,
                tmdb_id,
            } => {
                let res = api
                    .post(
                        "/seerr/request",
                        json!({ "media_type": media_type, "tmdb_id": tmdb_id }),
                    )
                    .await?;
                emit(j, &res, |_| {
                    println!("requested {media_type}:{tmdb_id} via Seerr")
                });
            }
        },
        Commands::Mal { apply } => {
            let res = api.post("/mal/sync", json!({ "apply": apply })).await?;
            emit(j, &res, |v| {
                println!("{}", v["output"].as_str().unwrap_or(""))
            });
        }
        Commands::Admin { action } => match action {
            AdminCmd::Overview => {
                let res = api.get("/admin/overview").await?;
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
            AdminCmd::ApiKeys => {
                let res = api.get("/admin/api-keys").await?;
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
                let res = api
                    .post("/admin/api-keys", json!({ "name": app_name }))
                    .await?;
                emit(j, &res, |_| println!("created api key for {app_name}"));
            }
            AdminCmd::KeyRevoke { key } => {
                let res = api
                    .delete(&format!("/admin/api-keys/{}", urlencoding::encode(&key)))
                    .await?;
                emit(j, &res, |_| println!("revoked api key"));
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
                let res = api
                    .get(&format!(
                        "/admin/logs/{}?tail={}",
                        urlencoding::encode(&name),
                        tail
                    ))
                    .await?;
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
        Commands::Open { uri } => {
            let parsed = url::Url::parse(&uri).context("invalid runefin:// URI")?;
            let host = parsed.host_str().unwrap_or("");
            let path_seg = parsed.path().trim_start_matches('/').to_string();
            let at = parsed
                .query_pairs()
                .find(|(k, _)| k == "at")
                .and_then(|(_, v)| v.parse::<f64>().ok());
            let cmd = match host {
                "play" => json!({ "cmd": "play", "item_id": path_seg, "start_secs": at }),
                "item" => json!({ "cmd": "navigate", "route": "detail", "item_id": path_seg }),
                "admin" => json!({ "cmd": "navigate", "route": "admin" }),
                _ => anyhow::bail!("unsupported deeplink host '{host}'"),
            };
            dispatch_simple(&api, j, cmd).await?;
        }
    }
    Ok(())
}

async fn dispatch_simple(api: &Api, json_mode: bool, cmd: Value) -> Result<()> {
    let res = api.post("/playback/command", cmd).await?;
    emit(json_mode, &res, |_| println!("ok"));
    Ok(())
}

fn print_items_table(v: &Value) {
    for it in v.as_array().cloned().unwrap_or_default() {
        let id = it["id"].as_str().unwrap_or("");
        let short_id = &id[..id.len().min(10)];
        let year = it["production_year"]
            .as_i64()
            .map(|y| y.to_string())
            .unwrap_or_else(|| "----".into());
        let rt = it["runtime_secs"].as_f64().unwrap_or(0.0);
        let rt_str = if rt > 0.0 {
            format_runtime_short(rt)
        } else {
            "-".into()
        };
        println!(
            "  {:10}  {:7}  {:4}  {:6}  {}",
            short_id,
            it["item_type"].as_str().unwrap_or(""),
            year,
            rt_str,
            it["name"].as_str().unwrap_or("")
        );
    }
}
