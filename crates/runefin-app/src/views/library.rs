use rune::{El, ScrollFade, ScrollSpec, Tx, col, el, row, spacer, text};
use rune_ui::{Button, ButtonSize, EmptyState, Paint, SearchBar, Segmented, icons};

use runefin_core::decider::{decision_signature, heuristic_decision};
use runefin_core::models::{
    ItemDetailPayload, MediaItem, MediaStream, TrackDecision, format_duration,
};

use super::{
    action_focus, backdrop, card_at_width, catalog_register, credits, facts, master_label,
    upload_date,
};
use crate::client::DaemonReq;
use crate::state::{App, Route};
use crate::theme::{
    clean_display_title, clean_episode_title, ends_at_label, ghost_action, num, primary_cta,
    raised_sheet, sans, serif,
};

/// Width of the Peek column, including the gap to the window edge.
const PEEK_W: f32 = 356.;
const PEEK_EDGE: f32 = 10.;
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
        );
    // Narrower windows have no room for the pane, so the button would do nothing.
    if s.win_w >= 1040. {
        controls = controls.child(
            ghost_action("lib-peek", "Peek", Some("V"), p)
                .fill(p.spec.accent.alpha(if show_peek { 0.17 } else { 0. }))
                .on_press(|app: &mut App| app.toggle_peek()),
        );
    }
    let toolbar = row()
        .flex_wrap()
        .w_full()
        .px(24.)
        .py(14.)
        .gap(12.)
        .center_y()
        .child(
            row()
                .grow(1.)
                .gap(12.)
                .center_y()
                .child(
                    text(title.to_ascii_lowercase())
                        .font(serif(24., 600., 30.))
                        .color(p.text()),
                )
                .child(
                    text(items.len().to_string())
                        .font(num(12., 500., 16.))
                        .color(p.faint()),
                ),
        )
        .child(controls);

    let mut feed = page_scroll("lib-scroll").h_full().px(24.);
    if is_youtube && !items.is_empty() {
        feed = feed.child(channel_strip(s, p, items));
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
        .child(p.divider())
        .child(body)
}

// ---- YouTube / Pinchflat ----

/// Speed and SponsorBlock as far as the app actually knows them. Segments are only looked up on
/// playback, so a count appears for the playing video and nothing is claimed for the others.
fn playback_facts(s: &App, only: Option<&str>) -> Vec<(&'static str, String)> {
    let playing = s
        .active_item
        .as_ref()
        .filter(|i| i.is_youtube && s.playback.active)
        .filter(|i| only.is_none_or(|id| id == i.id));
    let speed = match playing {
        Some(_) => format!("{}× now", s.playback.speed),
        None => "last used".into(),
    };
    let sponsor = if !s.config.playback.sponsorblock_enabled {
        "off".into()
    } else if playing.is_some() {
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
        "checks on play".into()
    };
    vec![("speed", speed), ("sponsorblock", sponsor)]
}

fn channel_strip(s: &App, p: Paint, items: &[MediaItem]) -> El {
    let mut channels: Vec<&str> = items
        .iter()
        .filter_map(|i| i.series_name.as_deref())
        .collect();
    channels.sort_unstable();
    channels.dedup();
    let heading = match channels.as_slice() {
        [] => "Archived videos".to_string(),
        [one] => (*one).to_string(),
        many => format!("{} channels", many.len()),
    };
    // ISO dates order as text.
    let latest = items
        .iter()
        .filter(|i| i.premiere_date.is_some())
        .max_by(|a, b| a.premiere_date.cmp(&b.premiere_date));
    let total = items.iter().map(|i| i.runtime_secs.max(0.)).sum();
    let mut fields = vec![
        ("videos", items.len().to_string()),
        ("total", format_duration(total)),
    ];
    if let Some(date) = latest.and_then(upload_date) {
        fields.push(("latest upload", date));
    }
    fields.extend(playback_facts(s, None));

    let mut line = row().w_full().gap(12.).center_y().child(
        text(heading)
            .grow(1.)
            .min_w(0.)
            .font(serif(19., 600., 25.))
            .color(p.text())
            .truncate(),
    );
    if let Some(id) = latest.map(|i| i.id.clone()) {
        line = line.child(
            ghost_action("yt-latest", "Play latest", None, p)
                .fill(p.spec.ink.alpha(0.06))
                .on_press(move |app: &mut App| app.play_item(id.clone(), None)),
        );
    }
    col()
        .key("yt-channel")
        .w_full()
        .gap(10.)
        .pb(ROW_GAP)
        .child(line)
        .child(catalog_register(p, &fields))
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
        "" => "UND".into(),
        "ja" => "JPN".into(),
        "en" => "ENG".into(),
        "zh" | "chi" => "ZHO".into(),
        "ko" => "KOR".into(),
        "fr" | "fre" => "FRA".into(),
        "de" | "ger" => "DEU".into(),
        "es" => "SPA".into(),
        "it" => "ITA".into(),
        other => other.to_ascii_uppercase(),
    }
}

