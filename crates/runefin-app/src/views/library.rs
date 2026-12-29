use rune::{El, ScrollFade, ScrollSpec, Tx, col, el, row, spacer, text};
use rune_ui::{Button, ButtonTone, EmptyState, Paint, SearchBar, Segmented, icons};

use runefin_core::decider::{decision_signature, heuristic_decision};
use runefin_core::models::{
    ItemDetailPayload, MediaItem, MediaStream, TrackDecision, format_duration,
};

use super::{
    action_focus, backdrop, card_at_width, catalog_register, credits, detail::back_button, facts,
    is_container, master_label, sentence_case, upload_date,
};
use crate::client::DaemonReq;
use crate::state::{App, Route};
use crate::theme::{
    clean_display_title, clean_episode_title, divider_keyed, ends_at_label, ghost_action, num,
    primary_cta, raised_sheet, sans, serif,
};

/// Width of the Peek column, including the gap to the window edge.
const PEEK_W: f32 = 356.;
const PEEK_EDGE: f32 = 10.;
const PEEK_STILL_H: f32 = 148.;
/// Side padding of the Library, Person and Studio pages. `App::compute_lib_cols` allows for it.
const PAGE_X: f32 = 24.;
const GRID_GAP: f32 = 12.;
const ROW_GAP: f32 = 22.;
const SORTS: [&str; 4] = ["title", "recent", "year", "runtime"];

/// Reloads the open library with the current sort and filters, from the top.
fn reload(app: &mut App) {
    let Route::Library(library_id) = app.route.clone() else {
        return;
    };
    app.lib_selected = 0;
    app.scroll_reveals.retain(|r| r.viewport != "lib-scroll");
    app.scroll_target_pending = Some(("lib-scroll".into(), 0., 0.));
    app.send(DaemonReq::FetchLibrary {
        library_id,
        unwatched: app.library_unwatched,
        favorites: app.library_favorites,
        sort: app.library_sort.clone(),
        filter: app.search_bar.query().to_string(),
    });
}

fn page_scroll(key: &str) -> El {
    col()
        .key(key.to_owned())
        .grow(1.)
        .min_w(0.)
        .min_h(0.)
        .scroll(ScrollSpec::default())
        .scroll_fade(
            ScrollFade::strength(16.)
                .linear()
                .with_end(ScrollFade::strength(20.).linear()),
        )
        .scroll_margin(ROW_GAP)
        .py(ROW_GAP)
}

pub fn view_library(s: &App, p: Paint, library_id: &str) -> El {
    let lib = s
        .home
        .as_ref()
        .and_then(|h| h.libraries.iter().find(|l| l.id == library_id));
    let title = lib.map_or("Library", |l| l.name.as_str());
    let is_youtube = lib.is_some_and(|l| l.is_youtube);
    let loaded = s.library_items.get(library_id);
    let items = loaded.map(Vec::as_slice).unwrap_or(&[]);
    let show_peek = s.peek_visible();

    let mut controls = row()
        .flex_wrap()
        .gap(10.)
        .center_y()
        .child(
            SearchBar::new("lib-filter", &s.search_bar, |app: &mut App| {
                &mut app.search_bar
            })
            .shortcut_hint("/")
            .width(180.)
            .placeholder(format!("filter {}…", title.to_ascii_lowercase()))
            .on_change(|app: &mut App, _: &str| reload(app))
            .build(p),
        )
        .child(
            Segmented::new(
                "lib-sort",
                // The daemon's "recent" is the import date, which is not when a video went up.
                &[
                    "Title",
                    if is_youtube { "Added" } else { "Recent" },
                    "Year",
                    "Runtime",
                ],
                Some(SORTS.iter().position(|k| *k == s.library_sort).unwrap_or(0)),
            )
            .fit()
            .on_pick(|app: &mut App, idx, _| {
                app.library_sort = SORTS[idx.min(3)].into();
                reload(app);
            })
            .build(p),
        )
        .child(
            ghost_action("lib-unwatched", "Unwatched", None, p)
                .fill(
                    p.spec
                        .accent
                        .alpha(if s.library_unwatched { 0.17 } else { 0. }),
                )
                .on_press(|app: &mut App| {
                    app.library_unwatched = !app.library_unwatched;
                    reload(app);
                }),
        )
        .child(
            ghost_action("lib-favorites-chip", "Favorites", None, p)
                .role("button")
                .label("Favorites")
                .fill(
                    p.spec
                        .accent
                        .alpha(if s.library_favorites { 0.17 } else { 0. }),
                )
                .on_press(|app: &mut App| {
                    app.library_favorites = !app.library_favorites;
                    reload(app);
                }),
        );
    // Narrower windows have no room for the pane, so the button would do nothing.
    if s.can_dock_peek() {
        controls = controls.child(
            ghost_action("lib-peek", "Peek", Some("V"), p)
                .fill(p.spec.accent.alpha(if show_peek { 0.17 } else { 0. }))
                .on_press(|app: &mut App| app.toggle_peek()),
        );
    }
    let mut heading = row().grow(1.).gap(12.).center_y().child(
        text(title.to_ascii_lowercase())
            .font(serif(24., 600., 30.))
            .color(p.text()),
    );
    // The channel row counts its own videos.
    let channel = is_youtube && !items.is_empty();
    if loaded.is_some() && !channel {
        heading = heading.child(
            text(items.len().to_string())
                .font(num(12., 500., 16.))
                .color(p.muted()),
        );
    }
    let toolbar = row()
        .flex_wrap()
        .w_full()
        .px(PAGE_X)
        .py(14.)
        .gap(12.)
        .center_y()
        .child(heading)
        .child(controls);

    let mut feed = page_scroll("lib-scroll").h_full().px(PAGE_X);
    if channel {
        feed = feed.child(channel_row(p, items));
    }
    let grid = if loaded.is_some() {
        poster_grid(s, p, items, "lib", is_youtube)
    } else {
        EmptyState::new("lib-loading", &icons::REFRESH, "Loading library…").build(p)
    };
    let mut body = row().w_full().grow(1.).min_h(0.).child(feed.child(grid));
    if show_peek && let Some(item) = items.get(s.lib_selected) {
        body = body.child(peek(s, p, item));
    }
    col()
        .w_full()
        .h_full()
        .child(toolbar)
        .child(divider_keyed(&p, "lib-toolbar-divider"))
        .child(body)
}

