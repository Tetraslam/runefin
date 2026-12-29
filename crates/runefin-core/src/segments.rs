//! Chapter-based intro/outro/recap/preview inference.
//!
//! The server (`MediaSegments`) always wins. Inference only reads chapter names
//! and, for generic chapter labels on anime episodes, the shape of the chapter
//! timeline. Nothing here mutates server data.

use crate::models::{MediaItem, MediaSegment};

const INTRO: &str = "Intro";
const OUTRO: &str = "Outro";
const RECAP: &str = "Recap";
const PREVIEW: &str = "Preview";

pub fn infer_segments(item: &MediaItem) -> Vec<MediaSegment> {
    let runtime = item.runtime_secs;
    let mut chapters: Vec<_> = item
        .chapters
        .iter()
        .enumerate()
        .filter(|(_, ch)| ch.start_secs.is_finite() && ch.start_secs >= 0.0)
        .map(|(idx, ch)| (idx, ch.start_secs, normalize(&ch.name)))
        .collect();
    chapters.sort_by(|a, b| a.1.total_cmp(&b.1));

    // A literal Intro is often story before the actual OP, even if it lasts 90s.
    let has_op = chapters
        .iter()
        .any(|(_, _, name)| is_explicit_opening(name));
    let generic = item.item_type == "Episode"
        && (1050.0..=1980.0).contains(&runtime)
        && is_anime_signal(item);
    let mut opening = None;
    let mut ending = None;
    let mut out = Vec::new();
    for (pos, (idx, start, name)) in chapters.iter().enumerate() {
        let start = *start;
        let mut end = chapters.get(pos + 1).map_or(runtime, |next| next.1);
        if runtime > 0.0 {
            end = end.min(runtime);
        }
        let duration = end - start;
        if !duration.is_finite() || duration <= 0.0 {
            continue;
        }
        let segment = |kind: &str, source: &str| MediaSegment {
            id: format!("{source}-{idx}"),
            kind: kind.into(),
            start_secs: start,
            end_secs: end,
            source: source.into(),
        };
        if let Some(kind) = explicit_kind(name) {
            if accept_explicit_duration(kind, duration) {
                out.push(segment(kind, "chapter"));
            }
        } else if name == "intro" && !has_op && (15.0..=150.0).contains(&duration) {
            out.push(segment(INTRO, "chapter"));
        } else if generic && is_generic_chapter(name) {
            if opening.is_none() && start <= 360.0 && (82.0..=98.0).contains(&duration) {
                opening = Some(segment(INTRO, "chapter-heuristic"));
            }
            if start > runtime * 0.65
                && start >= runtime - 320.0
                && (60.0..=105.0).contains(&duration)
            {
                ending = Some(segment(OUTRO, "chapter-heuristic"));
            }
        }
    }
    // Sorted adjacent chapters cannot overlap. Named chapters take priority.
    for candidate in [opening, ending].into_iter().flatten() {
        if !out.iter().any(|s| s.kind == candidate.kind) {
            out.push(candidate);
        }
    }
    out.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    out
}

/// Server kinds win even when their times differ. Never cover another segment.
pub fn merge_segments(
    mut jellyfin: Vec<MediaSegment>,
    mut inferred: Vec<MediaSegment>,
) -> Vec<MediaSegment> {
    let server_count = jellyfin.len();
    inferred.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    for seg in inferred {
        if !seg.start_secs.is_finite()
            || !seg.end_secs.is_finite()
            || seg.start_secs < 0.0
            || seg.end_secs <= seg.start_secs
        {
            continue;
        }
        if jellyfin[..server_count]
            .iter()
            .any(|s| s.kind.trim().eq_ignore_ascii_case(seg.kind.trim()))
            || jellyfin
                .iter()
                .any(|s| seg.start_secs < s.end_secs && s.start_secs < seg.end_secs)
        {
            continue;
        }
        jellyfin.push(seg);
    }
    jellyfin.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    jellyfin
}

fn normalize(name: &str) -> String {
    let mut s = name.trim();
    // Some catalogs wrap chapter labels in straight or typographic quotes.
    loop {
        let mut chars = s.chars();
        let (Some(first), Some(last)) = (chars.next(), chars.next_back()) else {
            break;
        };
        let paired = matches!(
            (first, last),
            ('"', '"') | ('\'', '\'') | ('“', '”') | ('‘', '’') | ('「', '」') | ('『', '』')
        );
        if !paired {
            break;
        }
        s = s[first.len_utf8()..s.len() - last.len_utf8()].trim();
    }
    s.to_lowercase()
}

fn explicit_kind(lower: &str) -> Option<&'static str> {
    if is_explicit_opening(lower) {
        Some(INTRO)
    } else if is_explicit_outro(lower) {
        Some(OUTRO)
    } else if matches!(lower, "recap" | "previously" | "previously on") {
        Some(RECAP)
    } else if matches!(
        lower,
        "preview"
            | "next"
            | "next episode"
            | "next time"
            | "prochain épisode"
            | "prochain episode"
            | "予告"
    ) {
        Some(PREVIEW)
    } else {
        None
    }
}

