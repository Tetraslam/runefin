use super::{Controls, MediaControlEvent, PATH, Shared, Snapshot, Track};
use std::collections::HashMap;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedValue, Str, Value};

const MIN_RATE: f64 = 0.25;
const MAX_RATE: f64 = 4.0;

pub(super) struct Root;

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    #[zbus(property(emits_changed_signal = "const"))]
    fn identity(&self) -> String {
        "Runefin".into()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn desktop_entry(&self) -> String {
        "runefin".into()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_uri_schemes(&self) -> Vec<String> {
        vec!["runefin".into()]
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_quit(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn has_track_list(&self) -> bool {
        false
    }

    fn raise(&self) {}

    fn quit(&self) {}
}

pub(super) struct Player(pub(super) Shared, pub(super) Controls);

impl Player {
    fn snapshot(&self) -> std::sync::RwLockReadGuard<'_, Snapshot> {
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    #[zbus(property)]
    fn playback_status(&self) -> String {
        self.snapshot().status.to_string()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn loop_status(&self) -> String {
        "None".into()
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        self.snapshot().rate
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn shuffle(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        metadata(self.snapshot().track.as_ref())
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.snapshot().volume
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        self.snapshot().position_us
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn minimum_rate(&self) -> f64 {
        MIN_RATE
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn maximum_rate(&self) -> f64 {
        MAX_RATE
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn can_go_next(&self) -> bool {
        self.snapshot().can_next
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_go_previous(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn can_play(&self) -> bool {
        self.snapshot().status != "Stopped"
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn can_pause(&self) -> bool {
        self.snapshot().status != "Stopped"
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn can_seek(&self) -> bool {
        self.snapshot().status != "Stopped"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }

    fn next(&self) {
        self.1.send(MediaControlEvent::Next);
    }

    fn previous(&self) {
        self.1.send(MediaControlEvent::Previous);
    }

    fn pause(&self) {
        self.1.send(MediaControlEvent::Pause);
    }

    fn play_pause(&self) {
        self.1.send(MediaControlEvent::PlayPause);
    }

    fn stop(&self) {
        self.1.send(MediaControlEvent::Stop);
    }

    fn play(&self) {
        self.1.send(MediaControlEvent::Play);
    }

    fn seek(&self, offset: i64) {
        self.1.send(MediaControlEvent::Seek(offset));
    }

    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        self.1.send(MediaControlEvent::SetPosition(
            track_id.to_string(),
            position,
        ));
    }

    fn open_uri(&self, uri: String) {
        let _ = uri;
    }
}

pub(super) async fn notify(
    conn: &zbus::Connection,
    old: &Snapshot,
    new: &Snapshot,
) -> zbus::Result<()> {
    let mut changed = HashMap::new();
    if old.status != new.status {
        changed.insert("PlaybackStatus", Value::from(new.status));
    }
    fn identity(t: &Track) -> (&str, &str) {
        (&t.path, &t.title)
    }
    if old.track.as_ref().map(identity) != new.track.as_ref().map(identity) {
        changed.insert("Metadata", Value::from(metadata(new.track.as_ref())));
    }
    if old.rate != new.rate {
        changed.insert("Rate", Value::from(new.rate));
    }
    if old.volume != new.volume {
        changed.insert("Volume", Value::from(new.volume));
    }
    if !changed.is_empty() {
        zbus::fdo::Properties::properties_changed(
            &SignalEmitter::new(conn, PATH)?,
            <Player as zbus::object_server::Interface>::name(),
            changed,
            Default::default(),
        )
        .await?;
    }
    Ok(())
}

fn metadata(track: Option<&Track>) -> HashMap<String, OwnedValue> {
    let Some(track) = track else {
        return HashMap::new();
    };
    let Ok(path) = ObjectPath::try_from(track.path.as_str()) else {
        return HashMap::new();
    };
    let mut meta = HashMap::new();
    meta.insert("mpris:trackid".to_string(), OwnedValue::from(path));
    meta.insert(
        "xesam:title".to_string(),
        Str::from(track.title.as_str()).into(),
    );
    if let Some(album) = &track.album {
        meta.insert("xesam:album".to_string(), Str::from(album.as_str()).into());
    }
    meta.insert("mpris:length".to_string(), track.length_us.into());
    if let Some(art_url) = &track.art_url {
        meta.insert(
            "mpris:artUrl".to_string(),
            Str::from(art_url.as_str()).into(),
        );
    }
    meta
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_signatures_and_wakeups() {
        use std::sync::{Arc, RwLock, mpsc};
        use zbus::object_server::Interface;
        let (tx, events) = mpsc::channel();
        let (wake, wakes) = mpsc::channel();
        let player = Player(
            Arc::new(RwLock::new(Snapshot::from_playback(
                &Default::default(),
                None,
                false,
            ))),
            Controls {
                tx,
                waker: Arc::new(move || wake.send(()).unwrap()),
            },
        );
        let mut xml = String::new();
        Root.introspect_to_writer(&mut xml, 0);
        player.introspect_to_writer(&mut xml, 0);
        for signature in [
            r#"property name="SupportedUriSchemes" type="as""#,
            r#"property name="PlaybackStatus" type="s""#,
            r#"property name="Metadata" type="a{sv}""#,
            r#"property name="Position" type="x""#,
            r#"method name="PlayPause""#,
            r#"method name="SetPosition""#,
            r#"arg name="track_id" type="o""#,
            r#"arg name="offset" type="x""#,
            r#"arg name="position" type="x""#,
        ] {
            assert!(xml.contains(signature), "{signature} missing in {xml}");
        }
        player.play_pause();
        player.seek(-10);
        player.next();
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [
                MediaControlEvent::PlayPause,
                MediaControlEvent::Seek(-10),
                MediaControlEvent::Next
            ]
        );
        assert_eq!(wakes.try_iter().count(), 3);
    }

    fn full_track() -> Track {
        Track {
            path: super::super::track_path("album/01.flac"),
            title: "Opening".into(),
            album: Some("OST".into()),
            length_us: 123_456_789,
            art_url: Some("file:///art.jpg".into()),
        }
    }

    #[test]
    fn metadata_maps_track_fields() {
        let track = full_track();
        let meta = metadata(Some(&track));
        assert_eq!(meta.len(), 5);
        let id = ObjectPath::try_from(meta["mpris:trackid"].try_clone().unwrap()).unwrap();
        assert_eq!(id.as_str(), track.path);
        assert_eq!(
            String::try_from(meta["xesam:title"].try_clone().unwrap()).unwrap(),
            "Opening"
        );
        assert_eq!(
            String::try_from(meta["xesam:album"].try_clone().unwrap()).unwrap(),
            "OST"
        );
        assert_eq!(
            i64::try_from(meta["mpris:length"].try_clone().unwrap()).unwrap(),
            123_456_789
        );
        assert_eq!(
            String::try_from(meta["mpris:artUrl"].try_clone().unwrap()).unwrap(),
            "file:///art.jpg"
        );
    }

    #[test]
    fn metadata_omits_missing_optional_fields() {
        let track = Track {
            path: super::super::track_path("solo.ogg"),
            title: "Solo".into(),
            album: None,
            length_us: 1_000,
            art_url: None,
        };
        let meta = metadata(Some(&track));
        assert_eq!(meta.len(), 3);
        assert!(meta.contains_key("mpris:trackid"));
        assert!(meta.contains_key("xesam:title"));
        assert!(meta.contains_key("mpris:length"));
        assert!(!meta.contains_key("xesam:album"));
        assert!(!meta.contains_key("mpris:artUrl"));
    }

    #[test]
    fn metadata_empty_without_track() {
        assert!(metadata(None).is_empty());
    }
}