// ---- YouTube / Pinchflat ----

/// Speed and SponsorBlock for the video that is playing. Segments are only looked up on playback,
/// so any other video has nothing to report.
fn playback_facts(s: &App, item: &MediaItem) -> Vec<(&'static str, String)> {
    let playing = s.playback.active && s.active_item.as_ref().is_some_and(|i| i.id == item.id);
    if !playing {
        return Vec::new();
    }
    let sponsor = if s.config.playback.sponsorblock_enabled {
        let found = s
            .active_segments
            .iter()
            .filter(|seg| {
                seg.source == "sponsorblock"
                    && matches!(seg.kind.as_str(), "Sponsor" | "SelfPromo" | "Interaction")
            })
            .count();
        match found {
            0 => "none found".into(),
            1 => "1 skip".into(),
            n => format!("{n} skips"),
        }
    } else {
        "off".into()
    };
    vec![
        ("speed", format!("{}×", s.playback.speed)),
        ("sponsorblock", sponsor),
    ]
}

fn counted(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

/// One line above the grid: whose videos these are, how many are listed, and the newest.
fn channel_row(p: Paint, items: &[MediaItem]) -> El {
    let videos = || items.iter().filter(|i| !is_container(i));
    let mut channels: Vec<&str> = videos().filter_map(|i| i.series_name.as_deref()).collect();
    channels.sort_unstable();
    channels.dedup();
    let heading = match channels.as_slice() {
        [] => "Archived videos".to_string(),
        [one] => (*one).to_string(),
        many => counted(many.len(), "channel"),
    };
    // ISO dates order as text.
    let latest = videos()
        .filter(|i| i.premiere_date.is_some())
        .max_by(|a, b| a.premiere_date.cmp(&b.premiere_date));
    let mut summary = vec![counted(videos().count(), "video")];
    let total: f64 = videos().map(|i| i.runtime_secs.max(0.)).sum();
    if total > 0. {
        summary.push(format_duration(total));
    }
    if let Some(date) = latest.and_then(upload_date) {
        summary.push(format!("latest {date}"));
    }

    let mut line = row()
        .key("yt-channel")
        .w_full()
        .gap(12.)
        .pb(16.)
        .center_y()
        .child(
            text(heading)
                .shrink()
                .min_w(0.)
                .font(serif(19., 600., 25.))
                .color(p.text())
                .truncate(),
        )
        .child(
            text(summary.join(" · "))
                .font(num(12., 450., 16.))
                .color(p.muted()),
        )
        .child(spacer());
    if let Some(id) = latest.map(|i| i.id.clone()) {
        line = line.child(
            ghost_action("yt-latest", "Play latest", None, p)
                .fill(p.spec.ink.alpha(0.06))
                .on_press(move |app: &mut App| app.play_item(id.clone(), None)),
        );
    }
    line
}

// ---- Peek ----

/// What Play would start, so its runtime and streams are the ones worth showing.
fn play_target<'a>(item: &'a MediaItem, detail: Option<&'a ItemDetailPayload>) -> &'a MediaItem {
    detail
        .and_then(|d| d.next_episode.as_ref())
        .filter(|_| item.item_type == "Series")
        .unwrap_or(item)
}

fn stream<'a>(item: &'a MediaItem, kind: &str, index: Option<i32>) -> Option<&'a MediaStream> {
    item.streams
        .iter()
        .find(|t| t.stream_type == kind && Some(t.index) == index)
}

/// Whether a saved decision still describes this file. Choices are shared across a series, whose
/// episodes can number their streams differently.
fn decision_fits(item: &MediaItem, d: &TrackDecision) -> bool {
    let known = |kind, index: Option<i32>| {
        index.is_none_or(|i| i < 0) || stream(item, kind, index).is_some()
    };
    known("Audio", d.audio_index)
        && known("Subtitle", d.subtitle_index)
        && if d.source == "user_override" {
            d.item_id == item.id || d.stream_signature == decision_signature(item)
        } else {
            d.stream_signature == decision_signature(item)
        }
}

fn language(t: &MediaStream) -> String {
    let code = t.language.as_deref().unwrap_or("").trim();
    match code.to_ascii_lowercase().as_str() {
        "" | "und" => "Unknown".into(),
        "ja" | "jpn" => "Japanese".into(),
        "en" | "eng" => "English".into(),
        "zh" | "chi" | "zho" => "Chinese".into(),
        "ko" | "kor" => "Korean".into(),
        "fr" | "fre" | "fra" => "French".into(),
        "de" | "ger" | "deu" => "German".into(),
        "es" | "spa" => "Spanish".into(),
        "it" | "ita" => "Italian".into(),
        _ => code.to_owned(),
    }
}