fn is_explicit_opening(lower: &str) -> bool {
    if matches!(
        lower,
        "ncop" | "title sequence" | "main title" | "オープニング"
    ) {
        return true;
    }
    // Fansub prefixes
    // ("OP - Song", "Opening Theme", ...), catalog names like
    // "Opening: Eir Aoi - Sirius", plus OP1/OP2.
    if has_fansub_prefix(lower, "op") || has_fansub_prefix(lower, "opening") {
        return true;
    }
    lower
        .strip_prefix("op")
        .is_some_and(numbered_or_separator_alias)
}

fn is_explicit_outro(lower: &str) -> bool {
    if matches!(
        lower,
        "outro" | "credits" | "staff roll" | "nced" | "エンディング"
    ) {
        return true;
    }
    // Fansub prefixes ("Ending Theme", "End Credits 1", ...), catalog
    // names like "Ending: Miku Sawai - ...", plus ED1/ED2.
    if has_fansub_prefix(lower, "ending") || lower.starts_with("end credits") {
        return true;
    }
    lower
        .strip_prefix("ed")
        .is_some_and(numbered_or_separator_alias)
}

/// Matches an exact alias, the old whitespace-led fansub prefix (`OP - Song`,
/// `Ending Theme`), or a punctuation tail (`Opening: ...`), but not a longer
/// word (`Operation`, `Endingless`).
fn has_fansub_prefix(lower: &str, base: &str) -> bool {
    let Some(rest) = lower.strip_prefix(base) else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    if rest.starts_with(char::is_whitespace) {
        return true;
    }
    rest.chars().next().is_some_and(|c| !c.is_alphanumeric())
}

/// True when an alias suffix is a number (`OP1`, `ED 2`, `OP1/2`) or a
/// separator-led tail (`ED - Song`), but not a longer word (`Operation`).
fn numbered_or_separator_alias(rest: &str) -> bool {
    let rest = rest.trim_start();
    let Some(first) = rest.chars().next() else {
        return true;
    };
    if first.is_ascii_digit() {
        let tail = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        let tail = tail.trim_start();
        return tail.is_empty() || tail.chars().next().is_some_and(|c| !c.is_alphanumeric());
    }
    !first.is_alphanumeric()
}

fn accept_explicit_duration(kind: &str, dur: f64) -> bool {
    match kind {
        INTRO => (12.0..=210.0).contains(&dur),
        OUTRO => (12.0..=300.0).contains(&dur),
        PREVIEW => (5.0..=90.0).contains(&dur),
        RECAP => dur > 0.0,
        _ => false,
    }
}

fn is_generic_chapter(lower: &str) -> bool {
    if lower.is_empty() {
        return true;
    }
    for prefix in ["chapter", "chapitre", "scene"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let rest = rest.trim_start();
            let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
            if digits > 0 && rest[digits..].trim().is_empty() {
                return true;
            }
        }
    }
    false
}

fn is_anime_signal(item: &MediaItem) -> bool {
    let is_japanese = |lang: &str| matches!(lang.trim().to_lowercase().as_str(), "jpn" | "ja");
    if item
        .genres
        .iter()
        .any(|g| matches!(g.trim().to_lowercase().as_str(), "animation" | "anime"))
    {
        return true;
    }
    if item.streams.iter().any(|s| {
        s.stream_type.eq_ignore_ascii_case("audio")
            && s.language.as_deref().is_some_and(is_japanese)
    }) {
        return true;
    }
    [
        item.path.as_deref(),
        item.series_name.as_deref(),
        item.library_name.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|name| name.to_lowercase().contains("anime"))
}

#[cfg(test)]
mod tests {
    //! Synthetic chapter fixtures covering the observed naming patterns. These
    //! are hand-built test inputs, not captured library payloads.

    use super::*;
    use crate::models::{Chapter, MediaStream};

    fn chapter(start: f64, name: &str) -> Chapter {
        Chapter {
            start_secs: start,
            name: name.to_string(),
        }
    }

    fn episode(title: &str, runtime: f64, chapters: &[(f64, &str)]) -> MediaItem {
        let mut item = MediaItem {
            id: "ep".into(),
            name: title.into(),
            item_type: "Episode".into(),
            runtime_secs: runtime,
            ..Default::default()
        };
        item.chapters = chapters
            .iter()
            .map(|(start, name)| chapter(*start, name))
            .collect();
        item
    }

    /// Catalog chapter timings with generic labels.
    fn generic_episode(title: &str, runtime: f64, starts: &[f64]) -> MediaItem {
        let mut item = MediaItem {
            id: "ep".into(),
            name: title.into(),
            item_type: "Episode".into(),
            runtime_secs: runtime,
            ..Default::default()
        };
        item.genres = vec!["Animation".into()];
        item.chapters = starts
            .iter()
            .enumerate()
            .map(|(i, start)| chapter(*start, &format!("Chapter {}", i + 1)))
            .collect();
        item
    }

