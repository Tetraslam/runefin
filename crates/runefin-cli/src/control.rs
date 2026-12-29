//! Local playback dispatch, app launch, remote session control and secret masking.
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use runefin_core::RemoteSession;
use runefin_core::sessions::{TargetError, resolve};

use super::*;

const ATTACH_TIMEOUT: Duration = Duration::from_secs(10);
const ATTACH_POLL: Duration = Duration::from_millis(200);

// ---- Secrets ----

/// Mask every credential-named string in place. Already masked values are unchanged.
pub(super) fn mask_keys(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(mask_keys),
        Value::Object(map) => {
            for (name, field) in map {
                match field {
                    Value::String(secret) if is_secret_name(name) => *secret = mask(secret),
                    other => mask_keys(other),
                }
            }
        }
        _ => {}
    }
}

pub(super) fn is_secret_name(name: &str) -> bool {
    let name: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    ["token", "apikey", "password", "secret"]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

fn mask(secret: &str) -> String {
    if secret.is_empty() {
        return secret.to_string();
    }
    let chars: Vec<char> = secret.chars().collect();
    // A short secret would be mostly revealed by its last four characters.
    let tail: String = if chars.len() >= 12 {
        chars[chars.len() - 4..].iter().collect()
    } else {
        String::new()
    };
    format!("••••••••{tail}")
}

// ---- Local app ----

/// Send one command to the desktop app. Fails if the daemon does not confirm that an app is
/// connected. With `launch`, starts the app first when none is.
pub(super) async fn dispatch(api: &Api, j: bool, cmd: Value, launch: bool) -> Result<()> {
    let res = send(api, j, cmd, launch).await?;
    emit(j, &res, |_| println!("sent to runefin"));
    Ok(())
}

async fn send(api: &Api, j: bool, cmd: Value, launch: bool) -> Result<Value> {
    let mut launched = false;
    if launch && !ui_connected(&probe(api).await?)? {
        launch_and_wait(api).await?;
        launched = true;
    }
    let mut res = api.post("/playback/command", cmd).await?;
    let connected = ui_connected(&res);
    if let Some(map) = res.as_object_mut() {
        if !matches!(connected, Ok(true)) {
            map.insert("ok".into(), json!(false));
        }
        map.entry("ui_connected").or_insert(Value::Null);
        map.insert("launched".into(), json!(launched));
    }
    // JSON callers get the delivery state even when the command fails.
    if j && !matches!(connected, Ok(true)) {
        emit(true, &res, |_| {});
    }
    anyhow::ensure!(
        connected?,
        "runefin-app is not connected, so nothing received the command (start runefin-app, or use --launch with play/open)"
    );
    anyhow::ensure!(
        res["ok"] != false && res["delivered"] != 0,
        "runefind did not deliver the command"
    );
    Ok(res)
}

/// Live switches take mpv IDs; a remembered preference takes a Jellyfin index.
pub(super) async fn preference(
    api: &Api,
    j: bool,
    item_id: Option<String>,
    cmd: Value,
) -> Result<()> {
    let Some(id) = item_id else {
        return dispatch(api, j, cmd, false).await;
    };
    let snapshot = api.get("/playback").await?;
    anyhow::ensure!(
        snapshot["active"] == true && snapshot["item_id"] == id && !power::stale(&snapshot),
        "--item-id must match fresh active playback"
    );
    let encoded = urlencoding::encode(&id);
    let (path, body) = if cmd["cmd"] == "set_sub_delay" {
        (
            format!("/prefs/sub-delay/{encoded}"),
            json!({"value":cmd["secs"]}),
        )
    } else {
        let (kind, key) = if cmd["cmd"] == "set_audio" {
            ("audio", "audio_index")
        } else {
            ("sub", "subtitle_index")
        };
        let index = if let Some(mpv) = cmd["index"].as_i64() {
            let detail = api.get(&format!("/items/{encoded}")).await?;
            let streams: Vec<runefin_core::MediaStream> =
                serde_json::from_value(detail["item"]["streams"].clone())?;
            let live: Vec<runefin_core::MpvTrack> =
                serde_json::from_value(snapshot["tracks"].clone())?;
            let map = runefin_core::TrackMap::resolve(&streams, &live, &[]);
            Some(map.jf_index(kind, i32::try_from(mpv)?).context(
                "cannot identify Jellyfin stream; omit --item-id for a live-only switch",
            )?)
        } else {
            None
        };
        (
            format!("/tracks/{encoded}/override"),
            json!({(key):index,"series_wide":true}),
        )
    };
    let mut reply = send(api, j, cmd, false).await?;
    api.post(&path, body)
        .await
        .context("sent to player, but preference was not saved")?;
    reply["saved"] = json!(true);
    emit(j, &reply, |_| println!("sent to runefin; preference saved"));
    Ok(())
}

/// The app ignores unknown commands, so this checks for a listener without side effects.
async fn probe(api: &Api) -> Result<Value> {
    api.post("/playback/command", json!({ "cmd": "ping" }))
        .await
}

fn ui_connected(res: &Value) -> Result<bool> {
    res["ui_connected"].as_bool().context(
        "this runefind does not report whether the app is connected; delivery is unknown (update and restart runefind)",
    )
}

async fn launch_and_wait(api: &Api) -> Result<()> {
    let mut child = spawn_app(&api.base)?;
    let deadline = Instant::now() + ATTACH_TIMEOUT;
    loop {
        tokio::time::sleep(ATTACH_POLL).await;
        if ui_connected(&probe(api).await?)? {
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            anyhow::bail!("runefin-app exited before connecting ({status})");
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "started runefin-app, but it did not connect within {}s; command not sent",
            ATTACH_TIMEOUT.as_secs()
        );
    }
}

fn spawn_app(base: &str) -> Result<Child> {
    // Prefer the app installed beside this CLI, so their versions match.
    let app = std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("runefin-app"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("runefin-app"));
    let mut command = Command::new(&app);
    command
        .env("RUNEFIN_DAEMON_ADDR", base)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Its own process group keeps Ctrl+C in this terminal from closing the app.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command
        .spawn()
        .with_context(|| format!("could not start {}", app.display()))
}

// ---- Remote sessions ----

/// Resolve a session ID, device, user or words from them to one controllable session ID.
pub(super) fn resolve_session(sessions: &[RemoteSession], target: &str) -> Result<String> {
    let labels = |ids: &[String]| {
        sessions
            .iter()
            .filter(|s| ids.contains(&s.id))
            .map(|s| {
                format!(
                    "\n  {}  {} · {} · {}",
                    s.id, s.device_name, s.user_name, s.client
                )
            })
            .collect::<String>()
    };
    let found = resolve(sessions, target).map_err(|err| match err {
        TargetError::NotFound => {
            anyhow::anyhow!("no session matches '{target}' (see `runefin sessions`)")
        }
        TargetError::NotControllable(ids) => {
            anyhow::anyhow!("'{target}' does not accept remote control:{}", labels(&ids))
        }
        TargetError::Ambiguous(ids) => anyhow::anyhow!(
            "'{target}' matches {} sessions, use an ID:{}",
            ids.len(),
            labels(&ids)
        ),
    })?;
    Ok(found.id.clone())
}

pub(super) async fn cast(api: &Api, j: bool, target: &str, action: CastCmd) -> Result<()> {
    let sessions: Vec<RemoteSession> = serde_json::from_value(api.get("/sessions").await?)
        .context("unexpected /sessions response")?;
    let id = resolve_session(&sessions, target)?;
    let session = sessions
        .iter()
        .find(|s| s.id == id)
        .context("session disappeared")?;
    let request = cast_request(session, action)?;
    let dispatched = if let Some((route, body)) = request {
        let id = urlencoding::encode(&session.id);
        let reply = api.post(&format!("/cast/{id}/{route}"), body).await?;
        anyhow::ensure!(reply["ok"] == true, "cast dispatch not confirmed");
        reply["dispatched"] != false
    } else {
        false
    };
    let res = json!({
        "ok": true,
        "dispatched": dispatched,
        "session": {
            "id": session.id,
            "user_name": session.user_name,
            "device_name": session.device_name,
        },
    });
    emit(j, &res, |_| {
        let name = if session.device_name.is_empty() {
            &session.id
        } else {
            &session.device_name
        };
        if dispatched {
            println!("sent to {name}");
        } else {
            println!("{name} is already in that state");
        }
    });
    Ok(())
}

/// Validate an action against the session. `None` means there is nothing to change.
fn cast_request(session: &RemoteSession, action: CastCmd) -> Result<Option<(&'static str, Value)>> {
    let playing = || {
        anyhow::ensure!(
            session.now_playing_id.is_some(),
            "nothing is playing on {}",
            session.device_name
        );
        Ok(())
    };
    let supports = |command: &str| {
        anyhow::ensure!(
            session
                .supported_commands
                .as_ref()
                .is_some_and(|all| all.iter().any(|c| c == command)),
            "{} does not advertise {command}",
            session.device_name
        );
        Ok(())
    };
    Ok(Some(match action {
        CastCmd::Play {
            item_id,
            at,
            audio,
            sub,
        } => {
            anyhow::ensure!(
                at.is_none_or(|s| s.is_finite() && s >= 0.0),
                "--at must be zero or more seconds"
            );
            anyhow::ensure!(audio.is_none_or(|i| i >= 0), "invalid audio stream index");
            anyhow::ensure!(
                sub.is_none_or(|i| i >= -1),
                "invalid subtitle stream index (-1 turns subtitles off)"
            );
            (
                "play",
                json!({
                    "item_ids": [item_id],
                    "start_secs": at,
                    "audio_index": audio,
                    "subtitle_index": sub,
                }),
            )
        }
        // Some TV clients toggle on either command, so never send a redundant one.
        CastCmd::Pause => {
            playing()?;
            if session.is_paused {
                return Ok(None);
            }
            ("playstate", json!({ "command": "Pause" }))
        }
        CastCmd::Unpause => {
            playing()?;
            if !session.is_paused {
                return Ok(None);
            }
            ("playstate", json!({ "command": "Unpause" }))
        }
        CastCmd::Stop => {
            playing()?;
            ("stop", json!({}))
        }
        CastCmd::Seek { secs } => {
            playing()?;
            let position = seek_position(&secs, session.position_secs, session.runtime_secs)?;
            (
                "playstate",
                json!({ "command": "Seek", "seek_secs": position }),
            )
        }
        CastCmd::Volume { level } => {
            anyhow::ensure!(level <= 100, "volume must be between 0 and 100");
            supports("SetVolume")?;
            ("volume", json!({ "volume": level }))
        }
        CastCmd::Message { header, text } => {
            anyhow::ensure!(!text.trim().is_empty(), "message text is empty");
            supports("DisplayMessage")?;
            ("message", json!({ "header": header, "text": text }))
        }
    }))
}

/// A leading sign makes the value relative to the reported position.
fn seek_position(input: &str, position: f64, runtime: f64) -> Result<f64> {
    let input = input.trim();
    let secs: f64 = input
        .parse()
        .ok()
        .filter(|s: &f64| s.is_finite())
        .with_context(|| format!("invalid seek '{input}' (use 125, +15 or -10)"))?;
    let wanted = if input.starts_with(['+', '-']) {
        position + secs
    } else {
        secs
    };
    let end = if runtime > 0.0 { runtime } else { f64::MAX };
    Ok(wanted.clamp(0.0, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tv() -> RemoteSession {
        RemoteSession {
            id: "s1".into(),
            device_name: "Fire TV".into(),
            now_playing_id: Some("m1".into()),
            position_secs: 100.0,
            runtime_secs: 200.0,
            supports_remote_control: true,
            supported_commands: Some(vec!["DisplayMessage".into()]),
            ..Default::default()
        }
    }

    #[test]
    fn masks_nested_secrets_once() {
        let mut v = json!({"api_keys": [
            {"access_token": "0123456789abcdef", "app_name": "tv"},
            {"AccessToken": "short"}
        ]});
        mask_keys(&mut v);
        let once = v.clone();
        mask_keys(&mut v);
        assert_eq!(v, once);
        assert_eq!(v["api_keys"][0]["access_token"], "••••••••cdef");
        assert_eq!(v["api_keys"][0]["app_name"], "tv");
        assert_eq!(v["api_keys"][1]["AccessToken"], "••••••••");
    }

    #[test]
    fn seek_sign_is_relative_and_clamped() {
        for (input, want) in [("125", 125.0), ("+15", 115.0), ("-10", 90.0), ("-999", 0.0)] {
            assert_eq!(seek_position(input, 100.0, 200.0).unwrap(), want);
        }
        assert_eq!(seek_position("+999", 100.0, 200.0).unwrap(), 200.0);
        assert_eq!(seek_position("+999", 100.0, 0.0).unwrap(), 1099.0);
        for bad in ["", "NaN", "inf", "-inf", "soon"] {
            assert!(seek_position(bad, 100.0, 200.0).is_err(), "{bad}");
        }
    }

    #[test]
    fn cast_guards_reject_or_skip() {
        let mut session = tv();
        assert!(cast_request(&session, CastCmd::Unpause).unwrap().is_none());
        assert!(cast_request(&session, CastCmd::Volume { level: 40 }).is_err());
        session.supported_commands = Some(vec!["SetVolume".into()]);
        assert_eq!(
            cast_request(&session, CastCmd::Volume { level: 40 }).unwrap(),
            Some(("volume", json!({ "volume": 40 })))
        );
        assert!(cast_request(&session, CastCmd::Volume { level: 101 }).is_err());
        session.now_playing_id = None;
        assert!(cast_request(&session, CastCmd::Pause).is_err());
    }

    #[test]
    fn missing_connection_state_is_not_success() {
        assert!(ui_connected(&json!({ "ok": true })).is_err());
        assert!(!ui_connected(&json!({ "ui_connected": false })).unwrap());
    }

    #[test]
    fn ambiguous_target_lists_candidates() {
        let mut other = tv();
        other.id = "s2".into();
        let sessions = [tv(), other];
        assert_eq!(resolve_session(&sessions, "s2").unwrap(), "s2");
        let err = resolve_session(&sessions, "fire tv")
            .unwrap_err()
            .to_string();
        assert!(err.contains("s1") && err.contains("s2"), "{err}");
    }
}
