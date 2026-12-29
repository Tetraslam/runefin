use std::collections::HashSet;

use rune::{El, Tx, text};
use rune_ui::{DirectionTheme, Paint, PaletteItem, icons};

use runefin_core::config::ShaderPreset;
#[cfg(test)]
use runefin_core::models::SeerrSearchResult;
use runefin_core::models::{HomePayload, MediaItem};

use crate::client::DaemonReq;
use crate::state::{AdminTab, App, Dialog, DiscoverTab, Route, local_id, requestable, title_rank};
use crate::theme::{RunefinTheme, clean_display_title};

/// Fit the list, not just its enclosing clip, so Rune can reveal every selected row.
pub fn fit_palette(layer: &mut [El], p: Paint) {
    let mut nodes = layer;
    for key in ["palette-layer", "palette", "palette-foot", "count"] {
        let Some(node) = nodes.iter_mut().find(|el| el.key_ref() == Some(key)) else {
            return;
        };
        if key == "palette" {
            // Only the scroll viewport yields space to the fixed header and footer.
            if let Some(list) = node
                .children
                .iter_mut()
                .find(|e| e.key_ref() == Some("palette-scroll"))
            {
                *list = std::mem::replace(list, rune::el()).shrink().min_h(0.0);
            }
        }
        // Keep Rune UI's ranked count, but include film results in the label.
        if key == "count" {
            if let Some(spec) = &node.text
                && let Some((count, _)) = spec.content.split_once(' ')
            {
                let noun = if count == "1" { "result" } else { "results" };
                *node = text(format!("{count} {noun}"))
                    .key("count")
                    .font(p.tabular(p.meta()))
                    .color(p.faint());
            }
            return;
        }
        nodes = &mut node.children;
    }
}