/// `JPN 5.1 · ENG ASS`, or `None` when the file has no known audio or subtitle streams.
fn track_label(item: &MediaItem, d: &TrackDecision) -> Option<String> {
    let has = |kind: &str| item.streams.iter().any(|t| t.stream_type == kind);
    let mut parts = Vec::new();
    if let Some(t) = stream(item, "Audio", d.audio_index) {
        let layout = match t.channels {
            Some(1) => " mono".into(),
            Some(2) => " 2.0".into(),
            Some(6) => " 5.1".into(),
            Some(8) => " 7.1".into(),
            Some(n) if n > 0 => format!(" {n}ch"),
            _ => String::new(),
        };
        parts.push(format!("{}{layout}", language(t)));
    }
    if let Some(t) = stream(item, "Subtitle", d.subtitle_index) {
        let codec = match t.codec.to_ascii_lowercase().as_str() {
            "subrip" => "SRT".into(),
            "pgssub" | "hdmv_pgs_subtitle" => "PGS".into(),
            other => other.to_ascii_uppercase(),
        };
        parts.push(format!("{} {codec}", language(t)).trim_end().to_string());
    } else if has("Subtitle") {
        parts.push("SUBS OFF".into());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn track_brain(p: Paint, item: &MediaItem, saved: Option<&TrackDecision>) -> Option<El> {
    let saved = saved.filter(|d| decision_fits(item, d));
    let (label, reason) = if let Some(d) = saved {
        (track_label(item, d)?, d.reason.clone())
    } else {
        let of = |kind: &str| -> Vec<&MediaStream> {
            item.streams
                .iter()
                .filter(|t| t.stream_type == kind)
                .collect()
        };
        let d = heuristic_decision(item, &of("Audio"), &of("Subtitle"), "");
        let label = track_label(item, &d)?;
        (label, format!("estimate · {}", d.reason))
    };
    Some(
        col()
            .w_full()
            .gap(4.)
            .child(p.section_label("track brain"))
            .child(
                text(label)
                    .font(num(12.5, 550., 17.))
                    .color(p.text())
                    .truncate(),
            )
            .child(
                text(reason)
                    .font(sans(12., 450., 17.))
                    .color(p.muted())
                    .wrap()
                    .max_lines(2),
            ),
    )
}

fn peek(s: &App, p: Paint, selected: &MediaItem) -> El {
    let detail = s.peek_detail.as_ref().filter(|d| d.item.id == selected.id);
    let item = detail.map_or(selected, |d| &d.item);
    let target = play_target(item, detail);

    let mut heading = col().w_full().gap(4.).child(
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
        heading = heading.child(text(ends).font(num(12., 450., 16.)).color(p.muted()));
    }

    let mut info = col()
        .w_full()
        .px(18.)
        .pt(4.)
        .pb(20.)
        .gap(14.)
        .child(heading);
    let fields = if item.is_youtube {
        let mut fields = Vec::new();
        if let Some(date) = upload_date(item) {
            fields.push(("uploaded", date));
        }
        if item.runtime_secs > 0. {
            fields.push(("length", format_duration(item.runtime_secs)));
        }
        fields
    } else {
        facts(item, false)
    };
    if !fields.is_empty() {
        info = info.child(catalog_register(p, &fields));
    }
    if item.is_youtube {
        info = info.child(catalog_register(p, &playback_facts(s, Some(&item.id))));
    }
    if let Some(master) = master_label(target) {
        info = info.child(
            text(master)
                .font(num(12., 550., 17.))
                .color(p.text())
                .wrap(),
        );
    }
    if let Some(brain) = track_brain(p, target, detail.and_then(|d| d.track_decision.as_ref())) {
        info = info.child(brain);
    }
    if let Some(overview) = item.overview.as_deref().filter(|o| !o.trim().is_empty()) {
        info = info.child(
            text(overview.to_owned())
                .font(sans(13., 420., 20.))
                .color(p.text().alpha(0.82))
                .wrap()
                .max_lines(5),
        );
    }
    if let Some(chips) = credits(p, item, true) {
        info = info.child(chips);
    }

    let still_h = (PEEK_W - PEEK_EDGE) * 9. / 16.;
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
        .child(backdrop(s, p, item, still_h, true))
        .child(info);
    let content = col()
        .w_full()
        .h_full()
        .child(dossier)
        .child(p.divider())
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

pub fn view_collection(s: &App, p: Paint, kind: &str, name: &str, items: &[MediaItem]) -> El {
    let header = row()
        .w_full()
        .px(28.0)
        .py(18.0)
        .gap(12.0)
        .center_y()
        .child(
            Button::new("Back")
                .key("coll-back")
                .size(ButtonSize::Small)
                .on_press(|app: &mut App| app.go_back())
                .build(p),
        )
        .child(
            col()
                .gap(2.0)
                .child(
                    text(kind.to_ascii_lowercase())
                        .font(p.meta())
                        .color(p.spec.accent),
                )
                .child(
                    text(name.to_string())
                        .font(serif(24., 600., 30.))
                        .color(p.text()),
                ),
        )
        .child(spacer())
        .child(
            text(format!("{} titles in archive", items.len()))
                .font(p.meta())
                .color(p.faint()),
        );

    col()
        .w_full()
        .h_full()
        .child(header)
        .child(p.divider())
        .child(
            page_scroll("coll-scroll")
                .w_full()
                .px(28.0)
                .child(poster_grid(s, p, items, kind, false)),
        )
}

/// Rows of cards that fill the page. The column count is the one the arrow keys step by.
pub fn poster_grid(s: &App, p: Paint, items: &[MediaItem], prefix: &str, wide: bool) -> El {
    if items.is_empty() {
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
    let sidebar = if s.sidebar.open && !p.layout.compact_nav {
        s.sidebar.width
    } else {
        0.
    };
    // The page's own gutters, plus 16 for the shell's inset around the floating panel.
    let (pane, gutters) = if prefix == "lib" {
        (if s.peek_visible() { PEEK_W } else { 0. }, 64.)
    } else {
        (0., 72.)
    };
    let inner = s.win_w - sidebar - pane - gutters;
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
}
