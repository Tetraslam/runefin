//! Rune owns playback. The desktop thread can only enqueue commands and read telemetry.
use crate::{client::DaemonReq, state::App};
use rune::{Tx, Waker};
use runefin_core::models::{MediaItem, PlaybackSnapshot};
use runefin_player::PlayerCmd;
use std::sync::{Arc, RwLock, mpsc};
use std::time::Duration;
use tokio::sync::watch;
use zbus::connection::Builder;

mod mpris;
mod output;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputKind {
    Headphones,
    Speakers,
    Other,
}

pub(crate) fn classify_output(sink: &str, active_port: Option<&str>) -> OutputKind {
    let sink = sink.to_ascii_lowercase();
    let port = active_port.unwrap_or("").to_ascii_lowercase();

    let headphone_sink = sink.starts_with("bluez_output.")
        || ["headset", "headphone", "airpods", "buds"]
            .iter()
            .any(|needle| sink.contains(needle));
    let headphone_port = ["headphone", "headset"]
        .iter()
        .any(|needle| port.contains(needle));

    if headphone_sink || headphone_port {
        OutputKind::Headphones
    } else if sink.contains("speaker") || port.contains("speaker") {
        OutputKind::Speakers
    } else {
        OutputKind::Other
    }
}

pub(crate) fn should_pause_on_output_change(prev: OutputKind, next: OutputKind) -> bool {
    prev == OutputKind::Headphones && next != OutputKind::Headphones
}

#[derive(Debug, PartialEq)]
pub(crate) enum MediaControlEvent {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    Seek(i64),
    SetPosition(String, i64),
    HeadphonesDisconnected,
}

#[derive(Clone)]
struct Controls {
    tx: mpsc::Sender<MediaControlEvent>,
    waker: Waker,
}