pub fn items(s: &App) -> Vec<PaletteItem> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    // The daemon already ranked these against directors, studios and overviews the palette can't
    // see. Its own fuzzy filter would drop them, so each carries the typed query as an exact alias.
    let query = s.palette.query().text.trim().to_string();
    let live = query.chars().count() >= 2;
    let ranked = |item: PaletteItem| item.aliases(&[query.as_str()]);

    // The palette scores a label that starts with the query above everything else, so rows that
    // must stay under a title's Open lead with a verb the query doesn't start.
    let open = verb(&query, "Open", "Quick open");
    let play = verb(&query, "Play", "Quick play");

    // Keep credit and overview matches behind titles, even when the daemon returns them first.
    if live {
        let lower = query.to_lowercase();
        let (mut hits, incidental): (Vec<_>, Vec<_>) = live_hits(s, &query)
            .into_iter()
            .partition(|hit| hit.title.to_lowercase().contains(&lower));
        let mut remote: Vec<_> = s.search_seerr.iter().collect();
        remote.sort_by_key(|sr| title_rank(&sr.title, &lower));
        let reserve_remote = remote
            .first()
            .is_some_and(|sr| title_rank(&sr.title, &lower) <= 1);
        if reserve_remote {
            hits.sort_by_key(|hit| title_rank(&hit.title, &lower));
        }
        // The palette groups rows before rendering. Keep overflow and Play rows out
        // of the leading section when a remote title needs a first-screen slot.
        let reserve_remote =
            reserve_remote && !hits.iter().any(|hit| title_rank(&hit.title, &lower) == 0);
        for (i, hit) in hits.iter().enumerate() {
            let overflow = reserve_remote && i >= 4;
            let label = if hit.is_title && !overflow {
                hit.title.clone()
            } else {
                format!("{open} · {}", hit.title)
            };
            let id = format!("open:{}", hit.id);
            seen.insert(id.clone());
            let group = if overflow { "More matches" } else { "Matches" };
            let mut item = PaletteItem::new(id, label, group).icon(&icons::FILE);
            if !hit.detail.is_empty() {
                item = item.subtitle(hit.detail.clone());
            }
            out.push(ranked(item));
        }
        // 2. Seerr titles. A verified local match opens its Detail page; a missing title nobody
        // has asked for opens the request sheet; the rest just say where they stand.
        // Reserve a first-screen slot even if many local titles share the prefix.
        let overflow = out.split_off(if reserve_remote {
            out.len().min(4)
        } else {
            out.len()
        });
        let limit = out.len() + 6;
        for sr in remote {
            let year = sr.year.as_deref().unwrap_or("?");
            let local = local_id(sr);
            let (prefix, state, group, icon) = if local.is_some() {
                ("seerr-open", "Open", "Open via Seerr", &icons::FILE)
            } else if requestable(sr) {
                ("seerr", "Request", "Request via Seerr", &icons::PLUS)
            } else {
                (
                    "seerr-status",
                    sr.status.as_deref().unwrap_or("Requested"),
                    "Request via Seerr",
                    &icons::PLUS,
                )
            };
            // A verified local hit already has an Open row ahead of this one.
            if local.is_some_and(|id| seen.contains(&format!("open:{id}"))) {
                continue;
            }
            let key = format!("{prefix}:{}:{}", sr.media_type, sr.id);
            if seen.insert(key.clone()) {
                out.push(ranked(
                    PaletteItem::new(key, format!("{} ({year}) [{state}]", sr.title), group)
                        .icon(icon),
                ));
                if out.len() == limit {
                    break;
                }
            }
        }
        out.extend(overflow);
        for (i, hit) in incidental.iter().enumerate() {
            // The home fallback below must not reintroduce capped or duplicate rows.
            seen.insert(format!("play:{}", hit.id));
            let id = format!("open:{}", hit.id);
            seen.insert(id.clone());
            if i < 3 {
                let mut row =
                    PaletteItem::new(id, format!("{open} · {}", hit.title), "Other matches")
                        .icon(&icons::FILE);
                if !hit.detail.is_empty() {
                    row = row.subtitle(hit.detail.clone());
                }
                out.push(ranked(row));
            }
        }
        for hit in hits.iter().filter(|hit| hit.playable).take(6) {
            let id = format!("play:{}", hit.id);
            seen.insert(id.clone());
            out.push(ranked(
                PaletteItem::new(id, format!("{play} · {}", hit.title), "Quick Play")
                    .icon(&icons::MONITOR),
            ));
        }
    }

    // 3. Navigation
    out.extend([
        PaletteItem::new("nav:home", "Go to Home", "Navigate").icon(&icons::ARCHIVE),
        PaletteItem::new("nav:discover", "Go to Discover & Requests", "Navigate")
            .icon(&icons::SPARKLES),
        PaletteItem::new("nav:queue", "Go to Tonight's Queue", "Navigate").icon(&icons::INBOX),
        PaletteItem::new("nav:downloads", "Go to Offline Downloads", "Navigate")
            .icon(&icons::DOWNLOAD),
        PaletteItem::new("nav:syncplay", "Go to SyncPlay & Room Night", "Navigate")
            .icon(&icons::GLOBE),
        PaletteItem::new("nav:admin", "Go to Admin · Daily Ops", "Navigate").icon(&icons::SHIELD),
        PaletteItem::new("nav:settings", "Go to Settings", "Navigate").icon(&icons::SETTINGS),
    ]);

    if let Some(ref home) = s.home {
        for lib in &home.libraries {
            out.push(
                PaletteItem::new(
                    format!("lib:{}", lib.id),
                    format!("Open Library · {}", lib.name),
                    "Libraries",
                )
                .icon(&icons::FOLDER),
            );
        }
        // Titles lead here too: equal scores keep this order.
        let (titles, rest): (Vec<_>, Vec<_>) = home_items(home).partition(|it| is_title(it));
        for it in titles.into_iter().chain(rest) {
            let clean = clean_display_title(&it.name);
            let label = if let Some(ref sn) = it.series_name {
                format!("{sn} — {clean}")
            } else {
                clean
            };
            let mut rows = [
                ("open", open, "Archive", &icons::FILE),
                ("play", play, "Quick Play", &icons::MONITOR),
            ];
            // Unsearched, the first row decides which section comes first: Quick Play.
            if query.is_empty() {
                rows.reverse();
            }
            for (action, verb, group, icon) in rows {
                let id = format!("{action}:{}", it.id);
                if seen.insert(id.clone()) {
                    out.push(PaletteItem::new(id, format!("{verb} · {label}"), group).icon(icon));
                }
            }
        }
    }

    // 4. Actions & Themes
    out.extend([
        PaletteItem::new("act:sync", "Sync Jellyfin catalog now", "Actions").icon(&icons::REFRESH),
        PaletteItem::new("act:scan", "Admin · Trigger Jellyfin library scan", "Admin")
            .icon(&icons::SHIELD),
        PaletteItem::new(
            "act:audio",
            "Switch PipeWire audio output device",
            "Playback",
        )
        .icon(&icons::WAVEFORM),
        PaletteItem::new(
            "act:tracks",
            "Switch audio / subtitle / dual-sub tracks",
            "Playback",
        )
        .icon(&icons::SLIDERS),
        PaletteItem::new("act:video-anime4k-a", "Video · Anime4K Mode A", "Playback")
            .icon(&icons::MONITOR),
        PaletteItem::new(
            "act:video-reference",
            "Video · Reference (Spline36)",
            "Playback",
        )
        .icon(&icons::MONITOR),
        PaletteItem::new("act:chapter-markers", "Toggle chapter markers", "Playback")
            .icon(&icons::SLIDERS),
        PaletteItem::new("act:mal", "Run mal-sync fetch from Jellyfin", "Ecosystem")
            .icon(&icons::REFRESH),
        PaletteItem::new(
            "act:theme-dark",
            "Toggle Dark / Light appearance",
            "Appearance",
        )
        .icon(&icons::SUN),
        PaletteItem::new(
            "act:theme-screening",
            "Theme · Screening Room (default)",
            "Appearance",
        )
        .icon(&icons::PALETTE),
        PaletteItem::new("act:fullscreen", "Toggle fullscreen (F11)", "Window")
            .icon(&icons::MONITOR),
        PaletteItem::new("act:shortcuts", "Show keyboard shortcuts", "Help").icon(&icons::KEYBOARD),
    ]);
    out.extend(DirectionTheme::ALL.into_iter().map(|theme| {
        PaletteItem::new(
            format!("theme:{}", theme.id()),
            format!("Theme · {}", theme.label()),
            "Appearance",
        )
        .icon(&icons::PALETTE)
    }));

    out
}