/// The speaker layout the server names in the stream's title. A channel count doesn't say how the
/// channels are laid out, so without a name only the count is shown.
fn channel_layout(t: &MediaStream) -> Option<String> {
    let named = t
        .display_title
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        // The track's own name comes first and may mention another layout.
        .rev()
        .find_map(|word| match word.to_ascii_lowercase().as_str() {
            "mono" => Some("mono"),
            "stereo" | "2.0" => Some("2.0"),
            "2.1" => Some("2.1"),
            "5.1" => Some("5.1"),
            "6.1" => Some("6.1"),
            "7.1" => Some("7.1"),
            _ => None,
        });
    named
        .map(str::to_owned)
        .or_else(|| t.channels.filter(|n| *n > 0).map(|n| format!("{n}ch")))
}

fn track_format(t: &MediaStream) -> String {
    let codec = match t.codec.trim().to_ascii_lowercase().as_str() {
        "ac3" => "Dolby Digital".into(),
        "eac3" => "Dolby Digital+".into(),
        "subrip" | "srt" => "SRT".into(),
        "pgssub" | "hdmv_pgs_subtitle" => "PGS".into(),
        other => other.to_ascii_uppercase(),
    };
    format!("{} {codec}", language(t)).trim_end().to_owned()
}

/// `Japanese FLAC 5.1 · English ASS · auto`. `None` when the file has no known audio or subtitle streams, or
/// when `d` was made for a file with different ones.
fn track_label(item: &MediaItem, d: &TrackDecision) -> Option<String> {
    if !decision_fits(item, d) {
        return None;
    }
    let mut parts = Vec::new();
    if let Some(t) = stream(item, "Audio", d.audio_index) {
        let layout = channel_layout(t).map_or_else(String::new, |l| format!(" {l}"));
        parts.push(format!("{}{layout}", track_format(t)));
    }
    if let Some(t) = stream(item, "Subtitle", d.subtitle_index) {
        parts.push(track_format(t));
    } else if item.streams.iter().any(|t| t.stream_type == "Subtitle") {
        parts.push("subs off".into());
    }
    if parts.is_empty() {
        return None;
    }
    let chosen = if d.source == "user_override" {
        "your pick"
    } else {
        "auto"
    };
    parts.push(chosen.into());
    Some(parts.join(" · "))
}

/// The saved choice if it still fits the file, else what the ranking would pick, marked estimated.
pub(super) fn track_summary(
    item: &MediaItem,
    saved: Option<&TrackDecision>,
) -> Option<(&'static str, String)> {
    if let Some(label) = saved.and_then(|d| track_label(item, d)) {
        return Some(("Tracks", label));
    }
    let of = |kind: &str| -> Vec<&MediaStream> {
        item.streams
            .iter()
            .filter(|t| t.stream_type == kind)
            .collect()
    };
    let sig = decision_signature(item);
    let d = heuristic_decision(item, &of("Audio"), &of("Subtitle"), &sig);
    Some(("Tracks · estimated", track_label(item, &d)?))
}

fn track_brain(p: Paint, item: &MediaItem, saved: Option<&TrackDecision>) -> Option<El> {
    let (heading, label) = track_summary(item, saved)?;
    Some(
        col()
            .w_full()
            .gap(4.)
            .child(p.section_label(heading))
            .child(
                text(label)
                    .font(num(12.5, 550., 17.))
                    .color(p.text())
                    .wrap()
                    .max_lines(2),
            ),
    )
}

fn peek(s: &App, p: Paint, selected: &MediaItem) -> El {
    let detail = s.peek_detail.as_ref().filter(|d| d.item.id == selected.id);
    let item = detail.map_or(selected, |d| &d.item);
    let target = play_target(item, detail);

    let mut heading = col().key("peek-heading").w_full().gap(4.).child(
        text(clean_display_title(&item.name))
            .font(serif(22., 600., 27.))
            .color(p.text())
            .wrap()
            .max_lines(3),
    );
    let context = if item.is_youtube {
        item.series_name.clone()
    } else if target.id != item.id {
        target.episode_code().map(|code| {
            let verb = if target.progress_fraction() > 0. && !target.played {
                "resume"
            } else {
                "next"
            };
            let title = clean_episode_title(
                &target.name,
                target.series_name.as_deref(),
                target.episode_number,
            );
            format!("{verb} {code} · {title}")
        })
    } else {
        None
    };
    if let Some(line) = context {
        heading = heading.child(
            text(line)
                .key("peek-context")
                .font(sans(12.5, 500., 17.))
                .color(p.spec.accent)
                .truncate(),
        );
    }
    let left = if target.played {
        target.runtime_secs
    } else {
        target.remaining_secs()
    };
    let ends = ends_at_label(left);
    if !ends.is_empty() {
        heading = heading.child(
            text(ends)
                .key("peek-ends")
                .font(num(12., 450., 16.))
                .color(p.muted()),
        );
    }

    let favorite_label = if item.is_favorite {
        "★ Favorite"
    } else {
        "☆ Favorite"
    };
    let favorite_id = item.id.clone();
    let favorite_now = item.is_favorite;
    let favorite_pill = ghost_action("peek-favorite", favorite_label, Some("F"), p)
        .role("button")
        .label(favorite_label)
        .fill(if favorite_now {
            p.spec.accent.alpha(0.14)
        } else {
            p.spec.ink.alpha(0.055)
        })
        .hover_fill(p.spec.ink.alpha(0.11))
        .on_press(move |app: &mut App, tx: &mut Tx| {
            app.toggle_favorite(favorite_id.clone(), favorite_now, tx);
        });
    let mut info = col()
        .w_full()
        .px(18.)
        .pt(4.)
        .pb(20.)
        .gap(14.)
        .child(heading)
        .child(row().w_full().child(favorite_pill));
    let fields = if item.is_youtube {
        let mut fields = Vec::new();
        if let Some(date) = upload_date(item) {
            fields.push(("uploaded", date));
        }
        if item.runtime_secs > 0. {
            fields.push(("length", format_duration(item.runtime_secs)));
        }
        fields.extend(playback_facts(s, item));
        fields
    } else {
        facts(item, false)
    };
    if !fields.is_empty() {
        info = info.child(catalog_register(p, &fields).key("peek-facts"));
    }
    if let Some(master) = master_label(target) {
        info = info.child(
            text(master)
                .key("peek-master")
                .font(num(12., 550., 17.))
                .color(p.text())
                .wrap(),
        );
    }
    if let Some(brain) = track_brain(p, target, detail.and_then(|d| d.track_decision.as_ref())) {
        info = info.child(brain.key("peek-tracks"));
    }
    if let Some(overview) = item.overview.as_deref().filter(|o| !o.trim().is_empty()) {
        info = info.child(
            text(overview.to_owned())
                .key("peek-overview")
                .font(sans(13., 420., 20.))
                .color(p.text().alpha(0.82))
                .wrap()
                .max_lines(5),
        );
    }
    if let Some(chips) = credits(p, item, true) {
        info = info.child(chips.key("peek-credits"));
    }

    let dossier = col()
        // Keyed by title, so each one opens at its top.
        .key(format!("peek-{}", item.id))
        .w_full()
        .grow(1.)
        .min_h(0.)
        .scroll(ScrollSpec::default())
        .scroll_fade(
            ScrollFade::strength(16.)
                .linear()
                .with_end(ScrollFade::strength(20.).linear()),
        )
        .child(backdrop(s, p, item, PEEK_STILL_H, true))
        .child(info);
    let content = col()
        .w_full()
        .h_full()
        .child(dossier)
        .child(divider_keyed(&p, "peek-actions-divider"))
        .child(peek_actions(s, p));
    el().key("peek-pane")
        .w(PEEK_W)
        .min_w(PEEK_W)
        .h_full()
        .py(PEEK_EDGE)
        .pr(PEEK_EDGE)
        .child(raised_sheet(p, content).w_full().h_full())
}