    fn kinds(item: &MediaItem) -> Vec<(String, f64, f64, String)> {
        infer_segments(item)
            .into_iter()
            .map(|s| (s.kind, s.start_secs, s.end_secs, s.source))
            .collect()
    }

    fn approx(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-6,
            "expected {expected}, got {actual}"
        );
    }

    fn assert_segments(item: &MediaItem, expected: &[(&str, f64, f64, &str)]) {
        let actual = kinds(item);
        assert_eq!(
            actual.len(),
            expected.len(),
            "expected {expected:?}, got {actual:?}"
        );
        for (got, want) in actual.iter().zip(expected.iter()) {
            assert_eq!(got.0, want.0);
            approx(got.1, want.1);
            approx(got.2, want.2);
            assert_eq!(got.3, want.3);
        }
    }

    #[test]
    fn explicit_opening_aliases_are_case_insensitive_and_trimmed() {
        let aliases = [
            "OP",
            "  op  ",
            "OP1",
            "OP2",
            "OP 1",
            "OP1/2",
            "Opening",
            "  oPeNiNg ThEmE ",
            "Opening Credits",
            "Opening Song",
            "NCOP",
            "Title Sequence",
            "Main Title",
            "オープニング",
            "Opening: Eir Aoi - Sirius",
            "\"Opening\"",
            "'Opening'",
        ];
        for alias in aliases {
            let item = episode(alias, 1440.0, &[(100.0, alias), (190.0, "Episode")]);
            assert_segments(&item, &[("Intro", 100.0, 190.0, "chapter")]);
        }
    }

    #[test]
    fn explicit_outro_aliases_are_case_insensitive_and_trimmed() {
        let aliases = [
            "ED",
            "  ed ",
            "ED1",
            "ED2",
            "ED 2",
            "ED1/2",
            "Ending",
            "Ending Theme",
            "Ending Credits",
            "Ending Song",
            "Credits",
            "End Credits",
            "Staff Roll",
            "NCED",
            "エンディング",
            "Outro",
            "Ending: Miku Sawai - Gomen ne, Iiko ja Irarenai.",
            "\"Ending\"",
            "'Ending'",
        ];
        for alias in aliases {
            let item = episode(alias, 1440.0, &[(100.0, "Episode"), (1300.0, alias)]);
            assert_segments(&item, &[("Outro", 1300.0, 1440.0, "chapter")]);
        }
    }

    #[test]
    fn explicit_recap_and_preview_aliases() {
        for alias in ["Recap", "Previously", "Previously On", " previously "] {
            let item = episode(alias, 1440.0, &[(100.0, alias), (170.0, "Episode")]);
            assert_segments(&item, &[("Recap", 100.0, 170.0, "chapter")]);
        }
        for alias in [
            "Preview",
            "Next",
            "Next Episode",
            "Next Time",
            "Prochain Épisode",
            "予告",
            " next time ",
        ] {
            let item = episode(alias, 1440.0, &[(100.0, "Episode"), (1350.0, alias)]);
            assert_segments(&item, &[("Preview", 1350.0, 1440.0, "chapter")]);
        }
    }

    #[test]
    fn fansub_prefix_aliases_from_jellyfin_are_preserved() {
        // Old jellyfin::derive_chapter_segments prefixes.
        let intro = episode(
            "fansub",
            1440.0,
            &[
                (0.0, "OP - Some Song"),
                (90.0, "Episode"),
                (1350.0, "ED - Some Song"),
            ],
        );
        assert_segments(
            &intro,
            &[
                ("Intro", 0.0, 90.0, "chapter"),
                ("Outro", 1350.0, 1440.0, "chapter"),
            ],
        );
        let opening = episode(
            "fansub",
            1440.0,
            &[
                (0.0, "Opening - Some Song"),
                (90.0, "Episode"),
                (1300.0, "Ending - Some Song"),
            ],
        );
        assert_segments(
            &opening,
            &[
                ("Intro", 0.0, 90.0, "chapter"),
                ("Outro", 1300.0, 1440.0, "chapter"),
            ],
        );
        let credits = episode(
            "fansub",
            1440.0,
            &[(0.0, "Episode"), (1330.0, "End Credits 1")],
        );
        assert_segments(&credits, &[("Outro", 1330.0, 1440.0, "chapter")]);
    }

    #[test]
    fn bocchi_generic_chapters_heuristic() {
        let item = generic_episode(
            "Bocchi the Rock!",
            1420.0,
            &[0.0, 174.0, 264.0, 616.0, 1325.0, 1415.0],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 174.0, 264.0, "chapter-heuristic"),
                ("Outro", 1325.0, 1415.0, "chapter-heuristic"),
            ],
        );
    }

    #[test]
    fn code_geass_generic_chapters_heuristic() {
        let item = generic_episode("Code Geass", 1448.5, &[0.0, 103.1, 193.2, 795.8, 1358.4]);
        assert_segments(
            &item,
            &[
                ("Intro", 103.1, 193.2, "chapter-heuristic"),
                ("Outro", 1358.4, 1448.5, "chapter-heuristic"),
            ],
        );
    }

    #[test]
    fn edgerunners_generic_chapters_heuristic() {
        let item = generic_episode(
            "Cyberpunk: Edgerunners",
            1443.0,
            &[0.0, 71.0, 161.0, 781.3, 1350.0],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 71.0, 161.0, "chapter-heuristic"),
                ("Outro", 1350.0, 1443.0, "chapter-heuristic"),
            ],
        );
    }

    #[test]
    fn frieren_generic_chapters_heuristic() {
        let item = generic_episode(
            "Frieren: Beyond Journey's End",
            1561.9,
            &[0.0, 91.0, 433.4, 1460.9, 1551.0],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 0.0, 91.0, "chapter-heuristic"),
                ("Outro", 1460.9, 1551.0, "chapter-heuristic"),
            ],
        );
    }

    #[test]
    fn evangelion_generic_chapters_heuristic() {
        let item = generic_episode(
            "Neon Genesis Evangelion",
            1404.4,
            &[0.0, 90.4, 661.7, 1320.5, 1385.9],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 0.0, 90.4, "chapter-heuristic"),
                ("Outro", 1320.5, 1385.9, "chapter-heuristic"),
            ],
        );
    }

    #[test]
    fn samurai_flamenco_generic_chapters_heuristic() {
        let item = generic_episode(
            "Samurai Flamenco",
            1415.1,
            &[0.0, 40.0, 130.0, 586.1, 1242.0, 1332.0, 1351.1, 1368.0],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 40.0, 130.0, "chapter-heuristic"),
                ("Outro", 1242.0, 1332.0, "chapter-heuristic"),
            ],
        );
    }

    #[test]
    fn dangers_in_my_heart_generic_chapters_heuristic() {
        let item = generic_episode(
            "The Dangers in My Heart",
            1385.0,
            &[0.0, 80.0, 170.0, 726.0, 1293.9],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 80.0, 170.0, "chapter-heuristic"),
                ("Outro", 1293.9, 1385.0, "chapter-heuristic"),
            ],
        );
    }

    #[test]
    fn d_frag_named_chapters() {
        let item = episode(
            "D-Frag!",
            1431.3,
            &[
                (0.0, "Prologue"),
                (62.0, "Opening"),
                (152.0, "Part A"),
                (687.1, "Eyecatch"),
                (697.1, "Part B"),
                (1295.1, "Ending"),
                (1385.1, "Epilogue"),
            ],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 62.0, 152.0, "chapter"),
                ("Outro", 1295.1, 1385.1, "chapter"),
            ],
        );
    }

    #[test]
    fn darling_in_the_franxx_named_chapters() {
        let item = episode(
            "DARLING in the FRANXX",
            1442.1,
            &[
                (0.0, "Prologue"),
                (51.1, "Opening Theme"),
                (141.0, "Part A"),
                (784.0, "Part B"),
                (1351.0, "Ending Theme"),
            ],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 51.1, 141.0, "chapter"),
                ("Outro", 1351.0, 1442.1, "chapter"),
            ],
        );
    }

    #[test]
    fn insomniacs_after_school_cold_open_trap() {
        let item = episode(
            "Insomniacs After School",
            1430.1,
            &[
                (0.0, "Intro"),
                (144.0, "OP"),
                (234.0, "Episode"),
                (1340.1, "ED"),
            ],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 144.0, 234.0, "chapter"),
                ("Outro", 1340.1, 1430.1, "chapter"),
            ],
        );
    }

    #[test]
    fn my_dress_up_darling_cold_open_trap() {
        let item = episode(
            "My Dress-Up Darling",
            1495.1,
            &[
                (0.0, "Intro"),
                (25.0, "OP"),
                (115.0, "Episode"),
                (1325.1, "ED"),
                (1415.1, "Preview"),
            ],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 25.0, 115.0, "chapter"),
                ("Outro", 1325.1, 1415.1, "chapter"),
                ("Preview", 1415.1, 1495.1, "chapter"),
            ],
        );
    }

    #[test]
    fn kill_la_kill_named_chapters() {
        let item = episode(
            "Kill la Kill",
            1468.1,
            &[
                (0.0, "Prologue"),
                (83.0, "Opening"),
                (173.1, "Episode"),
                (1360.2, "Ending"),
                (1452.2, "Preview"),
            ],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 83.0, 173.1, "chapter"),
                ("Outro", 1360.2, 1452.2, "chapter"),
                ("Preview", 1452.2, 1468.1, "chapter"),
            ],
        );
    }

    #[test]
    fn sakurasou_named_chapters() {
        let item = episode(
            "Sakurasou no Pet na Kanojo",
            1422.2,
            &[
                (0.0, "Prologue"),
                (96.2, "OP"),
                (186.1, "Part A"),
                (695.2, "Part B"),
                (1304.6, "ED"),
                (1394.2, "Epilogue"),
                (1410.1, "Preview"),
            ],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 96.2, 186.1, "chapter"),
                ("Outro", 1304.6, 1394.2, "chapter"),
                ("Preview", 1410.1, 1422.2, "chapter"),
            ],
        );
    }

    #[test]
    fn lain_named_chapters() {
        let item = episode(
            "Serial Experiments Lain",
            1436.9,
            &[
                (0.0, "Opening Theme"),
                (119.6, "Part A"),
                (735.4, "Part B"),
                (1338.3, "Ending Theme"),
            ],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 0.0, 119.6, "chapter"),
                ("Outro", 1338.3, 1436.9, "chapter"),
            ],
        );
    }

    #[test]
    fn rick_and_morty_named_chapters() {
        let item = episode(
            "Rick and Morty",
            1321.5,
            &[
                (0.0, "Prologue"),
                (128.0, "Opening"),
                (159.8, "Part 1"),
                (515.3, "Part 2"),
                (1295.5, "Credits"),
            ],
        );
        assert_segments(
            &item,
            &[
                ("Intro", 128.0, 159.8, "chapter"),
                ("Outro", 1295.5, 1321.5, "chapter"),
            ],
        );
    }

    #[test]
    fn scavengers_reign_literal_intro_valid() {
        let item = episode(
            "Scavengers Reign",
            1350.0,
            &[(42.4, "Intro"), (77.6, "Episode")],
        );
        assert_segments(&item, &[("Intro", 42.4, 77.6, "chapter")]);
    }

    #[test]
    fn inept_villainess_literal_intro_valid() {
        let item = episode(
            "I'm the Villainess, So I'm Taming the Final Boss",
            1420.0,
            &[(53.0, "Intro"), (141.0, "Episode")],
        );
        assert_segments(&item, &[("Intro", 53.0, 141.0, "chapter")]);
    }

    #[test]
    fn literal_intro_duration_window_and_cold_open_guard() {
        // 14s and 151s fail the literal Intro window.
        let short = episode("short", 1440.0, &[(0.0, "Intro"), (14.0, "Ep")]);
        assert_segments(&short, &[]);
        let long = episode("long", 1440.0, &[(0.0, "Intro"), (151.0, "Ep")]);
        assert_segments(&long, &[]);
        // 15s and 150s pass.
        let min = episode("min", 1440.0, &[(0.0, "Intro"), (15.0, "Ep")]);
        assert_segments(&min, &[("Intro", 0.0, 15.0, "chapter")]);
        let max = episode("max", 1440.0, &[(0.0, "Intro"), (150.0, "Ep")]);
        assert_segments(&max, &[("Intro", 0.0, 150.0, "chapter")]);
        // Anywhere explicit opening alias suppresses a literal Intro.
        let guarded = episode(
            "guarded",
            1440.0,
            &[(0.0, "Intro"), (60.0, "Episode"), (1320.0, "NCOP")],
        );
        // Literal Intro at 0 is suppressed; the explicit NCOP is the only Intro.
        assert_segments(&guarded, &[("Intro", 1320.0, 1440.0, "chapter")]);
    }

    #[test]
    fn generic_chapter_heuristic_fills_intro_and_outro() {
        for (chapters, expected_intro, expected_outro) in [
            (
                vec![
                    (0.0, "Chapter 1"),
                    (90.0, "Chapter 2"),
                    (700.0, "Chapter 3"),
                    (1340.0, "Chapter 4"),
                ],
                90.0,
                100.0,
            ),
            (
                vec![
                    (0.0, "Chapitre 1"),
                    (90.0, "Chapitre 2"),
                    (700.0, "Chapitre 3"),
                    (1340.0, "Chapitre 4"),
                ],
                90.0,
                100.0,
            ),
            (
                vec![
                    (0.0, "Scene 1"),
                    (90.0, "Scene 2"),
                    (700.0, "Scene 3"),
                    (1340.0, "Scene 4"),
                ],
                90.0,
                100.0,
            ),
            (
                vec![(0.0, ""), (90.0, ""), (700.0, ""), (1340.0, "")],
                90.0,
                100.0,
            ),
        ] {
            let mut item = episode("generic", 1440.0, &chapters);
            item.genres = vec!["Animation".into()];
            assert_segments(
                &item,
                &[
                    ("Intro", 0.0, 90.0, "chapter-heuristic"),
                    ("Outro", 1340.0, 1440.0, "chapter-heuristic"),
                ],
            );
            approx(expected_intro, 90.0);
            approx(expected_outro, 100.0);
        }
    }

    #[test]
    fn generic_heuristic_finds_intro_after_cold_open_chapter() {
        let mut item = episode(
            "cold open generic",
            1440.0,
            &[
                (0.0, "Chapter 1"),
                (120.0, "Chapter 2"),
                (210.0, "Chapter 3"),
                (700.0, "Chapter 4"),
                (1340.0, "Chapter 5"),
            ],
        );
        item.genres = vec!["Anime".into()];
        assert_segments(
            &item,
            &[
                ("Intro", 120.0, 210.0, "chapter-heuristic"),
                ("Outro", 1340.0, 1440.0, "chapter-heuristic"),
            ],
        );
    }

    #[test]
    fn generic_heuristic_anime_signals() {
        let chapters = [
            (0.0, "Chapter 1"),
            (90.0, "Chapter 2"),
            (700.0, "Chapter 3"),
            (1340.0, "Chapter 4"),
        ];
        let expected = [
            ("Intro", 0.0, 90.0, "chapter-heuristic"),
            ("Outro", 1340.0, 1440.0, "chapter-heuristic"),
        ];

        // Animation / Anime genre.
        let mut by_genre = episode("by genre", 1440.0, &chapters);
        by_genre.genres = vec!["Anime".into()];
        assert_segments(&by_genre, &expected);

        // jpn audio stream.
        let mut by_audio = episode("by audio", 1440.0, &chapters);
        by_audio.streams = vec![MediaStream {
            stream_type: "Audio".into(),
            language: Some("jpn".into()),
            ..Default::default()
        }];
        assert_segments(&by_audio, &expected);

        // Original language alone does not establish an audio track.
        let mut by_lang = episode("by lang", 1440.0, &chapters);
        by_lang.original_language = Some("ja".into());
        assert_segments(&by_lang, &[]);

        // Anime path / series / library name.
        let mut by_path = episode("by path", 1440.0, &chapters);
        by_path.path = Some("/media/anime/Show/Season 1/ep.mkv".into());
        assert_segments(&by_path, &expected);
        let mut by_series = episode("by series", 1440.0, &chapters);
        by_series.series_name = Some("Some Anime Show".into());
        assert_segments(&by_series, &expected);
        let mut by_library = episode("by library", 1440.0, &chapters);
        by_library.library_name = Some("Anime".into());
        assert_segments(&by_library, &expected);
    }

    #[test]
    fn generic_heuristic_rejects_non_episode_runtime_and_non_anime() {
        let chapters = [
            (0.0, "Chapter 1"),
            (90.0, "Chapter 2"),
            (700.0, "Chapter 3"),
            (1340.0, "Chapter 4"),
        ];
        // Non-episode.
        let mut movie = episode("movie", 1440.0, &chapters);
        movie.item_type = "Movie".into();
        movie.genres = vec!["Animation".into()];
        assert_segments(&movie, &[]);
        // Runtime below 1050 and above 1980.
        let mut short = episode("short", 1049.0, &chapters);
        short.genres = vec!["Animation".into()];
        assert_segments(&short, &[]);
        let mut long = episode("long", 1981.0, &chapters);
        long.genres = vec!["Animation".into()];
        assert_segments(&long, &[]);
        // In-band but no anime signal.
        let item = episode("live action", 1440.0, &chapters);
        assert_segments(&item, &[]);
    }

    #[test]
    fn generic_heuristic_only_fills_missing_slots() {
        // Explicit Intro present: heuristic may fill only Outro.
        let mut has_intro = episode(
            "has intro",
            1440.0,
            &[
                (0.0, "OP"),
                (90.0, "Chapter 2"),
                (700.0, "Chapter 3"),
                (1340.0, "Chapter 4"),
            ],
        );
        has_intro.genres = vec!["Animation".into()];
        assert_segments(
            &has_intro,
            &[
                ("Intro", 0.0, 90.0, "chapter"),
                ("Outro", 1340.0, 1440.0, "chapter-heuristic"),
            ],
        );

        // Explicit Outro present: heuristic may fill only Intro.
        let mut has_outro = episode(
            "has outro",
            1440.0,
            &[
                (0.0, "Chapter 1"),
                (90.0, "Chapter 2"),
                (700.0, "Episode"),
                (1340.0, "ED"),
            ],
        );
        has_outro.genres = vec!["Animation".into()];
        assert_segments(
            &has_outro,
            &[
                ("Intro", 0.0, 90.0, "chapter-heuristic"),
                ("Outro", 1340.0, 1440.0, "chapter"),
            ],
        );
    }

    #[test]
    fn generic_heuristic_requires_outro_window_and_intro_window() {
        // Intro chapter starts after 360s.
        let mut late_intro = episode(
            "late",
            1800.0,
            &[
                (400.0, "Chapter 1"),
                (490.0, "Chapter 2"),
                (1700.0, "Chapter 3"),
            ],
        );
        late_intro.genres = vec!["Animation".into()];
        assert_segments(
            &late_intro,
            &[("Outro", 1700.0, 1800.0, "chapter-heuristic")],
        );

        // Outro starts before 65% of runtime (runtime 1440 -> 936s), even though
        // it is inside the final 320s? 900 < 1120 so it fails both guards.
        let mut early_outro = episode(
            "early outro",
            1440.0,
            &[
                (0.0, "Chapter 1"),
                (90.0, "Chapter 2"),
                (900.0, "Chapter 3"),
            ],
        );
        early_outro.genres = vec!["Animation".into()];
        assert_segments(&early_outro, &[("Intro", 0.0, 90.0, "chapter-heuristic")]);

        // Outro inside final 320s but not after 65% cannot happen (320 is
        // 22% of runtime), so verify the final-320 guard at 1120s.
        let mut not_final = episode(
            "not final",
            1440.0,
            &[
                (0.0, "Chapter 1"),
                (90.0, "Chapter 2"),
                (1050.0, "Chapter 3"),
                (1200.0, "Chapter 4"),
            ],
        );
        not_final.genres = vec!["Animation".into()];
        // Last chapter is 1200..1440 (240s, outside 60..=105), and the 1050..1200
        // chapter (150s) is also outside; no outro.
        assert_segments(&not_final, &[("Intro", 0.0, 90.0, "chapter-heuristic")]);
    }

    #[test]
    fn generic_heuristic_boundary_runtimes() {
        for (runtime, chapters) in [
            (
                1050.0,
                [
                    (0.0, "Chapter 1"),
                    (90.0, "Chapter 2"),
                    (700.0, "Chapter 3"),
                    (950.0, "Chapter 4"),
                ],
            ),
            (
                1980.0,
                [
                    (0.0, "Chapter 1"),
                    (90.0, "Chapter 2"),
                    (700.0, "Chapter 3"),
                    (1890.0, "Chapter 4"),
                ],
            ),
        ] {
            let mut item = episode("boundary", runtime, &chapters);
            item.genres = vec!["Animation".into()];
            let segs = infer_segments(&item);
            assert!(segs.iter().any(|s| s.kind == "Intro"));
            assert!(segs.iter().any(|s| s.kind == "Outro"));
        }
    }

    #[test]
    fn explicit_duration_bounds_reject_outliers() {
        // Intro 12..=210.
        let low = episode("low", 1440.0, &[(100.0, "OP"), (111.5, "Ep")]);
        assert_segments(&low, &[]);
        let ok_low = episode("ok low", 1440.0, &[(100.0, "OP"), (112.0, "Ep")]);
        assert_segments(&ok_low, &[("Intro", 100.0, 112.0, "chapter")]);
        let ok_high = episode("ok high", 1440.0, &[(100.0, "OP"), (310.0, "Ep")]);
        assert_segments(&ok_high, &[("Intro", 100.0, 310.0, "chapter")]);
        let high = episode("high", 1440.0, &[(100.0, "OP"), (310.5, "Ep")]);
        assert_segments(&high, &[]);

        // Outro 12..=300.
        let low = episode("low", 1440.0, &[(100.0, "ED"), (111.5, "Ep")]);
        assert_segments(&low, &[]);
        let ok_low = episode("ok low", 1440.0, &[(100.0, "ED"), (112.0, "Ep")]);
        assert_segments(&ok_low, &[("Outro", 100.0, 112.0, "chapter")]);
        let high = episode("high", 1440.0, &[(1000.0, "Ep"), (1139.0, "ED")]);
        assert_segments(&high, &[]);
        let ok_high = episode("ok high", 1440.0, &[(1000.0, "Ep"), (1140.0, "ED")]);
        assert_segments(&ok_high, &[("Outro", 1140.0, 1440.0, "chapter")]);

        // Preview 5..=90.
        let low = episode("low", 1440.0, &[(1436.0, "Preview")]);
        assert_segments(&low, &[]);
        let ok_low = episode("ok low", 1440.0, &[(1435.0, "Preview")]);
        assert_segments(&ok_low, &[("Preview", 1435.0, 1440.0, "chapter")]);
        let high = episode("high", 1440.0, &[(1349.0, "Preview")]);
        assert_segments(&high, &[]);
        let ok_high = episode("ok high", 1440.0, &[(1350.0, "Preview")]);
        assert_segments(&ok_high, &[("Preview", 1350.0, 1440.0, "chapter")]);
    }

    #[test]
    fn ends_are_clamped_to_positive_runtime() {
        // Next chapter starts beyond runtime; the segment end clamps to runtime.
        let item = episode("clamp", 150.0, &[(100.0, "OP"), (200.0, "Episode")]);
        assert_segments(&item, &[("Intro", 100.0, 150.0, "chapter")]);

        // Start at or past runtime produces nothing.
        let past = episode("past", 100.0, &[(100.0, "OP"), (200.0, "Episode")]);
        assert_segments(&past, &[]);
    }

    #[test]
    fn lovely_runner_and_the_diplomat_explicit_credits_only() {
        // Korean drama, 3908.7s, live-action metadata: generic Chapter 01 is
        // ignored by the heuristic, but explicit Credits still yields an Outro.
        let mut lovely = episode(
            "Lovely Runner",
            3908.7,
            &[(0.0, "Chapter 01"), (3836.0, "Credits")],
        );
        lovely.genres = vec!["Drama".into()];
        lovely.original_language = Some("kor".into());
        lovely.path = Some("/media/tv/Lovely Runner/Season 1/ep01.mkv".into());
        assert_segments(&lovely, &[("Outro", 3836.0, 3908.7, "chapter")]);

        // The Diplomat: 2553.6s episode; "Part 01" is not a generic label and
        // runtime is outside 1050..=1980, but Credits (2270.45) is valid Outro.
        let mut diplomat = episode(
            "The Diplomat",
            2553.6,
            &[(0.0, "Part 01"), (2270.45, "Credits")],
        );
        diplomat.genres = vec!["Drama".into()];
        diplomat.original_language = Some("eng".into());
        assert_segments(&diplomat, &[("Outro", 2270.45, 2553.6, "chapter")]);
    }

    #[test]
    fn house_episode_is_negative() {
        // 2564s episode, Chapter 1 spans 0..100.2s: neither runtime nor
        // the 82..=98s heuristic window qualifies.
        let mut house = episode(
            "House",
            2564.0,
            &[
                (0.0, "Chapter 1"),
                (100.2, "Chapter 2"),
                (700.0, "Chapter 3"),
                (2464.0, "Chapter 4"),
            ],
        );
        house.genres = vec!["Drama".into()];
        assert_segments(&house, &[]);
    }

    #[test]
    fn merge_prefers_server_kinds_and_avoids_overlap() {
        let jf = vec![
            MediaSegment {
                id: "jf-intro".into(),
                kind: "Intro".into(),
                start_secs: 1.0,
                end_secs: 20.0,
                source: "jellyfin".into(),
            },
            MediaSegment {
                id: "jf-sponsor".into(),
                kind: "Sponsor".into(),
                start_secs: 30.0,
                end_secs: 40.0,
                source: "sponsorblock".into(),
            },
        ];
        let inferred = vec![
            MediaSegment {
                id: "inf-intro".into(),
                kind: "Intro".into(),
                start_secs: 5.0,
                end_secs: 15.0,
                source: "chapter".into(),
            },
            MediaSegment {
                id: "inf-outro".into(),
                kind: "Outro".into(),
                start_secs: 100.0,
                end_secs: 120.0,
                source: "chapter".into(),
            },
            MediaSegment {
                id: "inf-recap".into(),
                kind: "Recap".into(),
                start_secs: 30.0,
                end_secs: 50.0,
                source: "chapter".into(),
            },
            MediaSegment {
                id: "inf-preview".into(),
                kind: "Preview".into(),
                start_secs: 50.0,
                end_secs: 65.0,
                source: "chapter".into(),
            },
        ];
        let merged = merge_segments(jf, inferred);
        let ids: Vec<&str> = merged.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["jf-intro", "jf-sponsor", "inf-preview", "inf-outro"]
        );
        assert_eq!(merged[0].source, "jellyfin");
        // Server segment untouched.
        approx(merged[0].end_secs, 20.0);
    }

    #[test]
    fn merge_server_kind_wins_even_without_overlap() {
        let jf = vec![MediaSegment {
            id: "jf-outro".into(),
            kind: "Outro".into(),
            start_secs: 900.0,
            end_secs: 980.0,
            source: "jellyfin".into(),
        }];
        let inferred = vec![
            MediaSegment {
                id: "inf-outro".into(),
                kind: "Outro".into(),
                start_secs: 1000.0,
                end_secs: 1100.0,
                source: "chapter".into(),
            },
            MediaSegment {
                id: "inf-intro".into(),
                kind: "Intro".into(),
                start_secs: 0.0,
                end_secs: 90.0,
                source: "chapter".into(),
            },
        ];
        let merged = merge_segments(jf, inferred);
        let ids: Vec<&str> = merged.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["inf-intro", "jf-outro"]);
    }

    #[test]
    fn merge_handles_empty_inputs_and_preserves_order() {
        let inferred = vec![
            MediaSegment {
                id: "b".into(),
                kind: "Outro".into(),
                start_secs: 900.0,
                end_secs: 980.0,
                source: "chapter".into(),
            },
            MediaSegment {
                id: "a".into(),
                kind: "Intro".into(),
                start_secs: 10.0,
                end_secs: 80.0,
                source: "chapter".into(),
            },
        ];
        let merged = merge_segments(Vec::new(), inferred);
        let ids: Vec<&str> = merged.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b"]);

        let jf = vec![MediaSegment {
            id: "jf".into(),
            kind: "Intro".into(),
            start_secs: 0.0,
            end_secs: 60.0,
            source: "jellyfin".into(),
        }];
        let merged = merge_segments(jf, Vec::new());
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, "jf");
    }

    #[test]
    fn merge_touching_boundaries_do_not_overlap() {
        let jf = vec![MediaSegment {
            id: "jf".into(),
            kind: "Intro".into(),
            start_secs: 0.0,
            end_secs: 90.0,
            source: "jellyfin".into(),
        }];
        let inferred = vec![MediaSegment {
            id: "inf".into(),
            kind: "Recap".into(),
            start_secs: 90.0,
            end_secs: 120.0,
            source: "chapter".into(),
        }];
        let merged = merge_segments(jf, inferred);
        assert_eq!(merged.len(), 2);
    }
}