/// One archive match for the typed query.
struct LiveHit {
    id: String,
    title: String,
    detail: String,
    /// A series or movie: listed ahead of the episodes and videos.
    is_title: bool,
    playable: bool,
}

impl LiveHit {
    fn new(it: &MediaItem) -> Self {
        Self {
            id: it.id.clone(),
            title: clean_display_title(&it.name),
            detail: hit_detail(it),
            is_title: is_title(it),
            playable: it.item_type != "Season",
        }
    }
}

/// Every archive match: series and movies, then seasons and videos, then episodes in season order.
/// Titles on Home, and the series of any known episode, count before the daemon has answered, so
/// Enter opens the same series whether or not the search has finished.
fn live_hits(s: &App, query: &str) -> Vec<LiveHit> {
    let mut seen = HashSet::new();
    let (mut titles, mut others, mut episodes) = (Vec::new(), Vec::new(), Vec::new());
    for it in &s.search_local {
        if !seen.insert(it.id.clone()) {
            continue;
        }
        if is_title(it) {
            titles.push(LiveHit::new(it));
        } else if it.item_type == "Episode" {
            episodes.push(it);
        } else {
            others.push(LiveHit::new(it));
        }
    }

    let known = || {
        s.search_local
            .iter()
            .chain(s.home.iter().flat_map(home_items))
    };
    for it in known().filter(|it| is_title(it) && names(query, &it.name)) {
        if seen.insert(it.id.clone()) {
            titles.push(LiveHit::new(it));
        }
    }
    for it in known().filter(|it| it.item_type == "Episode") {
        if (names(query, &it.name) || it.series_name.as_deref().is_some_and(|n| names(query, n)))
            && seen.insert(it.id.clone())
        {
            episodes.push(it);
        }
        if let (Some(id), Some(name)) = (&it.series_id, &it.series_name)
            && names(query, name)
            && seen.insert(id.clone())
        {
            titles.push(LiveHit {
                id: id.clone(),
                title: clean_display_title(name),
                detail: String::new(),
                is_title: true,
                playable: true,
            });
        }
    }

    episodes.sort_by(|a, b| episode_order(a).cmp(&episode_order(b)));
    titles.extend(others);
    titles.extend(episodes.into_iter().map(LiveHit::new));
    titles
}

/// Season, episode, name, then id. Unnumbered episodes go last.
fn episode_order(it: &MediaItem) -> (i32, i32, &str, &str) {
    (
        it.season_number.unwrap_or(i32::MAX),
        it.episode_number.unwrap_or(i32::MAX),
        &it.name,
        &it.id,
    )
}