impl Controls {
    fn send(&self, event: MediaControlEvent) {
        if self.tx.send(event).is_ok() {
            (self.waker)();
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Track {
    path: String,
    title: String,
    album: Option<String>,
    length_us: i64,
    art_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    status: &'static str,
    track: Option<Track>,
    rate: f64,
    volume: f64,
    position_us: i64,
    can_next: bool,
}

type Shared = Arc<RwLock<Snapshot>>;

const PATH: &str = "/org/mpris/MediaPlayer2";
const SAVER: &str = "org.freedesktop.ScreenSaver";
const SAVER_PATH: &str = "/org/freedesktop/ScreenSaver";

fn track_path(id: &str) -> String {
    // Hex keeps arbitrary Jellyfin IDs distinct and valid as D-Bus object paths.
    use std::fmt::Write;
    let mut path = format!("{PATH}/track/t");
    for b in id.bytes() {
        let _ = write!(path, "{b:02x}");
    }
    path
}

fn poster(item: &MediaItem) -> Option<String> {
    let dir = runefin_core::config::cache_dir().join("artwork");
    let (poster, _, width) = crate::views::card_art_spec(item, false);
    for (id, w) in [
        (poster, width),
        (item.poster_item_id(), 400),
        (item.poster_item_id(), 320),
        (&item.id, 640),
    ] {
        let safe = id.replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "_");
        let path = dir.join(format!("{safe}_Primary_{w}.jpg"));
        if path.is_file() {
            return reqwest::Url::from_file_path(path).ok().map(Into::into);
        }
    }
    None
}

fn micros(seconds: f64) -> i64 {
    (seconds.max(0.0) * 1_000_000.0).round() as i64
}

impl Snapshot {
    fn from_playback(pb: &PlaybackSnapshot, item: Option<&MediaItem>, can_next: bool) -> Self {
        let status = if !pb.active {
            "Stopped"
        } else if pb.paused {
            "Paused"
        } else {
            "Playing"
        };
        let track = item.filter(|_| pb.active).map(|item| Track {
            path: track_path(&item.id),
            title: item.name.clone(),
            album: item.series_name.clone(),
            length_us: micros(if pb.duration_secs > 0.0 {
                pb.duration_secs
            } else {
                item.runtime_secs
            }),
            art_url: poster(item),
        });
        Self {
            status,
            track,
            can_next,
            rate: if pb.speed > 0.0 {
                pb.speed.clamp(0.25, 4.0)
            } else {
                1.0
            },
            volume: (pb.volume / 100.0).clamp(0.0, 1.5),
            position_us: micros(pb.position_secs),
        }
    }
}

pub(crate) struct DesktopMedia {
    events: mpsc::Receiver<MediaControlEvent>,
    state: Shared,
    updates: watch::Sender<bool>,
    worker: Option<std::thread::JoinHandle<()>>,
    item_id: Option<String>,
}

impl DesktopMedia {
    pub(crate) fn start(waker: Waker) -> Option<Self> {
        if cfg!(test)
            || std::env::args_os().any(|arg| {
                matches!(
                    arg.to_string_lossy().split('=').next(),
                    Some("--out" | "--snap")
                )
            })
        {
            return None;
        }
        let (tx, events) = mpsc::channel();
        let state = Arc::new(RwLock::new(Snapshot::from_playback(
            &PlaybackSnapshot::default(),
            None,
            false,
        )));
        let shared = state.clone();
        let (updates, mut rx) = watch::channel(false);
        let worker = std::thread::Builder::new()
            .name("desktop-media".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                rt.block_on(async move {
                    let controls = Controls { tx, waker };
                    let output = tokio::spawn(output::watch(controls.clone(), shared.clone()));
                    let login = tokio::spawn(inhibit_login(shared.clone(), rx.clone()));
                    let bus = tokio::spawn(session(controls, shared, rx.clone()));
                    let _ = rx.wait_for(|quit| *quit).await;
                    login.abort();
                    output.abort();
                    let _ = output.await;
                    // A broken bus must not hang shutdown, even during authentication.
                    let _ = tokio::time::timeout(Duration::from_millis(500), bus).await;
                });
            })
            .ok()?;
        Some(Self {
            events,
            state,
            updates,
            worker: Some(worker),
            item_id: None,
        })
    }

    fn update(&mut self, pb: &PlaybackSnapshot, item: Option<&MediaItem>, can_next: bool) {
        let Ok(mut state) = self.state.write() else {
            return;
        };
        let item = item.filter(|i| pb.active && pb.item_id.as_deref() == Some(&i.id));
        let id = item.map(|i| i.id.as_str());
        let mut next = Snapshot::from_playback(pb, None, can_next);
        // Position is read on demand. Never wake the bus task for a frame tick.
        state.position_us = next.position_us;
        state.can_next = can_next;
        if self.item_id.as_deref() != id
            || state.track.as_ref().map(|t| &t.title) != item.map(|i| &i.name)
        {
            self.item_id = id.map(str::to_owned);
            next = Snapshot::from_playback(pb, item, can_next);
        } else {
            // mpv can report duration after the first active snapshot.
            if let Some(track) = &mut state.track
                && pb.duration_secs > 0.0
            {
                track.length_us = micros(pb.duration_secs);
            }
            if state.status == next.status && state.rate == next.rate && state.volume == next.volume
            {
                return;
            }
            next.track = state.track.take();
        }
        *state = next;
        drop(state);
        self.updates.send_replace(false);
    }
}

// Separate from the session bus: logind may be missing or deny idle locks.
async fn inhibit_login(state: Shared, mut rx: watch::Receiver<bool>) -> zbus::Result<()> {
    let conn = Builder::system()?
        .method_timeout(Duration::from_secs(1))
        .build()
        .await?;
    loop {
        let playing = || state.read().is_ok_and(|s| s.status == "Playing");
        if !matches!(rx.wait_for(|quit| *quit || playing()).await, Ok(quit) if !*quit) {
            break;
        }
        let fd = conn
            .call_method(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                "Inhibit",
                &("idle", "Runefin", "Playing video", "block"),
            )
            .await
            .ok()
            .and_then(|r| r.body().deserialize::<zbus::zvariant::OwnedFd>().ok());
        let stop = rx.wait_for(|quit| *quit || !playing()).await;
        drop(fd);
        if !matches!(stop, Ok(quit) if !*quit) {
            break;
        }
    }
    Ok(())
}

impl Drop for DesktopMedia {
    fn drop(&mut self) {
        self.updates.send_replace(true);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

async fn session(
    controls: Controls,
    state: Shared,
    mut rx: watch::Receiver<bool>,
) -> zbus::Result<()> {
    let conn = Builder::session()?
        .method_timeout(Duration::from_secs(1))
        .serve_at(PATH, mpris::Root)?
        .serve_at(PATH, mpris::Player(state.clone(), controls))?
        .build()
        .await?;
    // A second instance can still inhibit idle even when the first owns the name.
    let _ = conn.request_name("org.mpris.MediaPlayer2.runefin").await;
    let mut old = Snapshot::from_playback(&PlaybackSnapshot::default(), None, false);
    let mut cookie = None;
    loop {
        let quit = *rx.borrow_and_update();
        let Ok(new) = state.read().map(|s| s.clone()) else {
            break;
        };
        let inhibited = !quit && new.status == "Playing";
        if inhibited && old.status != "Playing" {
            cookie = conn
                .call_method(
                    Some(SAVER),
                    SAVER_PATH,
                    Some(SAVER),
                    "Inhibit",
                    &("Runefin", "Playing video"),
                )
                .await
                .ok()
                .and_then(|r| r.body().deserialize::<u32>().ok());
        } else if !inhibited && let Some(id) = cookie.take() {
            let _ = conn
                .call_method(Some(SAVER), SAVER_PATH, Some(SAVER), "UnInhibit", &(id,))
                .await;
        }
        if quit {
            break;
        }
        let _ = mpris::notify(&conn, &old, &new).await;
        old = new;
        if rx.changed().await.is_err() {
            break;
        }
    }
    Ok(())
}

impl App {
    pub(crate) fn poll_desktop(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        while let Some(event) = self.desktop.as_ref().and_then(|d| d.events.try_recv().ok()) {
            if let Some(cmd) = self.media_command(event, tx)
                && let Some(player) = &self.player
            {
                player.send(cmd);
            }
            changed = true;
        }
        if let Some(desktop) = &mut self.desktop {
            desktop.update(
                &self.playback,
                self.active_item.as_ref(),
                !self.queue.is_empty() || self.up_next_countdown.is_some(),
            );
        }
        changed
    }

    fn media_command(&mut self, event: MediaControlEvent, tx: &mut Tx) -> Option<PlayerCmd> {
        use MediaControlEvent::*;
        if !self.playback.active {
            return None;
        }
        match event {
            Play => Some(PlayerCmd::SetPaused(false)),
            Pause => Some(PlayerCmd::SetPaused(true)),
            PlayPause => Some(PlayerCmd::TogglePause),
            Stop => {
                self.stop_playback();
                None
            }
            Next => {
                if !self.queue.is_empty() || !self.play_up_next() {
                    self.send(DaemonReq::QueuePopAndPlay);
                }
                None
            }
            Previous => {
                self.trigger_line_rewind();
                None
            }
            Seek(us) => Some(PlayerCmd::SeekRelative(us as f64 / 1e6)),
            SetPosition(path, us) => {
                let id = self.playback.item_id.as_deref()?;
                (us >= 0 && path == track_path(id))
                    .then_some(PlayerCmd::SeekAbsolute(us as f64 / 1e6))
            }
            HeadphonesDisconnected if !self.playback.paused => {
                self.toast("Paused — headphones disconnected", None, tx);
                Some(PlayerCmd::SetPaused(true))
            }
            HeadphonesDisconnected => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::DaemonBridge;
    use MediaControlEvent::*;

    #[test]
    fn desktop_stays_off_in_tests() {
        assert!(DesktopMedia::start(Arc::new(|| {})).is_none());
    }

    #[test]
    fn telemetry_is_readable_without_position_notifications() {
        let (updates, mut rx) = watch::channel(false);
        let mut pb = PlaybackSnapshot::default();
        let initial = Snapshot::from_playback(&pb, None, false);
        assert_eq!(initial.status, "Stopped");
        let mut desktop = DesktopMedia {
            events: mpsc::channel().1,
            state: Arc::new(RwLock::new(initial)),
            updates,
            worker: None,
            item_id: None,
        };
        let item = MediaItem {
            id: "episode/1".into(),
            name: "Pilot".into(),
            series_name: Some("Series".into()),
            runtime_secs: 60.0,
            ..Default::default()
        };
        pb.active = true;
        pb.item_id = Some(item.id.clone());
        pb.volume = 150.;
        pb.speed = 1.25;
        desktop.update(&pb, Some(&item), true);
        assert!(rx.has_changed().unwrap());
        rx.borrow_and_update();
        pb.position_secs = 1.125;
        desktop.update(&pb, Some(&item), true);
        assert!(!rx.has_changed().unwrap());
        {
            let state = desktop.state.read().unwrap();
            assert_eq!(state.status, "Playing");
            assert_eq!(
                (state.rate, state.volume, state.position_us),
                (1.25, 1.5, 1_125_000)
            );
            let track = state.track.as_ref().unwrap();
            assert_eq!(track.album.as_deref(), Some("Series"));
            assert_eq!(track.length_us, 60_000_000);
        }
        pb.paused = true;
        desktop.update(&pb, Some(&item), true);
        assert!(rx.has_changed().unwrap());
        assert_eq!(desktop.state.read().unwrap().status, "Paused");
    }

    #[test]
    fn desktop_dispatch_obeys_current_playback_and_track() {
        let mut app = App::new();
        let mut tx = Tx::default();
        let (send, requests) = mpsc::channel();
        app.bridge = Some(DaemonBridge {
            tx: send,
            rx: mpsc::channel().1,
            base_url: String::new(),
        });
        assert!(app.media_command(HeadphonesDisconnected, &mut tx).is_none());
        app.playback.active = true;
        app.playback.item_id = Some("current".into());
        app.playback.paused = false;
        assert!(matches!(
            app.media_command(PlayPause, &mut tx),
            Some(PlayerCmd::TogglePause)
        ));
        assert!(matches!(
            app.media_command(Seek(-1_250_000), &mut tx),
            Some(PlayerCmd::SeekRelative(-1.25))
        ));
        assert!(
            app.media_command(SetPosition(track_path("old"), 0), &mut tx)
                .is_none()
        );
        assert!(matches!(
            app.media_command(SetPosition(track_path("current"), 500_000), &mut tx),
            Some(PlayerCmd::SeekAbsolute(0.5))
        ));
        app.media_command(Next, &mut tx);
        assert!(matches!(
            requests.try_recv(),
            Ok(DaemonReq::QueuePopAndPlay)
        ));
        assert!(matches!(
            app.media_command(HeadphonesDisconnected, &mut tx),
            Some(PlayerCmd::SetPaused(true))
        ));
        app.playback.paused = true;
        assert!(app.media_command(HeadphonesDisconnected, &mut tx).is_none());
    }
}
