//! Episode numbers for items Jellyfin could not match, and the playback order built on them.

use crate::models::MediaItem;

/// Jellyfin's number, else one read from the file name or title. `None` when the text is
/// ambiguous: "Apollo 13" is only episode 13 if the show is called "Apollo".
pub fn inferred_episode_number(item: &MediaItem) -> Option<i32> {
    if item.episode_number.is_some() {
        return item.episode_number;
    }
    if !matches!(item.item_type.as_str(), "Episode" | "") {
        return None;
    }
    let mut parts = item.path.as_deref().unwrap_or_default().rsplit(['/', '\\']);
    let stem = normalize(strip_extension(parts.next().unwrap_or_default()), false);
    let name = normalize(&item.name, true);
    let shows: Vec<String> = parts
        .chain(item.series_name.as_deref())
        .map(letters)
        .filter(|s| !s.is_empty())
        .collect();

    // Explicit markers first. File names outrank titles, which may contain numbers of their own.
    season_marker(&stem)
        .or_else(|| season_marker(&name))
        .map(|(_, episode)| episode)
        .or_else(|| episode_marker(&stem))
        .or_else(|| episode_marker(&name))
        .or_else(|| dashed(&stem, false))
        .or_else(|| dashed(&name, true))
        .or_else(|| at_edge(&stem, &shows, false))
        .or_else(|| at_edge(&name, &shows, true))
}

/// Display only: never turn a special into a regular first-season episode.
pub fn display_season_episode(item: &MediaItem) -> Option<(i32, i32)> {
    if item.item_type != "Episode" {
        return None;
    }
    let episode = inferred_episode_number(item)?;
    if let Some(season) = item.season_number {
        return Some((season, episode));
    }
    let mut parts = item.path.as_deref().unwrap_or_default().rsplit(['/', '\\']);
    let file = normalize(strip_extension(parts.next().unwrap_or_default()), false);
    let title = normalize(&item.name, true);
    if let Some((season, _)) = season_marker(&file).or_else(|| season_marker(&title)) {
        return Some((season, episode));
    }
    let folder = normalize(parts.next().unwrap_or_default(), false);
    if episode <= 0
        || [&folder, &file, &title].into_iter().any(|text| {
            text.split(|c: char| !c.is_alphanumeric())
                .any(|word| matches!(word, "special" | "specials" | "ova" | "oad" | "extras"))
        })
    {
        return None;
    }
    let season = folder
        .strip_prefix("season ")
        .and_then(|n| n.parse().ok())
        .unwrap_or(1);
    Some((season, episode))
}

/// Playback order: season (missing counts as 1), episode with unknown numbers last, name, id.
pub fn sort_episodes(items: &mut [MediaItem]) {
    items.sort_by_cached_key(|i| {
        let number = inferred_episode_number(i);
        (
            i.season_number.unwrap_or(1),
            number.is_none(),
            number,
            i.name.clone(),
            i.id.clone(),
        )
    });
}

fn strip_extension(file: &str) -> &str {
    match file.rsplit_once('.') {
        Some((stem, ext))
            if (2..=4).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
                && ext.chars().any(|c| c.is_ascii_alphabetic()) =>
        {
            stem
        }
        _ => file,
    }
}