fn is_title(it: &MediaItem) -> bool {
    matches!(it.item_type.as_str(), "Series" | "Movie")
}

fn home_items(home: &HomePayload) -> impl Iterator<Item = &MediaItem> {
    home.continue_watching
        .iter()
        .chain(&home.next_up)
        .chain(&home.from_requests)
        .chain(&home.recently_added)
}

/// Whether every word of `query` is in `name`.
fn names(query: &str, name: &str) -> bool {
    let name = name.to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| name.contains(word))
}

/// `usual`, or `other` while the query is typing `usual` itself.
fn verb(query: &str, usual: &'static str, other: &'static str) -> &'static str {
    let query = query.to_lowercase();
    match query.split_whitespace().next() {
        Some(word) if usual.to_lowercase().starts_with(word) => other,
        _ => usual,
    }
}

fn hit_detail(it: &MediaItem) -> String {
    let mut parts = Vec::new();
    if let Some(series) = &it.series_name {
        parts.push(series.clone());
    }
    if let Some(code) = it.episode_code() {
        parts.push(code);
    }
    if let Some(year) = it.production_year {
        parts.push(year.to_string());
    }
    if let Some(director) = it
        .people
        .iter()
        .find(|p| p.kind.eq_ignore_ascii_case("director"))
    {
        parts.push(director.name.clone());
    }
    parts.join(" · ")
}

/// Revalidate a palette Seerr row against the current results before acting on it.
fn run_seerr(app: &mut App, media_type: &str, tmdb_id: i64, tx: &mut Tx) {
    let Some(sr) = app
        .search_seerr
        .iter()
        .find(|sr| sr.id == tmdb_id && sr.media_type.eq_ignore_ascii_case(media_type))
        .cloned()
    else {
        app.toast("title is no longer in these results", None, tx);
        return;
    };
    if let Some(id) = local_id(&sr) {
        app.navigate(Route::Detail(id.to_string()));
    } else if requestable(&sr) {
        app.open_seerr_request_sheet(&sr.media_type, sr.id);
    } else {
        app.toast("already requested or in your archive", None, tx);
    }
}

