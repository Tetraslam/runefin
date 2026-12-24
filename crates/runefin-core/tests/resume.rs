use runefin_core::{ExternalSubtitle, MpvTrack, PlaybackSnapshot, TrackMap, decider, jellyfin};
use serde_json::json;

#[tokio::test]
async fn resumed_dub_and_sidecar_beat_original_language_inference() {
    let item = jellyfin::parse_item(&json!({
        "Id":"movie", "OriginalLanguage":"cn",
        "UserData":{"PlaybackPositionTicks": 150000000},
        "MediaSources":[{"Id":"movie","DefaultAudioStreamIndex":3,"DefaultSubtitleStreamIndex":0,
            "MediaStreams":[
                {"Index":0,"Type":"Subtitle","Codec":"srt","Language":"fra","IsExternal":true},
                {"Index":2,"Type":"Audio","Codec":"aac","Language":"yue","IsOriginal":true},
                {"Index":3,"Type":"Audio","Codec":"aac","Language":"eng","IsDefault":true}
            ]}]
    }));
    let decision = decider::decide_tracks(&item, None, None).await;
    assert_eq!(decision.audio_index, Some(3));
    assert_eq!(decision.subtitle_index, Some(0));
}

#[tokio::test]
async fn resume_uses_source_defaults_and_reports_observed_ids_separately() {
    let item = jellyfin::parse_item(&json!({
        "Id": "episode", "SeriesName": "Nichijou",
        "UserData": {"PlaybackPositionTicks": 4200000000_i64},
        "MediaSources": [{
            "Id": "release", "DefaultAudioStreamIndex": 4, "DefaultSubtitleStreamIndex": 2,
            "MediaStreams": [
                {"Index":0,"Type":"Subtitle","Language":"eng","Codec":"ass","IsExternal":true},
                {"Index":1,"Type":"Subtitle","Language":"fra","Codec":"srt","IsExternal":true},
                {"Index":2,"Type":"Subtitle","Language":"eng","Codec":"srt","IsExternal":true,
                 "DeliveryUrl":"/secret?api_key=do-not-copy"},
                {"Index":3,"Type":"Video","Codec":"h264"},
                {"Index":4,"Type":"Audio","Language":"jpn","Codec":"aac"}
            ]
        }]
    }));
    assert_eq!(item.position_secs, 420.0);
    assert!(
        !serde_json::to_string(&item)
            .unwrap()
            .contains("do-not-copy")
    );
    let decision = decider::decide_tracks(&item, None, None).await;
    assert_eq!(
        (decision.audio_index, decision.subtitle_index),
        (Some(4), Some(2))
    );

    let url = "http://127.0.0.1/proxy/subtitle/episode/2";
    let sidecar = ExternalSubtitle {
        jf_index: 2,
        url: url.into(),
        ..Default::default()
    };
    let tracks: Vec<MpvTrack> = serde_json::from_value(json!([
        {"type":"video","id":1,"ff-index":0,"codec":"h264"},
        {"type":"audio","id":1,"ff-index":1,"codec":"aac","lang":"ja","selected":true},
        {"type":"sub","id":5,"external":true,"external-filename":url,"selected":true}
    ]))
    .unwrap();
    let map = TrackMap::resolve(&item.streams, &tracks, &[sidecar]);
    let selected = |kind: &str| {
        tracks
            .iter()
            .find(|t| t.kind == kind && t.selected)
            .unwrap()
            .id
    };
    let audio = selected("audio");
    let sub = selected("sub");
    let state = PlaybackSnapshot {
        load_gen: 3,
        tracks,
        audio_index: Some(audio),
        subtitle_index: Some(sub),
        active_audio_jf_index: map.jf_index("audio", audio),
        active_sub_jf_index: map.jf_index("sub", sub),
        ..Default::default()
    };
    assert_eq!(
        (state.audio_index, state.subtitle_index),
        (Some(1), Some(5))
    );
    assert_eq!(state.active_audio_jf_index, decision.audio_index);
    assert_eq!(state.active_sub_jf_index, decision.subtitle_index);
    assert!(!serde_json::to_string(&state).unwrap().contains(url));
}