fn letters(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Lowercase words separated by single spaces, without bracketed release tags. Parentheses
/// are kept in titles, where "31 (Thirty-One)" is a phrase and not a bare number. A dot survives
/// only in decimals such as `9.5`, so recap episodes are not mistaken for whole numbers.
fn normalize(text: &str, title: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let close = match c {
            '[' => Some(']'),
            '(' if !title => Some(')'),
            _ => None,
        };
        if let Some(end) = close.and_then(|q| chars[i..].iter().position(|&c| c == q)) {
            out.push(' ');
            i += end + 1;
            continue;
        }
        let digit = |n: usize| chars.get(n).is_some_and(char::is_ascii_digit);
        match c {
            '.' if i > 0
                && digit(i - 1)
                && digit(i + 1)
                && !chars.get(i + 2).is_some_and(|c| c.is_alphanumeric()) =>
            {
                out.push('.');
            }
            '.' | '_' => out.push(' '),
            '\u{2013}' | '\u{2014}' => out.push('-'),
            c => out.extend(c.to_lowercase()),
        }
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Leading digits and whatever follows them.
fn take_number(text: &str) -> Option<(&str, &str)> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    (end > 0 && !is_decimal(&text[end..])).then(|| text.split_at(end))
}

fn is_decimal(rest: &str) -> bool {
    rest.strip_prefix('.')
        .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
}

/// Text after each `prefix` that starts a word.
fn after<'a>(text: &'a str, prefix: &'a str) -> impl Iterator<Item = &'a str> {
    text.match_indices(prefix).filter_map(move |(at, _)| {
        let starts_word = !text[..at].ends_with(char::is_alphanumeric);
        starts_word.then(|| &text[at + prefix.len()..])
    })
}

/// `S01E09`, `S08 E09`, and `s2025e100300` from Pinchflat. A double episode yields its first.
fn season_marker(text: &str) -> Option<(i32, i32)> {
    after(text, "s").find_map(|t| {
        let (season, rest) = take_number(t)?;
        let (number, _) = take_number(rest.trim_start().strip_prefix('e')?)?;
        (season.len() <= 4 && number.len() <= 6).then_some(())?;
        Some((season.parse().ok()?, number.parse().ok()?))
    })
}

/// `Episode 09`, `Ep 9`, `E09`.
fn episode_marker(text: &str) -> Option<i32> {
    ["episode", "ep", "e"].into_iter().find_map(|word| {
        after(text, word).find_map(|t| {
            let (number, rest) = take_number(t.trim_start_matches([' ', '#']))?;
            let glued = t.starts_with(|c: char| c.is_ascii_digit());
            let valid = number.len() <= 4
                && ends_number(rest)
                // A lone "e" is only a marker when it looks like one.
                && (word != "e" || (glued && number.len() >= 2));
            valid.then(|| number.parse().ok()).flatten()
        })
    })
}

/// Rejects `1080p` and `10bit`, allows a release version such as `09v2`.
fn ends_number(rest: &str) -> bool {
    let rest = rest
        .strip_prefix('v')
        .filter(|r| r.starts_with(|c: char| c.is_ascii_digit()))
        .map_or(rest, |r| r.trim_start_matches(|c: char| c.is_ascii_digit()));
    !rest.starts_with(char::is_alphanumeric) && !is_decimal(rest)
}

/// An unmarked number and the text after it. Four digits are more likely a year or resolution.
fn plain_number(text: &str) -> Option<(&str, &str)> {
    take_number(text).filter(|(n, rest)| n.len() <= 3 && ends_number(rest))
}

/// Whether a number followed by more words is an index rather than part of a phrase. Titles
/// such as "12 Angry Men" need the zero padding that file names can do without.
fn is_index(number: &str, title: bool) -> bool {
    number.len() >= 2 && (!title || number.starts_with('0'))
}

/// `Show - 09`, `Show - 09 - Name`, `Show - 09 Name`. Conflicting numbers are ambiguous.
fn dashed(text: &str, title: bool) -> Option<i32> {
    let segments: Vec<&str> = text.split(" - ").skip(1).map(str::trim).collect();
    let numbers = |whole: bool| {
        let mut found: Vec<i32> = segments
            .iter()
            .filter_map(|s| {
                let (number, rest) = plain_number(s)?;
                let alone = !rest.contains(' ') || matches!(rest.trim(), "end" | "final");
                (if whole {
                    alone && !rest.starts_with('-')
                } else {
                    rest.contains(' ') && !rest.starts_with('-') && is_index(number, title)
                })
                .then(|| number.parse().ok())
                .flatten()
            })
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    };
    let mut found = numbers(true);
    if found.is_empty() {
        found = numbers(false);
    }
    match found[..] {
        [only] => Some(only),
        _ => None,
    }
}

/// `09`, `09 Name`, `Show 09`.
fn at_edge(text: &str, shows: &[String], title: bool) -> Option<i32> {
    let is_show = |t: &str| shows.contains(&letters(t));
    // A show named "86" says nothing about the episode, and `dashed` already gave up on
    // conflicting numbers.
    if is_show(text) || text.split(" - ").skip(1).any(|s| plain_number(s).is_some()) {
        return None;
    }
    if let Some((prefix, last)) = text.rsplit_once(' ')
        && let Some((number, _)) = plain_number(last).filter(|(_, rest)| !rest.starts_with('-'))
        && (is_show(prefix) || number.starts_with('0'))
    {
        return number.parse().ok();
    }
    let (number, rest) = plain_number(text)?;
    let indexed = rest.starts_with(" - ") || is_index(number, title);
    let alone = !rest.contains(' ');
    (!rest.starts_with('-') && (alone || indexed))
        .then(|| number.parse().ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn episode(name: &str, path: &str) -> MediaItem {
        MediaItem {
            id: name.into(),
            name: name.into(),
            item_type: "Episode".into(),
            path: (!path.is_empty()).then(|| path.into()),
            ..Default::default()
        }
    }

    #[track_caller]
    fn title(name: &str, expected: Option<i32>) {
        assert_eq!(
            inferred_episode_number(&episode(name, "")),
            expected,
            "title {name}"
        );
    }

    #[track_caller]
    fn file(path: &str, expected: Option<i32>) {
        let item = episode("Untitled", path);
        assert_eq!(inferred_episode_number(&item), expected, "file {path}");
    }

    #[test]
    fn display_respects_specials_and_explicit_seasons() {
        for (title, path, expected) in [
            ("Special 01", "", None),
            ("Episode 1", "/show/Specials/01.mkv", None),
            ("Episode 0", "", None),
            ("Show S00E01", "", Some((0, 1))),
            ("Show S02E01", "", Some((2, 1))),
            ("Episode 1", "/show/Season 3/01.mkv", Some((3, 1))),
        ] {
            assert_eq!(display_season_episode(&episode(title, path)), expected);
        }
        let mut i = episode("Pilot", "");
        i.episode_number = Some(1);
        assert_eq!(i.episode_code().as_deref(), Some("S01E01"));
        i.season_number = Some(0);
        assert_eq!(i.episode_code().as_deref(), Some("S00E01"));
    }

    #[test]
    fn metadata_is_authoritative() {
        let mut i = episode("Show S01E09", "/tv/Show/Show - 09.mkv");
        i.episode_number = Some(4);
        assert_eq!(inferred_episode_number(&i), Some(4));
    }

    #[test]
    fn reads_the_common_forms_from_titles() {
        for name in [
            "S01E09",
            "show s01e09 name",
            "S01 E09",
            "Show - 09",
            "Show \u{2013} 09",
            "Show - 09 - Name",
            "Show - 09 Name",
            "09 Name",
            "09 - Name",
            "09. Name",
            "Episode 09",
            "Episode 9",
            "Ep. 09",
            "EP09",
            "Show E09 Name",
            "09",
            "9",
            "Show 09",
        ] {
            title(name, Some(9));
        }
    }

    #[test]
    fn reads_live_catalogue_files() {
        file(
            "/tv/Evangelion/Season 1/[bonkai77].Neon.Genesis.Evangelion.Episode.21.DC.[BD.1080p.x265.10bit].mkv",
            Some(21),
        );
        file(
            "/tv/Lain/Season 1/Serial Experiments Lain E10 Love 1080p REPACK BluRay FLAC 2.0 x264-Chotab.mkv",
            Some(10),
        );
        file(
            "/tv/D-Frag!/Season 1/[DB]D-Frag!_-_11_(Dual Audio_10bit_BD1080p_x265).mkv",
            Some(11),
        );
        file(
            "/tv/Panty/Season 1/[Raws] Panty & Stocking - 13 END (BD 1920x1080 x265).mkv",
            Some(13),
        );
        file(
            "/tv/Grand Blue/Season 1/Grand Blue - 07 - Doubles 1080p BDRip x265 PCM 2.0 Kira [SEV].mkv",
            Some(7),
        );
        file(
            "/tv/Voltron/Season 8/Voltron (LD) - S08 E09 - Knights of Light, Part 1 of 2 (1080p - Web).mp4",
            Some(9),
        );
        file(
            "/tv/Franxx/Darling - S01E11v2 - (BD 1080p H.264 10-bit).mkv",
            Some(11),
        );
        file(
            "/tv/Robot/Mr.Robot.S02E11.eps2.9_pyth0n-pt1.p7z.1080p.6CH.mkv",
            Some(11),
        );
        file("/tv/Show/Show.Episode.09.1080p.mkv", Some(9));
        file("/tv/Show/[Group] Show - 09v2 [ABCD1234].mkv", Some(9));
        file("/tv/Show/12 Name.mkv", Some(12));
        file(r"C:\tv\Show\Show 28.mkv", Some(28));
        file("/tv/Show/S01E09-E10.mkv", Some(9));
        file(
            "/yt/Diary/Season 2025/s2025e100300 - taxes.mp4",
            Some(100_300),
        );
    }

    #[test]
    fn ambiguous_text_stays_unknown() {
        for name in [
            "",
            "Apollo 13",
            "12 Angry Men",
            "31 (Thirty-One)",
            "Show 1080p",
            "Show - 1080p",
            "Show - 2049",
            "Show - 10bit",
            "2001 Name",
            "Episode 2.1",
            "Show - 09.5",
            "Show - 01 - 02",
            "Show - 09-10",
            "eps2.9_pyth0n",
            "Se7en",
            "Season 1",
            "Part 2",
            "1x",
        ] {
            title(name, None);
        }
        file("/tv/Show/Season 09/Name.mkv", None);
        file("/tv/86/86.mkv", None);
        // A number belonging to the title loses to one in the file name.
        let i = episode("Apollo 13", "/tv/Show/Show - 05.mkv");
        assert_eq!(inferred_episode_number(&i), Some(5));
        let i = episode("Episode 14", "/tv/Show/Show S02E01.mkv");
        assert_eq!(inferred_episode_number(&i), Some(1));
        let mut movie = episode("Show - 09", "");
        movie.item_type = "Movie".into();
        assert_eq!(inferred_episode_number(&movie), None);
    }

    #[test]
    fn a_trailing_number_counts_after_the_show_name() {
        let mut i = episode("Apollo 13", "");
        i.series_name = Some("Apollo".into());
        assert_eq!(inferred_episode_number(&i), Some(13));
        i.name = "Frieren - Beyond Journey's End 28".into();
        i.series_name = Some("Frieren: Beyond Journey's End".into());
        assert_eq!(inferred_episode_number(&i), Some(28));
    }

    #[test]
    fn scrambled_frieren_sorts_into_playback_order() {
        let mut items: Vec<_> = ["09", "02", "28", "18", "17", "25"]
            .into_iter()
            .map(|n| {
                let name = format!("Frieren - Beyond Journey's End {n}");
                let path =
                    format!("/media/shows/Frieren - Beyond Journey's End/Season 1/{name}.mkv");
                let mut i = episode(&name, &path);
                i.series_name = Some("Frieren: Beyond Journey's End".into());
                i
            })
            .collect();
        sort_episodes(&mut items);
        let order: Vec<_> = items.iter().filter_map(inferred_episode_number).collect();
        assert_eq!(order, [2, 9, 17, 18, 25, 28]);
    }

    #[test]
    fn unmatched_live_shows_sort_with_or_without_paths() {
        // Season and episode are both null for every item below, as in the live catalogue.
        type Name = fn(i32) -> String;
        let shows: [(&str, i32, Name); 3] = [
            ("Frieren: Beyond Journey's End", 28, |n| {
                format!("Frieren - Beyond Journey's End {n:02}")
            }),
            ("Neon Genesis Evangelion", 26, |n| {
                let dot = if (21..=24).contains(&n) { "" } else { "." };
                format!(".Neon.Genesis.Evangelion.Episode.{n:02}{dot}")
            }),
            ("Serial Experiments Lain", 13, |n| {
                format!("Serial Experiments Lain E{n:02} Weird")
            }),
        ];
        for (series, count, name) in shows {
            for with_path in [true, false] {
                // 5 is coprime to every count, so this visits each episode once, out of order.
                let mut items: Vec<_> = (0..count)
                    .map(|k| {
                        let name = name(k * 5 % count + 1);
                        let path = format!("/media/shows/{series}/Season 1/{name}.mkv");
                        let mut i = episode(&name, if with_path { &path } else { "" });
                        i.series_name = Some(series.into());
                        i
                    })
                    .collect();
                sort_episodes(&mut items);
                assert_eq!(items[0].episode_code().as_deref(), Some("S01E01"));
                let order: Vec<_> = items.iter().filter_map(inferred_episode_number).collect();
                assert_eq!(order, (1..=count).collect::<Vec<_>>(), "{series}");
            }
        }
    }

    #[test]
    fn order_is_season_number_name_then_id() {
        let make = |id: &str, season, number, name: &str| MediaItem {
            id: id.into(),
            season_number: season,
            episode_number: number,
            ..episode(name, "")
        };
        let mut items = vec![
            make("s2", Some(2), Some(1), "A"),
            make("unknown-b", None, None, "B"),
            make("unknown-a2", Some(1), None, "A"),
            make("unknown-a1", None, None, "A"),
            make("ten", Some(1), Some(10), "A"),
            make("inferred", None, None, "Show - 09"),
            make("two", None, Some(2), "Z"),
            make("special", Some(0), Some(5), "A"),
        ];
        sort_episodes(&mut items);
        let ids: Vec<_> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "special",
                "two",
                "inferred",
                "ten",
                "unknown-a1",
                "unknown-a2",
                "unknown-b",
                "s2"
            ]
        );
    }
}