pub fn run(app: &mut App, id: &str, tx: &mut Tx) {
    if let Some(lib_id) = id.strip_prefix("lib:") {
        app.navigate(Route::Library(lib_id.to_string()));
    } else if let Some(item_id) = id.strip_prefix("play:") {
        app.play_item(item_id.to_string(), None);
    } else if let Some(item_id) = id.strip_prefix("open:") {
        app.navigate(Route::Detail(item_id.to_string()));
    } else if let Some(rest) = id
        .strip_prefix("seerr-open:")
        .or_else(|| id.strip_prefix("seerr:"))
        .or_else(|| id.strip_prefix("seerr-status:"))
        && let Some((media_type, tid_str)) = rest.split_once(':')
        && let Ok(tmdb_id) = tid_str.parse::<i64>()
    {
        run_seerr(app, media_type, tmdb_id, tx);
    } else if let Some(theme) = id.strip_prefix("theme:").and_then(DirectionTheme::from_id) {
        app.theme = RunefinTheme::Direction(theme);
        tx.instant();
    } else {
        match id {
            "nav:home" => app.navigate(Route::Home),
            "nav:discover" => {
                app.navigate(Route::Discover);
                app.set_discover_tab(DiscoverTab::Discover);
            }
            "nav:queue" => app.navigate(Route::Queue),
            "nav:downloads" => app.navigate(Route::Downloads),
            "nav:syncplay" => app.navigate(Route::SyncPlay),
            "nav:admin" => app.navigate(Route::Admin(AdminTab::DailyOps)),
            "nav:settings" => app.navigate(Route::Settings),
            "act:sync" => app.send(DaemonReq::TriggerSync),
            "act:scan" => app.send(DaemonReq::AdminScan),
            "act:audio" => app.dialog = Some(Dialog::AudioOutput),
            "act:tracks" => app.dialog = Some(Dialog::TrackPicker),
            "act:video-anime4k-a" => app.set_shader_preset(ShaderPreset::Anime4kA),
            "act:video-reference" => app.set_shader_preset(ShaderPreset::Reference),
            "act:chapter-markers" => app.toggle_chapter_markers(),
            "act:mal" => app.send(DaemonReq::MalSync {
                apply: false,
                dry_run: true,
            }),
            "act:theme-dark" => {
                app.dark = !app.dark;
                app.config.dark_mode = app.dark;
                app.send(DaemonReq::SaveConfig(app.config.clone()));
                tx.instant();
            }
            "act:theme-screening" => {
                app.theme = RunefinTheme::ScreeningRoom;
                tx.instant();
            }
            "act:fullscreen" => tx.toggle_full_screen(),
            "act:shortcuts" => app.dialog = Some(Dialog::Shortcuts),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, name: &str, kind: &str) -> MediaItem {
        MediaItem {
            id: id.into(),
            name: name.into(),
            item_type: kind.into(),
            ..MediaItem::default()
        }
    }

    fn episode(id: &str, name: &str, season: Option<i32>, number: Option<i32>) -> MediaItem {
        MediaItem {
            series_id: Some("show".into()),
            series_name: Some("Nichijou".into()),
            season_number: season,
            episode_number: number,
            ..item(id, name, "Episode")
        }
    }

    fn searching(query: &str, local: Vec<MediaItem>, next_up: Vec<MediaItem>) -> App {
        let mut app = App::new();
        app.palette.open();
        app.palette.set_query(query);
        app.search_local = local;
        app.home = Some(HomePayload {
            hero: None,
            continue_watching: Vec::new(),
            next_up,
            recently_added: Vec::new(),
            queue: Vec::new(),
            libraries: Vec::new(),
            last_sync_epoch_ms: 0,
            offline_mode: false,
            ..Default::default()
        });
        app
    }

    /// Row ids in the order the palette shows them.
    fn shown(app: &App) -> Vec<String> {
        let items = items(app);
        let hits = app.palette.hits(&items);
        hits.iter().map(|h| items[h.item].id.clone()).collect()
    }

    #[test]
    fn rendered_footer_counts_results() {
        let app = searching("nichijou", vec![item("show", "Nichijou", "Series")], vec![]);
        let mut rt = rune::Runtime::new(app, crate::view, (1360., 860.), rune::Env::new(true, 1.));
        rt.frame(1.0 / 60.0);
        assert!(rt.elements().iter().any(|e| {
            e.key.as_deref() == Some("count") && e.text.as_deref() == Some("2 results")
        }));
    }

    #[test]
    fn series_opens_first_and_episodes_follow_in_season_order() {
        let mut local = vec![
            episode("x", "Nichijou", None, None),
            episode("s2e1", "Nichijou 27", Some(2), Some(1)),
            episode("s1e10", "Nichijou 10", Some(1), Some(10)),
            episode("s1e2b", "Nichijou 2", Some(1), Some(2)),
            episode("s1e2a", "Nichijou 2", Some(1), Some(2)),
            item("show", "Nichijou", "Series"),
        ];
        let want = [
            "open:show",
            "open:s1e2a",
            "open:s1e2b",
            "open:s1e10",
            "open:s2e1",
            "open:x",
            "play:show",
            "play:s1e2a",
        ];
        for _ in 0..2 {
            assert_eq!(
                shown(&searching("nichijou", local.clone(), vec![]))[..8],
                want
            );
            local.reverse();
        }
    }

    #[test]
    fn enter_opens_the_series_before_and_after_the_daemon_answers() {
        let next = vec![episode("e2", "Episode 2", Some(1), Some(2))];
        let pending = shown(&searching("nichijou", vec![], next.clone()));
        assert_eq!(pending[0], "open:show");
        assert!(pending.contains(&"open:e2".to_string()));
        assert!(!pending.contains(&"play:e2".to_string()));
        for local in [
            next.clone(),
            vec![next[0].clone(), item("show", "Nichijou", "Series")],
        ] {
            assert_eq!(
                shown(&searching("nichijou", local, next.clone()))[0],
                "open:show"
            );
        }
    }

    #[test]
    fn title_matches_lead_incidental_hits_even_when_the_query_starts_a_verb() {
        for query in ["pl", "play", "op", "open", "episode", "Nichijou", "ni"] {
            let local = vec![
                episode("e1", "Episode 1", Some(1), Some(1)),
                episode("e2", "Nichijou 2", Some(1), Some(2)),
                item("film", "A Film With a Much Longer Name", "Movie"),
            ];
            let ids = shown(&searching(query, local.clone(), local));
            let at = |id: &str| ids.iter().position(|i| i == id).expect(id);
            for (id, name) in [("e1", "Episode 1"), ("e2", "Nichijou 2")] {
                let matches = name.to_lowercase().contains(&query.to_lowercase());
                assert_eq!(
                    ids.contains(&format!("play:{id}")),
                    matches,
                    "{query}: {ids:?}"
                );
                if matches {
                    assert!(
                        at(&format!("open:{id}")) < at("open:film"),
                        "{query}: {ids:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn seerr_exact_title_precedes_credit_hits_on_the_first_screen() {
        let local = (0..19)
            .map(|i| item(&i.to_string(), "Ran", "Movie"))
            .collect();
        let mut app = searching("akira", local, vec![]);
        app.search_seerr = (1..=8)
            .map(|id| SeerrSearchResult {
                id,
                media_type: "movie".into(),
                title: "Akira Khan".into(),
                ..Default::default()
            })
            .collect();
        app.search_seerr.push(SeerrSearchResult {
            id: 149,
            media_type: "movie".into(),
            title: "Akira".into(),
            year: Some("1988".into()),
            ..Default::default()
        });
        let ids = shown(&app);
        assert!(
            ids.iter().take(6).any(|id| id == "seerr:movie:149"),
            "{ids:?}"
        );
        assert_eq!(ids.iter().filter(|id| id.starts_with("open:")).count(), 3);
        assert!(!ids.iter().any(|id| id.starts_with("play:")));
        app.search_local
            .extend((20..40).map(|i| item(&i.to_string(), "Akira Kurosawa", "Movie")));
        let ids = shown(&app);
        assert!(
            ids.iter().take(6).any(|id| id == "seerr:movie:149"),
            "{ids:?}"
        );
    }

    #[test]
    fn seerr_requestable_reads_the_status_codes() {
        let row = |media, request| SeerrSearchResult {
            id: 1,
            media_type: "tv".into(),
            media_status_code: media,
            request_status_code: request,
            ..Default::default()
        };
        assert!(requestable(&row(None, None)));
        assert!(requestable(&row(Some(4), None)), "partial opens the sheet");
        assert!(!requestable(&row(Some(2), None)));
        assert!(!requestable(&row(Some(3), None)));
        assert!(!requestable(&row(Some(5), None)));
        assert!(!requestable(&row(Some(42), None)));
        assert!(!requestable(&row(None, Some(42))));
        assert!(!requestable(&row(None, Some(1))));
        assert!(!requestable(&row(None, Some(2))));
        assert!(requestable(&row(None, Some(3))));
        assert!(requestable(&row(None, Some(4))));
        assert!(
            requestable(&row(None, Some(5))),
            "completed is not availability"
        );
        let mut local = row(None, None);
        local.jellyfin_media_id = Some("jf".into());
        assert!(!requestable(&local));
        let mut linked = row(None, None);
        linked.is_in_library = true;
        assert!(!requestable(&linked));
        let legacy = SeerrSearchResult {
            status: Some("Partially Available".into()),
            media_type: "movie".into(),
            ..row(None, None)
        };
        assert!(!requestable(&legacy));
    }

    #[test]
    fn palette_video_commands_set_presets_and_chapter_markers() {
        let mut app = App::new();
        let items = items(&app);
        let id = |title: &str| {
            items
                .iter()
                .find(|it| it.title == title)
                .unwrap_or_else(|| panic!("missing palette command {title}"))
                .id
                .clone()
        };
        let mut tx = Tx::default();
        run(&mut app, &id("Video · Anime4K Mode A"), &mut tx);
        assert_eq!(app.playback.shader_preset, ShaderPreset::Anime4kA);
        run(&mut app, &id("Video · Reference (Spline36)"), &mut tx);
        assert_eq!(app.playback.shader_preset, ShaderPreset::Reference);
        let before = app.show_chapter_markers;
        run(&mut app, &id("Toggle chapter markers"), &mut tx);
        assert_eq!(app.show_chapter_markers, !before);
    }

    #[test]
    fn rows_are_unique() {
        let all = vec![
            item("show", "Nichijou", "Series"),
            episode("e1", "Nichijou 1", Some(1), Some(1)),
        ];
        for query in ["", "nichijou"] {
            let ids = shown(&searching(query, all.clone(), all.clone()));
            let unique: HashSet<_> = ids.iter().collect();
            assert_eq!(unique.len(), ids.len(), "{ids:?}");
        }
    }
}
