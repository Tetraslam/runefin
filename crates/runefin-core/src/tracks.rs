//! Bind one direct-play source to one observed mpv track list. Rebuild on every
//! load or track-list change; never carry sidecar registrations across loads.
use crate::{ExternalSubtitle, MediaStream, MpvTrack};

#[derive(Debug, Default)]
pub struct TrackMap {
    // Jellyfin indices are source-wide; mpv IDs are scoped to a kind.
    bindings: Vec<(i32, &'static str, i32)>,
}

impl TrackMap {
    /// FFmpeg `0:s:N` / `0:a:N` ordinal for this same direct-play source.
    /// External rows have no ordinal, even if Jellyfin prepended them.
    pub fn embedded_ordinal(
        streams: &[MediaStream],
        stream_type: &str,
        jf_index: i32,
    ) -> Option<i32> {
        let mut candidates = streams.iter().filter(|s| s.index == jf_index);
        let stream = candidates.next()?;
        if jf_index < 0
            || candidates.next().is_some()
            || stream.is_external
            || stream.stream_type != stream_type
        {
            return None;
        }
        let mut indices: Vec<_> = streams
            .iter()
            .filter(|s| !s.is_external && s.stream_type == stream_type)
            .map(|s| s.index)
            .collect();
        indices.sort_unstable();
        if indices[0] < 0 || indices.windows(2).any(|w| w[0] == w[1]) {
            return None;
        }
        indices.binary_search(&jf_index).ok()?.try_into().ok()
    }

    pub fn mpv_id(&self, jf_index: i32) -> Option<i32> {
        self.bindings.iter().find(|b| b.0 == jf_index).map(|b| b.2)
    }

    pub fn jf_index(&self, kind: &str, mpv_id: i32) -> Option<i32> {
        self.bindings
            .iter()
            .find(|b| b.1 == kind && b.2 == mpv_id)
            .map(|b| b.0)
    }

    /// Ambiguous or inconsistent rows remain unbound. `sidecars` must be the
    /// trusted descriptors registered for this load, not Jellyfin DeliveryUrls.
    pub fn resolve(
        streams: &[MediaStream],
        live: &[MpvTrack],
        sidecars: &[ExternalSubtitle],
    ) -> Self {
        let mut map = Self::default();
        if streams
            .iter()
            .enumerate()
            .any(|(i, s)| s.index < 0 || streams[..i].iter().any(|p| p.index == s.index))
            || live.iter().enumerate().any(|(i, t)| {
                t.id <= 0 || live[..i].iter().any(|p| p.kind == t.kind && p.id == t.id)
            })
        {
            return map;
        }
        // Some servers prepend external rows and renumber every demux index.
        // Require a single source-wide alignment anchored by the video.
        let prefix = streams.iter().filter(|s| s.is_external).count() as i32;
        let contiguous =
            (0..prefix).all(|idx| streams.iter().any(|s| s.index == idx && s.is_external));
        let aligned = |offset: i32| {
            live.iter()
                .any(|t| !t.external && t.kind == "video" && t.ff_index.is_some())
                && live
                    .iter()
                    .filter(|t| !t.external && t.ff_index.is_some())
                    .all(|t| {
                        streams.iter().any(|s| {
                            !s.is_external
                                && s.index >= offset
                                && Some(s.index - offset) == t.ff_index
                                && compatible(s, t)
                        })
                    })
        };
        let offset = match (aligned(0), prefix > 0 && contiguous && aligned(prefix)) {
            (true, false) => Some(0),
            (false, true) => Some(prefix),
            _ => None,
        };
        let matches = |s: &MediaStream, t: &MpvTrack| {
            if s.is_external {
                return t.external
                    && t.kind == "sub"
                    && s.stream_type == "Subtitle"
                    && sidecars.iter().any(|sub| {
                        sub.jf_index == s.index
                            && !sub.url.is_empty()
                            && t.external_filename.as_deref() == Some(sub.url.as_str())
                    });
            }
            if t.external || !compatible(s, t) {
                return false;
            }
            if let (Some(base), Some(ff)) = (offset, t.ff_index) {
                return ff >= 0 && s.index - base == ff;
            }
            // Kind alone is never evidence, even with a single candidate.
            !s.codec.is_empty()
                && t.codec.as_deref().is_some_and(|c| !c.is_empty())
                && s.is_forced == t.is_forced
                && s.is_default == t.is_default
        };
        for s in streams {
            let mut candidates = live.iter().filter(|t| matches(s, t));
            if let Some(t) = candidates.next()
                && candidates.next().is_none()
                && streams.iter().filter(|other| matches(other, t)).count() == 1
                && let Some(kind) = kind(s)
            {
                map.bindings.push((s.index, kind, t.id));
            }
        }
        map
    }
}

fn kind(s: &MediaStream) -> Option<&'static str> {
    match s.stream_type.as_str() {
        "Video" => Some("video"),
        "Audio" => Some("audio"),
        "Subtitle" => Some("sub"),
        _ => None,
    }
}