/// Two rows of two, in the order `App::peek_action_btn` counts them. Pinned under the dossier so
/// long copy never pushes Play away.
fn peek_actions(s: &App, p: Paint) -> El {
    let cell = |idx: usize, button: El| {
        let active = s.peek_focus && s.peek_action_btn == idx;
        let button = button
            .w_full()
            .h(34.)
            .justify_center()
            .on_press(move |app: &mut App| {
                app.peek_focus = true;
                app.peek_action_btn = idx;
                app.open_selected();
            });
        el().grow(1.)
            .w(0.)
            .min_w(0.)
            .child(action_focus(button, p, active, "peek-action-focus").w_full())
    };
    let quiet = |key: &str, label: &str, hint: Option<&str>| {
        ghost_action(key, label, hint, p)
            .fill(p.spec.ink.alpha(0.055))
            .hover_fill(p.spec.ink.alpha(0.11))
    };
    col()
        .w_full()
        .px(18.)
        .py(14.)
        .gap(8.)
        .child(
            row()
                .w_full()
                .gap(8.)
                .child(cell(0, primary_cta("peek-play", "Play", Some("Space"), p)))
                .child(cell(
                    1,
                    quiet(
                        "peek-open",
                        "Open detail",
                        (!s.peek_focus).then_some("Enter"),
                    ),
                )),
        )
        .child(
            row()
                .w_full()
                .gap(8.)
                .child(cell(2, quiet("peek-queue", "Queue", Some("Q"))))
                .child(cell(3, quiet("peek-download", "Download", Some("D")))),
        )
}

/// What `name` did on these titles, most frequent first: `Actor · Director`.
fn person_roles(name: &str, items: &[MediaItem]) -> String {
    let mut roles: Vec<(String, usize)> = Vec::new();
    let credits = items.iter().flat_map(|i| &i.people);
    for credit in credits.filter(|c| c.name.trim().eq_ignore_ascii_case(name.trim())) {
        let role = match credit.kind.trim().to_ascii_lowercase().as_str() {
            "" | "unknown" => continue,
            "gueststar" => "guest star".to_owned(),
            other => other.to_owned(),
        };
        match roles.iter_mut().find(|(r, _)| *r == role) {
            Some((_, n)) => *n += 1,
            None => roles.push((role, 1)),
        }
    }
    roles.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    let names: Vec<_> = roles
        .into_iter()
        .map(|(role, _)| sentence_case(&role))
        .collect();
    names.join(" · ")
}

pub fn view_collection(s: &App, p: Paint, kind: &str, name: &str, items: &[MediaItem]) -> El {
    let page = if kind == "person" {
        &s.person
    } else {
        &s.studio
    };
    let loaded = page
        .as_ref()
        .is_some_and(|x| x.name.eq_ignore_ascii_case(name));
    let items = if loaded { items } else { &[] };
    let role = match kind {
        "person" => person_roles(name, items),
        other => sentence_case(other),
    };

    let mut heading = col().grow(1.).min_w(0.).gap(2.);
    if !role.is_empty() {
        heading = heading.child(
            text(role)
                .font(p.meta())
                .color(p.spec.accent)
                .wrap()
                .max_lines(2),
        );
    }
    heading = heading.child(
        text(name.to_string())
            .font(serif(24., 600., 30.))
            .color(p.text())
            .truncate(),
    );
    let mut header = row()
        .w_full()
        .px(PAGE_X)
        .py(18.)
        .gap(12.)
        .center_y()
        .child(back_button(p))
        .child(heading);
    if loaded {
        header = header.child(
            text(counted(items.len(), "title"))
                .font(p.meta())
                .color(p.muted()),
        );
    }
    // A text search, not a complete filmography; even an empty collection can have work outside it.
    let discover_name = name.to_owned();
    header = header.child(
        ghost_action("coll-discover", "Search Discover →", None, p)
            .role("button")
            .label("Search Discover →")
            .focusable(true)
            .focus_ring(2., 2., p.spec.accent)
            .on_press(move |app: &mut App| app.open_discover_search(&discover_name)),
    );

    let body = if !loaded {
        EmptyState::new("coll-loading", &icons::REFRESH, "Loading titles…").build(p)
    } else if items.is_empty() {
        EmptyState::new("coll-empty", &icons::SEARCH, "No titles in the archive").build(p)
    } else {
        poster_grid(s, p, items, kind, false)
    };
    col()
        .w_full()
        .h_full()
        .child(header)
        .child(divider_keyed(&p, "coll-header-divider"))
        .child(
            page_scroll("coll-scroll")
                .w_full()
                .px(PAGE_X)
                .child(col().w_full().py(8.).child(body)),
        )
}