fn codec(c: &str) -> &str {
    match c {
        "subrip" => "srt",
        "ssa" => "ass",
        "webvtt" => "vtt",
        "hdmv_pgs_subtitle" => "pgs",
        _ => c,
    }
}

fn compatible(s: &MediaStream, t: &MpvTrack) -> bool {
    kind(s) == Some(t.kind.as_str())
        && t.codec.as_deref().is_none_or(|c| {
            c.is_empty()
                || s.codec.is_empty()
                || codec(&c.to_ascii_lowercase()) == codec(&s.codec.to_ascii_lowercase())
        })
        && s.channels.zip(t.channels).is_none_or(|(a, b)| a == b)
        && s.title
            .as_deref()
            .zip(t.title.as_deref())
            .is_none_or(|(a, b)| a.trim().eq_ignore_ascii_case(b.trim()))
        && s.language
            .as_deref()
            .zip(t.lang.as_deref())
            .is_none_or(|(a, b)| {
                let a = a.to_ascii_lowercase();
                let b = b.to_ascii_lowercase();
                language(&a) == language(&b)
                    || matches!(a.as_str(), "" | "und")
                    || matches!(b.as_str(), "" | "und")
            })
}

fn language(tag: &str) -> &str {
    match tag.split(['-', '_']).next().unwrap_or_default() {
        "eng" => "en",
        "jpn" => "ja",
        "kor" => "ko",
        "fra" | "fre" => "fr",
        "zho" | "chi" => "zh",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unindexed_track_needs_unique_compatible_evidence() {
        let stream = MediaStream {
            index: 0,
            stream_type: "Subtitle".into(),
            codec: "subrip".into(),
            language: Some("eng".into()),
            ..Default::default()
        };
        let mut tracks = vec![MpvTrack {
            id: 9,
            kind: "sub".into(),
            codec: Some("srt".into()),
            lang: Some("en-US".into()),
            ..Default::default()
        }];
        let bind = |live: &[MpvTrack]| {
            TrackMap::resolve(std::slice::from_ref(&stream), live, &[]).mpv_id(0)
        };
        assert_eq!(bind(&tracks), Some(9));
        tracks[0].lang = Some("fra".into());
        assert_eq!(bind(&tracks), None);
        tracks[0].lang = Some("en".into());
        tracks.push(tracks[0].clone());
        assert_eq!(bind(&tracks), None);
        tracks[1].id = 3;
        assert_eq!(bind(&tracks), None);
    }

    #[test]
    fn sidecar_prefix_and_duplicate_dialogue_tracks() {
        let streams: Vec<_> = [
            "Subtitle", "Subtitle", "Subtitle", "Video", "Audio", "Subtitle", "Subtitle",
        ]
        .iter()
        .enumerate()
        .map(|(i, k)| MediaStream {
            index: i as i32,
            stream_type: k.to_string(),
            is_external: i < 3,
            codec: match *k {
                "Subtitle" => "ass",
                "Audio" => "aac",
                _ => "h264",
            }
            .into(),
            ..Default::default()
        })
        .collect();
        let mut live: Vec<_> = [("video", 1), ("audio", 1), ("sub", 7), ("sub", 2)]
            .iter()
            .enumerate()
            .map(|(i, (kind, id))| MpvTrack {
                id: *id,
                kind: kind.to_string(),
                ff_index: Some(i as i32),
                codec: Some(streams[i + 3].codec.clone()),
                ..Default::default()
            })
            .collect();
        let registered = ExternalSubtitle {
            jf_index: 2,
            url: "http://127.0.0.1/proxy/subtitle/item/2".into(),
            ..Default::default()
        };
        live.push(MpvTrack {
            kind: "sub".into(),
            external: true,
            id: 8,
            external_filename: Some(registered.url.clone()),
            ..Default::default()
        });
        let map = TrackMap::resolve(&streams, &live, &[registered]);
        assert_eq!(map.jf_index("audio", 1), Some(4));
        assert_eq!(map.jf_index("video", 1), Some(3));
        assert_eq!(map.mpv_id(6), Some(2));
        assert_eq!(map.mpv_id(2), Some(8));
        assert_eq!(map.mpv_id(0), None);
        assert_eq!(TrackMap::embedded_ordinal(&streams, "Subtitle", 6), Some(1));
        assert_eq!(TrackMap::embedded_ordinal(&streams, "Subtitle", 2), None);

        live[0].ff_index = None;
        let unverified = TrackMap::resolve(&streams, &live, &[]);
        assert_eq!(unverified.mpv_id(6), None);
        assert_eq!(unverified.jf_index("sub", 8), None);
    }
}