fn library_miss(p: Paint, query: &str) -> El {
    let wanted = query.to_owned();
    // Keep the whole search even when its label has to fit beside Clear.
    let mut snippet: String = query.chars().take(24).collect();
    if snippet.len() < query.len() {
        snippet.push('…');
    }
    let label = format!("Search Discover for ‘{snippet}’ →");
    EmptyState::new("lib-not-archived", &icons::SEARCH, "Not in your archive")
        .description("Search outside this library or clear the filter.")
        .action(
            row()
                .flex_wrap()
                .gap(8.)
                .center_y()
                .child(
                    Button::new(label)
                        .key("lib-empty-discover")
                        .on_press(move |app: &mut App, tx: &mut Tx| {
                            app.open_discover_search(&wanted);
                            tx.instant();
                        })
                        .build(p),
                )
                .child(
                    Button::new("Clear")
                        .key("lib-empty-clear")
                        .tone(ButtonTone::Ghost)
                        .on_press(|app: &mut App, tx: &mut Tx| {
                            app.search_bar.clear_and_close(tx);
                            app.peek_focus = false;
                            reload(app);
                        })
                        .build(p),
                ),
        )
        .build(p)
}

/// Rows of cards that fill the page. The column count is the one the arrow keys step by.
pub fn poster_grid(s: &App, p: Paint, items: &[MediaItem], prefix: &str, wide: bool) -> El {
    if items.is_empty() {
        let query = s.search_bar.query();
        if prefix == "lib" && !query.is_empty() {
            return library_miss(p, query);
        }
        return EmptyState::new(
            format!("{prefix}-empty"),
            &icons::SEARCH,
            "Nothing matches this filter",
        )
        .description(
            "Try clearing the filter or pressing Ctrl+K to search Seerr for missing titles.",
        )
        .action(
            Button::new("Open Command Palette")
                .key("grid-empty-palette")
                .on_press(|app: &mut App, tx: &mut Tx| {
                    app.palette.open();
                    tx.instant();
                })
                .build(p),
        )
        .build(p);
    }

    let cols = s.compute_lib_cols(wide).max(1);
    let gutters = if prefix == "room" { 56. } else { 2. * PAGE_X };
    let pane = if s.peek_visible() { PEEK_W } else { 0. };
    let inner = super::sheet_width(s, p) - pane - gutters;
    let width = ((inner - GRID_GAP * (cols - 1) as f32) / cols as f32)
        .floor()
        .max(80.);
    let mut grid = col().w_full().gap(ROW_GAP);
    for (r_idx, chunk) in items.chunks(cols).enumerate() {
        let mut r = row().w_full().gap(GRID_GAP);
        for (idx, item) in chunk.iter().enumerate() {
            let selected = prefix == "lib" && s.lib_selected == r_idx * cols + idx;
            r = r.child(card_at_width(
                s,
                p,
                item,
                prefix,
                wide || item.is_youtube,
                selected,
                width,
            ));
        }
        grid = grid.child(r.key(format!("{prefix}-row-{r_idx}")));
    }
    grid
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DiscoverTab;
    use std::sync::mpsc;

    fn render(mut app: App, size: (f32, f32)) -> rune::Runtime<App> {
        (app.win_w, app.win_h) = size;
        let mut rt = rune::Runtime::new(app, crate::view, size, rune::Env::new(true, 1.));
        for _ in 0..5 {
            rt.frame(1. / 60.);
        }
        rt
    }

    fn library_app(items: Option<Vec<MediaItem>>, query: &str, unwatched: bool) -> App {
        let mut app = App::new();
        app.route = Route::Library("l".into());
        app.home = Some(runefin_core::models::HomePayload {
            hero: None,
            continue_watching: Vec::new(),
            next_up: Vec::new(),
            recently_added: Vec::new(),
            queue: Vec::new(),
            libraries: vec![runefin_core::models::LibraryView {
                id: "l".into(),
                name: "Movies".into(),
                collection_type: "movies".into(),
                is_youtube: false,
                item_count: 12,
            }],
            last_sync_epoch_ms: 0,
            offline_mode: false,
            ..Default::default()
        });
        if let Some(items) = items {
            app.library_items.insert("l".into(), items);
        }
        app.library_unwatched = unwatched;
        app.search_bar.edit = rune::TextEdit::new(query);
        app
    }

    fn collection_app(kind: &str, name: &str) -> App {
        let mut app = App::new();
        let page = runefin_core::models::PersonPayload {
            name: name.into(),
            items: Vec::new(),
        };
        if kind == "person" {
            app.route = Route::Person(name.into());
            app.person = Some(page);
        } else {
            app.route = Route::Studio(name.into());
            app.studio = Some(page);
        }
        // A lingering library filter must not leak the library-only CTA onto a collection.
        app.search_bar.edit = rune::TextEdit::new("dune");
        app
    }

    fn rect(rt: &rune::Runtime<App>, key: &str) -> [f32; 4] {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("{key} missing"))
            .rect
    }

    #[test]
    fn filtered_library_miss_offers_discover_and_keeps_clear() {
        let mut rt = render(library_app(Some(Vec::new()), "dune", false), (760., 520.));
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("lib-not-archived"))
        );
        let label = "Search Discover for ‘dune’ →";
        assert!(rt.find_by_role("button", label).is_ok());
        let [x, y, w, h] = rect(&rt, "lib-empty-discover");
        assert!(w > 100. && h >= 28. && x >= 0. && x + w <= 760. && y >= 0.);

        rt.click("lib-empty-discover");
        rt.frame(1. / 60.);
        assert_eq!(rt.state.route, Route::Discover);
        assert_eq!(rt.state.discover.tab, DiscoverTab::Discover);
        assert_eq!(rt.state.discover.search.edit.text, "dune");
        assert_eq!(rt.state.discover.search_query_sent, "dune");
        assert_eq!(rt.state.discover.grid_selected, 0);
    }

    #[test]
    fn library_miss_keeps_the_entire_query_behind_a_compact_label() {
        let query = "長いタイトル".repeat(20);
        let mut rt = render(library_app(Some(Vec::new()), &query, true), (760., 520.));
        for key in ["lib-empty-discover", "lib-empty-clear"] {
            let [x, _, w, _] = rect(&rt, key);
            assert!(x >= 0. && x + w <= 760., "{key} clipped");
        }
        rt.click("lib-empty-discover");
        assert_eq!(rt.state.discover.search_query_sent, query);
    }

    #[test]
    fn filtered_library_miss_clear_empties_the_filter() {
        let mut rt = render(library_app(Some(Vec::new()), "dune", false), (760., 520.));
        assert!(rt.find_by_role("button", "Clear").is_ok());
        rt.click("lib-empty-clear");
        rt.update(|_, _| {});
        for _ in 0..5 {
            rt.frame(1. / 60.);
        }
        assert_eq!(rt.state.route, Route::Library("l".into()));
        assert_eq!(rt.state.search_bar.edit.text, "");
        assert!(
            rt.find_by_role("button", "Search Discover for ‘dune’ →")
                .is_err(),
            "the filtered miss action should be gone after Clear"
        );
        assert!(
            !rt.elements()
                .iter()
                .any(|e| { !e.exiting && e.key.as_deref() == Some("lib-not-archived") }),
            "the filtered empty state should be replaced after Clear"
        );
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("lib-empty"))
        );
    }

    #[test]
    fn discover_cta_only_belongs_to_a_filtered_loaded_library() {
        let cases = [
            ("loading", library_app(None, "dune", false)),
            ("untouched empty", library_app(Some(Vec::new()), "", false)),
            (
                "whitespace query",
                library_app(Some(Vec::new()), "   ", false),
            ),
            ("unwatched only", library_app(Some(Vec::new()), "", true)),
            (
                "with results",
                library_app(
                    Some(vec![MediaItem {
                        id: "m".into(),
                        name: "Dune".into(),
                        item_type: "Movie".into(),
                        ..Default::default()
                    }]),
                    "dune",
                    false,
                ),
            ),
            ("person", collection_app("person", "Stephen Chow")),
            ("studio", collection_app("studio", "A24")),
        ];
        for (name, app) in cases {
            let rt = render(app, (760., 520.));
            assert!(
                !rt.elements()
                    .iter()
                    .any(|e| e.key.as_deref() == Some("lib-empty-discover")),
                "{name} inherited the discover CTA"
            );
        }
    }

    #[test]
    fn person_and_studio_headers_bridge_to_discover_even_when_empty() {
        for (kind, live_name) in [
            ("person", "Stephen Chow"),
            ("studio", "A very long studio name for a narrow header"),
        ] {
            let mut rt = render(collection_app(kind, live_name), (760., 520.));
            assert!(rt.find_by_role("button", "Search Discover →").is_ok());
            let [x, y, w, h] = rect(&rt, "coll-discover");
            assert!(w > 80. && h >= 24., "{kind} discover button too small");
            assert!(x >= 0. && x + w <= 760., "{kind} discover button overflows");
            let [back_x, ..] = rect(&rt, "det-back");
            assert!(x > back_x, "{kind} discover button is not right of Back");
            assert!(
                x + w >= 760. - 24. - 20.,
                "{kind} discover button is not right aligned"
            );
            assert!(y >= 0.);

            rt.click("coll-discover");
            rt.frame(1. / 60.);
            assert_eq!(rt.state.route, Route::Discover);
            assert_eq!(rt.state.discover.tab, DiscoverTab::Discover);
            assert_eq!(rt.state.discover.search.edit.text, live_name);
            assert_eq!(rt.state.discover.search_query_sent, live_name);
            assert!(!rt.state.discover.peek_open);
        }
    }

    fn track(index: i32, kind: &str, lang: &str, codec: &str, title: &str) -> MediaStream {
        MediaStream {
            index,
            stream_type: kind.into(),
            language: Some(lang.into()),
            codec: codec.into(),
            display_title: title.into(),
            ..Default::default()
        }
    }

    #[test]
    fn descriptions_resolve_language_and_codec_aliases() {
        for (lang, codec, label) in [
            ("zho", "ac3", "Chinese Dolby Digital"),
            ("kor", "eac3", "Korean Dolby Digital+"),
            ("fra", "srt", "French SRT"),
            ("fre", "subrip", "French SRT"),
            ("eng", "ass", "English ASS"),
        ] {
            assert_eq!(track_format(&track(1, "Audio", lang, codec, "")), label);
        }
    }

    #[test]
    fn track_labels_only_claim_a_named_layout() {
        let mut item = MediaItem {
            id: "ep".into(),
            streams: vec![
                MediaStream {
                    channels: Some(6),
                    ..track(
                        1,
                        "Audio",
                        "jpn",
                        "flac",
                        "Stereo mix - Japanese - FLAC - 5.1",
                    )
                },
                track(2, "Subtitle", "eng", "ass", "English - ASS"),
            ],
            ..Default::default()
        };
        let decide = |item: &MediaItem| {
            let of = |kind: &str| -> Vec<_> {
                item.streams
                    .iter()
                    .filter(|t| t.stream_type == kind)
                    .collect()
            };
            let sig = decision_signature(item);
            heuristic_decision(item, &of("Audio"), &of("Subtitle"), &sig)
        };
        let mut d = decide(&item);
        assert_eq!(
            track_label(&item, &d).as_deref(),
            Some("Japanese FLAC 5.1 · English ASS · auto")
        );
        d.source = "user_override".into();
        d.subtitle_index = Some(-1);
        assert_eq!(
            track_label(&item, &d).as_deref(),
            Some("Japanese FLAC 5.1 · subs off · your pick")
        );
        // The choice points at a stream this file doesn't have.
        d.audio_index = Some(9);
        assert_eq!(track_label(&item, &d), None);

        item.streams[0].display_title = "Japanese - FLAC".into();
        let d = decide(&item);
        assert_eq!(
            track_label(&item, &d).as_deref(),
            Some("Japanese FLAC 6ch · English ASS · auto")
        );
    }

    #[test]
    fn person_roles_come_from_their_own_credits() {
        let credit = |name: &str, kind: &str| runefin_core::models::PersonCredit {
            id: String::new(),
            name: name.into(),
            role: None,
            kind: kind.into(),
        };
        let film = |people| MediaItem {
            people,
            ..Default::default()
        };
        let items = [
            film(vec![
                credit("Stephen Chow", "Director"),
                credit("Stephen Chow", "Actor"),
                credit("Yuen Wah", "Writer"),
            ]),
            film(vec![credit("Stephen Chow", "Actor")]),
        ];
        assert_eq!(person_roles("stephen chow", &items), "Actor · Director");
        assert_eq!(person_roles("Nobody", &items), "");
        assert_eq!(counted(1, "title"), "1 title");
        assert_eq!(counted(28, "video"), "28 videos");
    }

    /// Column count and card width come from different places; together they must fill the page.
    #[test]
    fn rendered_cards_fill_the_columns_the_keyboard_uses() {
        for (route, win_w, youtube) in [
            (Route::Library("l".into()), 1440., true),
            (Route::Library("l".into()), 960., true),
            (Route::Library("l".into()), 1360., false),
            (Route::Person("p".into()), 1360., false),
            (Route::Studio("p".into()), 1040., false),
        ] {
            let items: Vec<_> = (0..12)
                .map(|i| MediaItem {
                    id: format!("i{i}"),
                    name: format!("Title {i}"),
                    item_type: if youtube { "Video" } else { "Movie" }.into(),
                    is_youtube: youtube,
                    ..Default::default()
                })
                .collect();
            let mut app = App::new();
            (app.win_w, app.win_h) = (win_w, 900.);
            app.sidebar.open = true;
            app.peek_open = true;
            let prefix = match &route {
                Route::Person(_) => "person",
                Route::Studio(_) => "studio",
                _ => "lib",
            };
            app.route = route;
            app.home = Some(runefin_core::models::HomePayload {
                hero: None,
                continue_watching: Vec::new(),
                next_up: Vec::new(),
                recently_added: Vec::new(),
                queue: Vec::new(),
                libraries: vec![runefin_core::models::LibraryView {
                    id: "l".into(),
                    name: "Library".into(),
                    collection_type: "movies".into(),
                    is_youtube: youtube,
                    item_count: 12,
                }],
                last_sync_epoch_ms: 0,
                offline_mode: false,
                ..Default::default()
            });
            app.library_items.insert("l".into(), items.clone());
            let page = runefin_core::models::PersonPayload {
                name: "p".into(),
                items,
            };
            app.person = Some(page.clone());
            app.studio = Some(page);
            let mut rt =
                rune::Runtime::new(app, crate::view, (win_w, 900.), rune::Env::new(true, 1.));
            for _ in 0..5 {
                rt.frame(1. / 60.);
            }
            let cols = rt.state.compute_lib_cols(youtube);
            let elements = rt.elements();
            let rect = |key: &str| {
                let found = elements.iter().find(|e| e.key.as_deref() == Some(key));
                found.unwrap_or_else(|| panic!("{key} not mounted")).rect
            };
            let card = |i: usize| rect(&format!("{prefix}-card-i{i}"));
            let scroll = rect(if prefix == "lib" {
                "lib-scroll"
            } else {
                "coll-scroll"
            });
            let (first, last, next) = (card(0), card(cols - 1), card(cols));
            if youtube && win_w == 1440. {
                assert!(rt.state.peek_visible());
                assert_eq!(cols, 3);
                assert!(first[2] >= 252.);
            } else if prefix == "person" {
                assert_eq!(cols, 6);
                assert!((160.0..=175.0).contains(&first[2]));
            }
            assert_eq!(first[1], last[1], "{prefix} at {win_w}: one row");
            assert!(
                next[1] > first[1],
                "{prefix} at {win_w}: wraps after {cols}"
            );
            let spare = scroll[0] + scroll[2] - PAGE_X - (last[0] + last[2]);
            assert!(
                (-0.5..cols as f32 + 2.).contains(&spare),
                "{prefix} at {win_w}: {spare} spare beside {cols} columns"
            );
        }
    }

    #[test]
    fn peek_actions_stay_inside_the_sheet_with_long_copy() {
        let mut app = App::new();
        app.win_w = 1040.;
        app.win_h = 520.;
        app.route = Route::Library("films".into());
        app.peek_open = true;
        app.peek_focus = true;
        app.peek_action_btn = 3;
        app.library_items.insert(
            "films".into(),
            vec![MediaItem {
                id: "film".into(),
                item_type: "Movie".into(),
                name: "A very long title ".repeat(10),
                overview: Some("A long synopsis. ".repeat(80)),
                ..Default::default()
            }],
        );
        let mut rt = rune::Runtime::new(app, crate::view, (1040., 520.), rune::Env::new(true, 1.));
        for _ in 0..5 {
            rt.frame(1. / 60.);
        }
        let elements = rt.elements();
        let rect = |key: &str| {
            elements
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("{key} not mounted"))
                .rect
        };
        let [left, top, width, height] = rect("peek-pane");
        for key in ["peek-play", "peek-open", "peek-queue", "peek-download"] {
            let [x, y, w, h] = rect(key);
            assert!(w > 100. && h >= 30., "{key} has size {w}×{h}");
            assert!(
                x >= left && x + w <= left + width,
                "{key} overflows horizontally"
            );
            assert!(
                y >= top && y + h <= top + height,
                "{key} overflows vertically"
            );
        }
    }

    fn connected_library(
        app: App,
        size: (f32, f32),
    ) -> (rune::Runtime<App>, mpsc::Receiver<DaemonReq>) {
        let (tx, sent) = mpsc::channel();
        let (_reply, rx) = mpsc::channel();
        let mut app = app;
        app.bridge = Some(crate::client::DaemonBridge {
            tx,
            rx,
            base_url: String::new(),
        });
        (render(app, size), sent)
    }

    fn fetch_library(requests: &mpsc::Receiver<DaemonReq>) -> DaemonReq {
        let mut found = None;
        for req in requests.try_iter() {
            if matches!(req, DaemonReq::FetchLibrary { .. }) {
                assert!(found.is_none(), "more than one library reload was sent");
                found = Some(req);
            }
        }
        found.expect("no FetchLibrary request was sent")
    }

    #[test]
    fn favorites_chip_preserves_filters_and_resets_selection() {
        let mut app = library_app(
            Some(vec![MediaItem {
                id: "m".into(),
                name: "Dune".into(),
                item_type: "Movie".into(),
                ..Default::default()
            }]),
            "dune",
            true,
        );
        app.library_sort = "year".into();
        app.lib_selected = 4;
        let (mut rt, sent) = connected_library(app, (1440., 900.));
        let [rx, ry, _rw, rh] = rect(&rt, "lib-favorites-chip");
        let [ux, uy, uw, uh] = rect(&rt, "lib-unwatched");
        assert!(rh >= 28. && uh >= 28.);
        assert_eq!(ry, uy, "Favorites sits beside Unwatched");
        assert!(rx > ux + uw, "Favorites follows Unwatched");

        rt.click("lib-favorites-chip");
        rt.frame(1. / 60.);
        assert!(rt.state.library_favorites);
        assert_eq!(rt.state.lib_selected, 0);
        assert!(matches!(
            fetch_library(&sent),
            DaemonReq::FetchLibrary {
                library_id,
                unwatched: true,
                favorites: true,
                sort,
                filter,
            } if library_id == "l" && sort == "year" && filter == "dune"
        ));

        rt.click("lib-favorites-chip");
        rt.frame(1. / 60.);
        assert!(!rt.state.library_favorites);
        assert!(matches!(
            fetch_library(&sent),
            DaemonReq::FetchLibrary {
                favorites: false,
                unwatched: true,
                ..
            }
        ));
    }

    #[test]
    fn favorites_chip_stays_inside_compact_toolbars() {
        for width in [760., 800., 900., 1040., 1440.] {
            let rt = render(library_app(None, "", true), (width, 640.));
            assert_eq!(
                rect(&rt, "lib-unwatched")[1],
                rect(&rt, "lib-favorites-chip")[1],
                "filter chips split at {width}"
            );
            for key in ["lib-unwatched", "lib-favorites-chip"] {
                let [x, y, w, h] = rect(&rt, key);
                assert!(
                    x >= 0. && x + w <= width && y >= 0. && h >= 28.,
                    "{key} at {width}: x={x} w={w} h={h}"
                );
            }
        }
    }

    #[test]
    fn peek_favorite_pill_toggles_and_fits_the_dossier() {
        let mut app = library_app(
            Some(vec![MediaItem {
                id: "film".into(),
                item_type: "Movie".into(),
                name: "Dune".into(),
                ..Default::default()
            }]),
            "",
            false,
        );
        app.peek_open = true;
        let (mut rt, sent) = connected_library(app, (1200., 760.));
        let [left, top, width, height] = rect(&rt, "peek-pane");
        let [x, y, w, h] = rect(&rt, "peek-favorite");
        assert!(w > 80. && h >= 28., "peek favorite has size {w}×{h}");
        assert!(x >= left && x + w <= left + width, "pill overflows peek");
        assert!(y >= top && y + h <= top + height, "pill overflows peek");
        assert!(rt.find_by_role("button", "☆ Favorite").is_ok());

        rt.click("peek-favorite");
        rt.frame(1. / 60.);
        assert!(rt.state.library_items["l"][0].is_favorite);
        assert!(matches!(
            sent.try_iter().find(|r| matches!(r, DaemonReq::SetFavorite { .. })),
            Some(DaemonReq::SetFavorite { item_id, favorite: true }) if item_id == "film"
        ));
        assert!(rt.find_by_role("button", "★ Favorite").is_ok());
        assert!(rt.find_by_role("button", "☆ Favorite").is_err());
    }
}
