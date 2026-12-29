use crate::client::DaemonReq;
use crate::state::{App, DiscoverFocus, DiscoverKind, DiscoverTab};
use crate::theme::{divider_keyed, ghost_action, mono, num, sans, serif};
use crate::theme::{floating_sheet, keycap};
use rune::{Color, El, Tx, col, el, row, spacer, text};
use rune_ui::{Paint, SearchBar, Segmented, TabBar, TabItem};

// Opaque stock keeps the ink independent of the luminance of the underlying poster.
fn badge_colors(dark: bool, label: &str) -> (u32, u32) {
    let (night, paper) = match label {
        "In Library" | "Available" => (0x82d9ae, 0x18644a),
        "Declined" | "Failed" => (0xffaca0, 0x953728),
        "Processing" | "Downloading" | "Partial" => (0xe5a95e, 0x9f4d18),
        s if s.starts_with("Seerr ·") => (0xe5a95e, 0x9f4d18),
        _ => (0x9e9a91, 0x5a554d),
    };
    if dark {
        (night, 0x222226)
    } else {
        (paper, 0xf4f1ea)
    }
}

fn badge(p: Paint, key: impl Into<String>, label: &str) -> El {
    let (ink, stock) = badge_colors(p.dark(), label);
    row()
        .key(key.into())
        .h(18.)
        .px(6.)
        .center_y()
        .radius(5.)
        .fill(Color::srgb(stock))
        .child(
            text(label.to_owned())
                .font(num(10.5, 600., 14.))
                .color(Color::srgb(ink)),
        )
}

/// ETA copy arrives as a short human label such as `6m left`. Anything else is ignored.
fn eta_label(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    (!raw.is_empty() && raw.chars().count() <= 24 && !raw.chars().any(|ch| ch.is_control()))
        .then(|| raw.to_owned())
}

/// Requests and Peek share the same label. Only draw a bar for measured progress.
fn download_line(p: Paint, key: String, progress: Option<f64>, eta: Option<&str>) -> Option<El> {
    let progress = progress.filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
    let label = match (progress, eta) {
        (Some(value), Some(eta)) => format!("{}% · {eta}", value.round()),
        (Some(value), None) => format!("{}%", value.round()),
        (None, Some(eta)) => eta.to_owned(),
        (None, None) => return None,
    };
    let amber = p.warning();
    let label = text(label)
        .key(format!("{key}-label"))
        .font(mono(11.5, 500., 16.))
        .color(amber);
    let mut line = row().key(key).w_full().gap(8.).center_y().child(label);
    if let Some(value) = progress {
        line = line.child(
            el().grow(1.)
                .min_w(0.)
                .h(3.)
                .radius(1.5)
                .fill(p.spec.ink.alpha(0.1))
                .child(
                    el().h_full()
                        .w_frac((value / 100.) as f32)
                        .radius(1.5)
                        .fill(amber),
                ),
        );
    }
    Some(line)
}

fn connection(s: &App, p: Paint) -> El {
    let d = &s.discover;
    let status = d
        .status
        .as_ref()
        .or_else(|| d.payload.as_ref().map(|data| &data.status));
    let label = match status {
        _ if d.status_error.is_some() => "Seerr · Disconnected".into(),
        None => "Checking Seerr…".into(),
        Some(st) if !st.configured => "Seerr · Not configured".into(),
        Some(st) if !st.active => "Seerr · Disconnected".into(),
        Some(st) if st.seerr_user_id.is_none() => "Seerr · Unlinked".into(),
        Some(st) => st
            .version
            .as_deref()
            .map(|v| v.trim().trim_start_matches(['v', 'V']))
            .filter(|v| {
                v.len() <= 20
                    && (2..=3).contains(&v.split('.').count())
                    && v.split('.')
                        .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
            .map_or_else(|| "Seerr".into(), |v| format!("Seerr v{v}")),
    };
    badge(p, "disc-connection", &label)
}

fn refresh(app: &mut App) {
    app.send(DaemonReq::FetchSeerrStatus);
    match app.discover.tab {
        DiscoverTab::Requests => app.load_seerr_requests(),
        DiscoverTab::Discover if app.discover_search_active() => {
            // Retry the remote projection without discarding a working local archive.
            app.discover.search_error = None;
            app.refresh_discover_search();
        }
        DiscoverTab::Discover => app.load_seerr_discover(true),
    }
}

fn error_banner(p: Paint, key: &'static str, message: &str, retry: fn(&mut App)) -> El {
    floating_sheet(p).key(key).px(16.).py(8.).child(
        row()
            .gap(12.)
            .center_y()
            .child(
                text(message.to_owned())
                    .font(sans(13., 500., 19.))
                    .color(p.text())
                    .grow(1.)
                    .min_w(0.)
                    .wrap(),
            )
            .child(
                ghost_action(format!("{key}-retry"), "Retry", None, p)
                    .h(34.)
                    .focusable(true)
                    .on_press(retry),
            ),
    )
}

fn reset_selection(app: &mut App) {
    app.discover.peek_open = false;
    app.discover.focus = DiscoverFocus::Grid;
    app.discover.grid_selected = 0;
    app.discover.shelf = app
        .discover_visible_shelves()
        .first()
        .map_or(0, |shelf| shelf.index);
    app.discover.col = 0;
    app.scroll_reveals.retain(|r| {
        r.viewport != crate::state::DISCOVER_SCROLL && !r.viewport.starts_with("disc-shelf-scroll-")
    });
    app.scroll_target_pending = Some((crate::state::DISCOVER_SCROLL.into(), 0., 0.));
}

fn refilter(app: &mut App, tx: &mut Tx) {
    reset_selection(app);
    for shelf in app.discover_visible_shelves() {
        tx.scroll_to_with(
            crate::state::discover_shelf_viewport(shelf.section),
            0.,
            0.,
            rune::tok::motion::SNAPPY,
        );
    }
}

fn clear_filters(app: &mut App) {
    app.discover.kind = DiscoverKind::All;
    app.discover.missing_only = false;
    reset_selection(app);
}

fn toolbar(s: &App, p: Paint) -> El {
    const KINDS: [DiscoverKind; 3] = [DiscoverKind::All, DiscoverKind::Movies, DiscoverKind::Shows];
    let d = &s.discover;
    let width = (super::sheet_width(s, p) - 405.).clamp(200., 380.);
    row()
        .key("disc-toolbar")
        .w_full()
        .px(28.)
        .py(10.)
        .gap(10.)
        .center_y()
        .flex_wrap()
        .child(
            SearchBar::new("disc-search", &d.search, |a: &mut App| {
                &mut a.discover.search
            })
            .shortcut_hint("/")
            .width(width)
            .placeholder("Search movies & shows to watch or request…")
            .on_change(|app: &mut App, _| reset_selection(app))
            .build(p),
        )
        .child(
            Segmented::new(
                "disc-kind",
                &KINDS.map(DiscoverKind::label),
                KINDS.iter().position(|k| *k == d.kind),
            )
            .fit()
            .on_pick(|app: &mut App, i, tx| {
                app.discover.kind = KINDS[i];
                refilter(app, tx);
            })
            .build(p),
        )
        .child(
            ghost_action("disc-missing", "Missing only", None, p)
                .focusable(true)
                .a11y_selected(d.missing_only)
                .fill(p.spec.accent.alpha(if d.missing_only { 0.17 } else { 0. }))
                .on_press(|app: &mut App, tx: &mut Tx| {
                    app.discover.missing_only = !app.discover.missing_only;
                    refilter(app, tx);
                }),
        )
}

fn header(s: &App, p: Paint) -> El {
    let tab = s.discover.tab;
    let items = [DiscoverTab::Discover, DiscoverTab::Requests].map(|t| {
        if t == DiscoverTab::Requests {
            TabItem::new(
                t.id(),
                format!("Requests · {} active", s.discover_active_count()),
            )
        } else {
            TabItem::new(t.id(), t.label())
        }
    });
    let short = s.win_h < 620.;
    col()
        .w_full()
        .child(
            row()
                .w_full()
                .center_y()
                .px(28.)
                .pt(if short { 5. } else { 14. })
                .gap(12.)
                .child(
                    text("Discover")
                        .font(serif(if short { 23. } else { 29. }, 600., 36.))
                        .color(p.text()),
                )
                .child(connection(s, p))
                .child(spacer())
                .child(
                    ghost_action("disc-refresh", "Refresh", None, p)
                        .focusable(true)
                        .on_press(refresh),
                ),
        )
        .child(
            row()
                .w_full()
                .px(28.)
                .gap(6.)
                .center_y()
                .child(
                    TabBar::new("disc-tabs", items.into(), tab.id())
                        .on_pick(|app: &mut App, id| {
                            let next = if id == "requests" {
                                DiscoverTab::Requests
                            } else {
                                DiscoverTab::Discover
                            };
                            app.set_discover_tab(next);
                        })
                        .build(p),
                )
                .child(keycap("[", p))
                .child(keycap("]", p))
                .child(spacer())
                .children(s.discover_can_peek().then(|| {
                    ghost_action("disc-toggle-peek", "Peek", Some("V"), p)
                        .focusable(true)
                        .fill(
                            p.spec
                                .accent
                                .alpha(if s.discover.peek_open { 0.17 } else { 0. }),
                        )
                        .on_press(|app: &mut App| {
                            app.toggle_discover_peek();
                        })
                })),
        )
        .child(divider_keyed(&p, "disc-tab-divider"))
}

pub fn view(s: &App, p: Paint) -> El {
    let d = &s.discover;
    let inspect = d.peek_open
        && d.peek_subject.is_some()
        && (d.tab == DiscoverTab::Discover || d.focus == DiscoverFocus::Peek);
    let takeover = inspect && !s.discover_peek_docked();
    let mut page = col().w_full().h_full().child(header(s, p));
    let mut body = row().key("disc-body").w_full().grow(1.).min_h(0.);
    if !takeover {
        let content = match d.tab {
            DiscoverTab::Discover => {
                page = page
                    .child(toolbar(s, p))
                    .child(divider_keyed(&p, "disc-toolbar-divider"));
                catalogue::body(s, p)
            }
            DiscoverTab::Requests => requests::body(s, p),
        };
        body = body.child(col().grow(1.).min_w(0.).h_full().child(content));
    }
    if inspect {
        body = body.child(dossier::body(s, p));
    }
    page.child(body)
}

// Catalogue

mod catalogue {
    use super::*;
    use crate::state::{
        DISCOVER_SCROLL, Route, discover_card_key, discover_local_card_key,
        discover_result_card_key, discover_shelf_section_key, discover_shelf_viewport, local_id,
    };
    use crate::theme::{clean_display_title, clipped_content, specular_rim};
    use crate::views::{cover_art, luminous_ring, plate, quiet_locator, sheet_width};
    use rune::tok::motion;
    use rune::{Align, Cursor, ScrollFade, ScrollSpec};
    use rune_ui::{EmptyState, icons};
    use runefin_core::models::{MediaItem, SeerrSearchResult};

    const GUTTER: f32 = 28.;
    const SECTION_GAP: f32 = 16.;
    const SHELF_HEAD: f32 = 30.;
    const SHELF_TOP: f32 = 16.;
    const SHELF_FOOT: f32 = 12.;
    const CARD_GAP: f32 = 16.;
    const RADIUS: f32 = 8.;
    const GRID_X: f32 = GUTTER;
    const GRID_GAP: f32 = 12.;
    const ROW_GAP: f32 = 22.;
    const PEEK_W: f32 = 356.;
    const SHORT_H: f32 = 620.;

    /// The Discover scroll body: shelves for an empty query, both grids for a search.
    pub(super) fn body(s: &App, p: Paint) -> El {
        let content = if s.discover_search_active() {
            search_content(s, p)
        } else {
            shelves_content(s, p)
        };
        col()
            .key(DISCOVER_SCROLL)
            .w_full()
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
            .child(content)
    }

    fn error_copy(lead: &str, reason: Option<&str>) -> String {
        match reason.map(str::trim) {
            Some("Seerr is not configured") => format!("{lead} · Seerr is not configured"),
            Some("Seerr request timed out") => format!("{lead} · Seerr timed out"),
            _ => lead.to_owned(),
        }
    }

    // ---- Shelves (empty query) ----

    fn shelf_art(s: &App) -> (f32, f32) {
        if s.win_h < SHORT_H {
            (132., 198.)
        } else {
            (164., 246.)
        }
    }

    fn shelves_content(s: &App, p: Paint) -> El {
        let d = &s.discover;
        let mut content = col().w_full().gap(SECTION_GAP).pb(28.);
        if let Some(reason) = d.error.as_deref() {
            let lead = if d.payload.is_some() {
                "Could not refresh Discover"
            } else {
                "Could not load Discover"
            };
            let message = error_copy(lead, Some(reason));
            content = content.child(col().w_full().px(GUTTER).pt(12.).child(super::error_banner(
                p,
                "disc-shelves-error",
                &message,
                super::refresh,
            )));
        }
        if d.payload.is_none() {
            if d.error.is_none() {
                content = content.child(waiting_shelves(s, p));
            }
            return content;
        }
        let shelves = s.discover_visible_shelves();
        if shelves.is_empty() {
            return content.child(shelves_empty(p));
        }
        let selected_shelf = shelves
            .iter()
            .find(|shelf| shelf.index == d.shelf)
            .or_else(|| {
                shelves
                    .iter()
                    .min_by_key(|shelf| shelf.index.abs_diff(d.shelf))
            });
        let (art_w, art_h) = shelf_art(s);
        let focus_grid = d.focus == DiscoverFocus::Grid && !d.search.edit.focused;
        for shelf in &shelves {
            let chosen = selected_shelf.is_some_and(|picked| picked.index == shelf.index);
            let col_at = if chosen {
                d.col.min(shelf.items.len().saturating_sub(1))
            } else {
                usize::MAX
            };
            let cards = shelf.items.iter().enumerate().map(|(i, item)| {
                let selected = chosen && i == col_at;
                shelf_card(
                    s,
                    p,
                    ShelfRef {
                        index: shelf.index,
                        section: shelf.section,
                    },
                    item,
                    CardState {
                        index: i,
                        selected,
                        hot: selected && focus_grid,
                    },
                    CardSize { w: art_w, h: art_h },
                )
            });
            let strip = row()
                .gap(CARD_GAP)
                .px(GUTTER)
                .pt(SHELF_TOP)
                .pb(SHELF_FOOT)
                .children(cards);
            content = content.child(
                col()
                    .key(discover_shelf_section_key(shelf.section))
                    .w_full()
                    .child(
                        row()
                            .w_full()
                            .h(SHELF_HEAD)
                            .px(GUTTER)
                            .gap(12.)
                            .center_y()
                            .child(
                                text(shelf.title.to_owned())
                                    .font(serif(20., 600., 26.))
                                    .color(p.text()),
                            ),
                    )
                    .child(
                        el().key(discover_shelf_viewport(shelf.section))
                            .w_full()
                            .scroll_x()
                            .scroll_x_wheel(true)
                            .scroll_edge_fade(36.)
                            .scroll_margin(GUTTER)
                            .child(strip),
                    ),
            );
        }
        content
    }

    fn waiting_shelves(s: &App, p: Paint) -> El {
        let (art_w, art_h) = shelf_art(s);
        let stock = p.spec.bg_card;
        let mut content = col()
            .key("disc-shelves-waiting")
            .w_full()
            .gap(SECTION_GAP)
            .pb(28.);
        for section in 0..3 {
            content = content.child(
                col()
                    .key(format!("disc-shelves-waiting-{section}"))
                    .w_full()
                    .child(
                        row()
                            .w_full()
                            .h(SHELF_HEAD)
                            .px(GUTTER)
                            .center_y()
                            .child(el().w(148.).h(22.).radius(5.).fill(stock)),
                    )
                    .child(
                        row()
                            .w_full()
                            .clip_rounded(0.)
                            .gap(CARD_GAP)
                            .px(GUTTER)
                            .pt(SHELF_TOP)
                            .pb(SHELF_FOOT)
                            .a11y_hidden()
                            .children((0..5).map(|_| {
                                el().w(art_w)
                                    .min_w(art_w)
                                    .h(art_h)
                                    .radius(RADIUS)
                                    .fill(stock)
                            })),
                    ),
            );
        }
        content
    }

    fn shelves_empty(p: Paint) -> El {
        EmptyState::new("disc-shelves-empty", &icons::FILTER, "No matching titles")
            .description("Nothing fits this kind and filter. Clear them to see the shelves again.")
            .action(
                ghost_action("disc-shelves-clear", "Clear filters", None, p)
                    .focusable(true)
                    .focus_ring(2., 2., p.spec.accent)
                    .on_press(|app: &mut App| super::clear_filters(app)),
            )
            .build(p)
    }

    // ---- Search grids ----

    struct GridMetrics {
        cols: usize,
        slot_w: f32,
        art_w: f32,
        art_h: f32,
    }

    fn grid_metrics(s: &App, p: Paint) -> GridMetrics {
        let cols = s.discover_grid_cols().max(1);
        let reserved = if s.discover_peek_docked() { PEEK_W } else { 0. };
        let inner = (sheet_width(s, p) - reserved - 2. * GRID_X).max(260.);
        let slot_w = ((inner - GRID_GAP * (cols - 1) as f32) / cols as f32)
            .floor()
            .max(80.);
        let art_w = if s.win_h < SHORT_H {
            slot_w.min(126.)
        } else {
            slot_w
        };
        GridMetrics {
            cols,
            slot_w,
            art_w,
            art_h: art_w * 1.5,
        }
    }

    fn grid_cell(metrics: &GridMetrics, card: El) -> El {
        col()
            .w(metrics.slot_w)
            .min_w(metrics.slot_w)
            .items_start()
            .child(card)
    }

    fn search_content(s: &App, p: Paint) -> El {
        let d = &s.discover;
        let local = s.discover_filtered_local();
        let remote = s.discover_filtered_results();
        let loading = d.search_loading;
        let error = d
            .search_error
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty());
        let mut content = col().w_full().gap(18.).pt(SHELF_TOP).pb(28.);
        if local.is_empty() && remote.is_empty() {
            if let Some(reason) = error {
                let message = error_copy("Could not search Seerr", Some(reason));
                return content.child(seerr_problem(p, &message));
            }
            if loading {
                return content.child(
                    EmptyState::new("disc-search-loading", &icons::REFRESH, "Searching titles…")
                        .description("Checking the local archive and Seerr.")
                        .build(p),
                );
            }
            return content.child(no_results(p));
        }
        let metrics = grid_metrics(s, p);
        let total = local.len() + remote.len();
        let focus_grid = d.focus == DiscoverFocus::Grid && !d.search.edit.focused;
        let at = d.grid_selected.min(total.saturating_sub(1));
        if !local.is_empty() {
            content = content.child(local_section(s, p, &local, at, focus_grid, &metrics));
        }
        if let Some(reason) = error {
            let message = error_copy("Could not search Seerr", Some(reason));
            content = content.child(seerr_problem(p, &message));
        } else if !remote.is_empty() {
            content = content.child(remote_section(
                s,
                p,
                &remote,
                local.len(),
                at,
                focus_grid,
                &metrics,
            ));
        } else if loading {
            content = content.child(seerr_waiting(p, &metrics));
        }
        content
    }

    fn section_heading(p: Paint, title: &str) -> El {
        row().w_full().h(26.).gap(8.).center_y().child(
            text(title.to_owned())
                .font(serif(20., 600., 26.))
                .color(p.text()),
        )
    }

    fn local_section(
        s: &App,
        p: Paint,
        items: &[&MediaItem],
        at: usize,
        focus_grid: bool,
        metrics: &GridMetrics,
    ) -> El {
        let mut grid = col().w_full().gap(ROW_GAP);
        for (row_idx, chunk) in items.chunks(metrics.cols).enumerate() {
            let start = row_idx * metrics.cols;
            let mut row_el = row().w_full().gap(GRID_GAP);
            for (i, item) in chunk.iter().enumerate() {
                let index = start + i;
                let selected = index == at;
                let card = local_card(
                    s,
                    p,
                    item,
                    CardState {
                        index,
                        selected,
                        hot: selected && focus_grid,
                    },
                    metrics,
                );
                row_el = row_el.child(grid_cell(metrics, card));
            }
            grid = grid.child(row_el.key(format!("disc-results-local-row-{row_idx}")));
        }
        col()
            .key("disc-results-local")
            .w_full()
            .px(GRID_X)
            .gap(14.)
            .child(section_heading(p, "In your archive"))
            .child(grid)
    }

    fn remote_section(
        s: &App,
        p: Paint,
        items: &[&SeerrSearchResult],
        offset: usize,
        at: usize,
        focus_grid: bool,
        metrics: &GridMetrics,
    ) -> El {
        let mut grid = col().w_full().gap(ROW_GAP);
        for (row_idx, chunk) in items.chunks(metrics.cols).enumerate() {
            let start = row_idx * metrics.cols;
            let mut row_el = row().w_full().gap(GRID_GAP);
            for (i, item) in chunk.iter().enumerate() {
                let index = offset + start + i;
                let selected = index == at;
                let card = result_card(
                    s,
                    p,
                    item,
                    CardState {
                        index,
                        selected,
                        hot: selected && focus_grid,
                    },
                    metrics,
                );
                row_el = row_el.child(grid_cell(metrics, card));
            }
            grid = grid.child(row_el.key(format!("disc-results-seerr-row-{row_idx}")));
        }
        col()
            .key("disc-results-seerr")
            .w_full()
            .px(GRID_X)
            .gap(14.)
            .child(section_heading(
                p,
                &format!("Seerr · TMDB · {}", items.len()),
            ))
            .child(grid)
    }

    fn seerr_problem(p: Paint, message: &str) -> El {
        col()
            .key("disc-results-seerr")
            .w_full()
            .px(GRID_X)
            .gap(14.)
            .child(section_heading(p, "Seerr · TMDB"))
            .child(super::error_banner(
                p,
                "disc-search-error",
                message,
                super::refresh,
            ))
    }

    fn seerr_waiting(p: Paint, metrics: &GridMetrics) -> El {
        let stock = p.spec.bg_card;
        let cards = (0..metrics.cols.min(5)).map(|_| {
            grid_cell(
                metrics,
                el().w(metrics.art_w)
                    .min_w(metrics.art_w)
                    .h(metrics.art_h)
                    .radius(RADIUS)
                    .fill(stock),
            )
        });
        col()
            .key("disc-results-seerr")
            .w_full()
            .px(GRID_X)
            .gap(14.)
            .child(section_heading(p, "Seerr · TMDB"))
            .child(row().w_full().gap(GRID_GAP).children(cards))
    }

    fn no_results(p: Paint) -> El {
        EmptyState::new("disc-search-empty", &icons::SEARCH, "No titles found")
            .description("Neither the local archive nor Seerr matched this search.")
            .action(
                ghost_action("disc-search-clear", "Clear search", None, p)
                    .focusable(true)
                    .focus_ring(2., 2., p.spec.accent)
                    .on_press(|app: &mut App| {
                        app.clear_discover_search();
                        super::reset_selection(app);
                    }),
            )
            .build(p)
    }

    // ---- Cards ----

    fn card_title(raw: &str) -> String {
        if raw.trim().is_empty() {
            "Untitled".to_owned()
        } else {
            raw.to_owned()
        }
    }

    fn spoken_label(parts: &[&str]) -> String {
        parts
            .iter()
            .map(|part| part.trim())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn seerr_meta(sr: &SeerrSearchResult) -> String {
        let kind = match sr.media_type.trim().to_ascii_lowercase().as_str() {
            "movie" => "Movie",
            "tv" => "TV",
            _ => "",
        };
        let year = sr.year.as_deref().map(str::trim).filter(|y| !y.is_empty());
        match (year, kind.is_empty()) {
            (Some(year), false) => format!("{year} · {kind}"),
            (Some(year), true) => year.to_owned(),
            (None, false) => kind.to_owned(),
            (None, true) => String::new(),
        }
    }

    fn local_meta(item: &MediaItem) -> String {
        let lower = item.item_type.trim().to_ascii_lowercase();
        let kind = match lower.as_str() {
            "movie" | "film" => "Movie",
            "series" | "tv" | "show" => "TV",
            _ => "",
        };
        let year = item.production_year.map(|year| year.to_string());
        match (year, kind.is_empty()) {
            (Some(year), false) => format!("{year} · {kind}"),
            (Some(year), true) => year,
            (None, false) => kind.to_owned(),
            (None, true) => String::new(),
        }
    }

    /// Highest-priority mark for a result card, or none for a missing unrequested title.
    fn seerr_status(sr: &SeerrSearchResult) -> Option<&'static str> {
        if sr.media_status_code == Some(4) {
            return Some("Partial");
        }
        if sr.is_in_library || local_id(sr).is_some() {
            return Some("In Library");
        }
        match sr.media_status_code {
            Some(5) => return Some("Available"),
            Some(3) => return Some("Processing"),
            _ => {}
        }
        match sr.request_status_code {
            Some(1) => return Some("Pending"),
            Some(2) => return Some("Approved"),
            Some(3) => return Some("Declined"),
            Some(4) => return Some("Failed"),
            Some(5) => return Some("Completed"),
            _ => {}
        }
        if sr.media_status_code == Some(2) {
            return Some("Pending");
        }
        match sr.status.as_deref().map(str::trim) {
            Some(s)
                if s.eq_ignore_ascii_case("partially available")
                    || s.eq_ignore_ascii_case("partial") =>
            {
                Some("Partial")
            }
            Some(s)
                if s.eq_ignore_ascii_case("pending")
                    || s.eq_ignore_ascii_case("pending approval") =>
            {
                Some("Pending")
            }
            Some(s) if s.eq_ignore_ascii_case("approved") => Some("Approved"),
            Some(s)
                if s.eq_ignore_ascii_case("processing")
                    || s.eq_ignore_ascii_case("downloading") =>
            {
                Some("Processing")
            }
            Some(s) if s.eq_ignore_ascii_case("declined") => Some("Declined"),
            Some(s) if s.eq_ignore_ascii_case("failed") => Some("Failed"),
            Some(s) if s.eq_ignore_ascii_case("completed") => Some("Completed"),
            Some(s) if s.eq_ignore_ascii_case("available") => Some("Available"),
            _ => None,
        }
    }

    fn card_shell(p: Paint, key: String, w: f32, spoken: String, selected: bool) -> El {
        let mut card = col()
            .key(key)
            .w(w)
            .min_w(w)
            .gap(8.)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .radius(RADIUS)
            .focus_ring(
                2.,
                2.,
                if selected {
                    Color::TRANSPARENT
                } else {
                    p.spec.accent
                },
            )
            .label(spoken)
            .hover_group_pointer();
        if !p.reduced_motion {
            card = card.hover_motion(motion::SNAPPY, motion::SNAPPY);
        }
        card
    }

    fn caption_block(p: Paint, w: f32, title: &str, meta: &str, expand: bool) -> El {
        let title = text(title.to_owned())
            .font(sans(13., 550., 17.))
            .color(p.text());
        col()
            .w(w)
            .gap(2.)
            .child(if expand {
                title.wrap_anywhere()
            } else {
                title.h(17.).truncate()
            })
            .child(
                text(meta.to_owned())
                    .h(15.)
                    .font(num(11.5, 450., 15.))
                    .color(p.muted())
                    .truncate(),
            )
    }

    struct PrintSpec<'a> {
        key: &'a str,
        w: f32,
        h: f32,
        selected: bool,
        hot: bool,
    }

    #[derive(Clone, Copy)]
    struct CardSize {
        w: f32,
        h: f32,
    }

    #[derive(Clone, Copy)]
    struct CardState {
        index: usize,
        selected: bool,
        hot: bool,
    }

    #[derive(Clone, Copy)]
    struct ShelfRef {
        index: usize,
        section: &'static str,
    }

    fn print_card(p: Paint, spec: &PrintSpec<'_>, art: El, overlay: Option<El>) -> El {
        let frame = col()
            .w(spec.w)
            .min_w(spec.w)
            .h(spec.h)
            .child(clipped_content(RADIUS, art))
            .child(specular_rim(RADIUS, p.hair).inert());
        let mut print = plate(p, spec.w, spec.h);
        if spec.selected {
            let ring = if spec.hot {
                luminous_ring(p, RADIUS).key(format!("{}:hot", spec.key))
            } else {
                quiet_locator(p, RADIUS).key(format!("{}:locator", spec.key))
            };
            print = print.child(ring);
        }
        print = print.child(frame);
        if let Some(overlay) = overlay {
            print = print.child(overlay);
        }
        print
    }

    fn add_status(art: El, p: Paint, card_key: &str, label: Option<&str>) -> El {
        match label {
            Some(label) => art.child(super::badge(p, format!("{card_key}:badge"), label).pin(
                Some(8.),
                Some(8.),
                None,
                None,
            )),
            None => art,
        }
    }

    fn missing_art(p: Paint, title: &str) -> El {
        let initials: String = title
            .split_whitespace()
            .filter_map(|part| part.chars().next())
            .take(2)
            .collect();
        col().w_full().h_full().center().child(
            text(initials)
                .font(serif(36., 550., 42.))
                .color(p.muted().alpha(0.55)),
        )
    }

    fn art_box_remote(s: &App, p: Paint, sr: &SeerrSearchResult, w: f32, h: f32) -> El {
        let raw = sr
            .poster_path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty());
        let mut art = el().w(w).h(h);
        if let Some(img) = s.get_seerr_art(raw, "w342") {
            return art.child(cover_art(img, false, Align::Center));
        }
        let title = card_title(&sr.title);
        art = art.fill(p.spec.bg_card).child(missing_art(p, &title));
        if let Some(raw) = raw {
            let raw = raw.to_owned();
            art = art.on_visible(move |app: &mut App, visible, _| {
                if visible {
                    app.request_seerr_art(Some(&raw), "w342");
                }
            });
        }
        art
    }

    fn art_box_local(s: &App, p: Paint, item: &MediaItem, w: f32, h: f32) -> El {
        let (id, kind, width) = crate::views::card_art_spec(item, false);
        let title = card_title(&clean_display_title(&item.name));
        let mut art = el().w(w).h(h);
        if let Some(img) = s.get_artwork(id, kind, width) {
            return art.child(cover_art(img, item.is_youtube, Align::Center));
        }
        art = art.fill(p.spec.bg_card).child(missing_art(p, &title));
        let id_owned = id.to_owned();
        art.on_visible(move |app: &mut App, visible, _| {
            if visible {
                app.request_artwork(&id_owned, kind, width);
            }
        })
    }

    fn select_print(app: &mut App, tx: &mut Tx) {
        // Reuse keyboard Peek's subject lookup, including the local-to-TMDB join.
        if app.discover.peek_open {
            app.discover.peek_open = false;
            app.toggle_discover_peek();
        }
        app.discover.focus = DiscoverFocus::Grid;
        app.discover.search.open = false;
        tx.blur();
    }

    fn shelf_card(
        s: &App,
        p: Paint,
        shelf: ShelfRef,
        item: &SeerrSearchResult,
        at: CardState,
        size: CardSize,
    ) -> El {
        let card_key = discover_card_key(shelf.section, item, "card");
        let title = card_title(&item.title);
        let meta = seerr_meta(item);
        let status = seerr_status(item);
        let spoken = spoken_label(&[title.as_str(), meta.as_str(), status.unwrap_or("")]);
        let art = add_status(
            art_box_remote(s, p, item, size.w, size.h),
            p,
            &card_key,
            status,
        );
        let print = print_card(
            p,
            &PrintSpec {
                key: &card_key,
                w: size.w,
                h: size.h,
                selected: at.selected,
                hot: at.hot,
            },
            art,
            None,
        );
        let caption = caption_block(p, size.w, &title, &meta, false);
        let mut card = card_shell(p, card_key, size.w, spoken, at.selected);
        let (section_index, index) = (shelf.index, at.index);
        card = card.on_press(move |app: &mut App, tx: &mut Tx| {
            app.discover.shelf = section_index;
            app.discover.col = index;
            select_print(app, tx);
        });
        card = card.on_double_press(move |app: &mut App, tx: &mut Tx| {
            app.discover.shelf = section_index;
            app.discover.col = index;
            app.discover.focus = DiscoverFocus::Grid;
            let _ = app.activate_discover(false, tx);
        });
        card.child(print).child(caption)
    }

    fn result_card(
        s: &App,
        p: Paint,
        item: &SeerrSearchResult,
        at: CardState,
        metrics: &GridMetrics,
    ) -> El {
        let card_key = discover_result_card_key(item, "card");
        let title = card_title(&item.title);
        let meta = seerr_meta(item);
        let status = seerr_status(item);
        let spoken = spoken_label(&[title.as_str(), meta.as_str(), status.unwrap_or("")]);
        let art = add_status(
            art_box_remote(s, p, item, metrics.art_w, metrics.art_h),
            p,
            &card_key,
            status,
        );
        let print = print_card(
            p,
            &PrintSpec {
                key: &card_key,
                w: metrics.art_w,
                h: metrics.art_h,
                selected: at.selected,
                hot: at.hot,
            },
            art,
            None,
        );
        let mut caption = caption_block(p, metrics.art_w, &title, &meta, at.selected);
        if at.selected {
            // A late archive section or a docked Peek can move the selection without a keypress.
            let key = card_key.clone();
            caption = caption
                .key(format!("{key}:caption:{}:{}", metrics.cols, at.index))
                .on_mount(move |_: &mut App, tx: &mut Tx| tx.scroll_center(key.clone()));
        }
        let mut card = card_shell(p, card_key, metrics.art_w, spoken, at.selected);
        let index = at.index;
        card = card.on_press(move |app: &mut App, tx: &mut Tx| {
            app.discover.grid_selected = index;
            select_print(app, tx);
        });
        card = card.on_double_press(move |app: &mut App, tx: &mut Tx| {
            app.discover.grid_selected = index;
            app.discover.focus = DiscoverFocus::Grid;
            let _ = app.activate_discover(false, tx);
        });
        card.child(print).child(caption)
    }

    fn local_card(s: &App, p: Paint, item: &MediaItem, at: CardState, metrics: &GridMetrics) -> El {
        let card_key = discover_local_card_key(item, "card");
        let title = card_title(&clean_display_title(&item.name));
        let meta = local_meta(item);
        let status = "In Library";
        let spoken = spoken_label(&[title.as_str(), meta.as_str(), status]);
        let art = add_status(
            art_box_local(s, p, item, metrics.art_w, metrics.art_h),
            p,
            &card_key,
            Some(status),
        );
        let overlay = local_actions(
            &item.id,
            item.item_type.eq_ignore_ascii_case("movie"),
            &title,
            &card_key,
            at.index,
        );
        let print = print_card(
            p,
            &PrintSpec {
                key: &card_key,
                w: metrics.art_w,
                h: metrics.art_h,
                selected: at.selected,
                hot: at.hot,
            },
            art,
            Some(overlay),
        );
        let caption = caption_block(p, metrics.art_w, &title, &meta, at.selected);
        let mut card = card_shell(p, card_key, metrics.art_w, spoken, at.selected);
        let index = at.index;
        card = card.on_press(move |app: &mut App, tx: &mut Tx| {
            app.discover.grid_selected = index;
            select_print(app, tx);
        });
        card = card.on_double_press(move |app: &mut App, tx: &mut Tx| {
            app.discover.grid_selected = index;
            app.discover.focus = DiscoverFocus::Grid;
            let _ = app.activate_discover(false, tx);
        });
        card.child(print).child(caption)
    }

    /// Direct Open/Play affordances for a local-only result, under the pointer.
    fn local_actions(
        item_id: &str,
        playable: bool,
        title: &str,
        card_key: &str,
        index: usize,
    ) -> El {
        let mut pill = row()
            .padding(3.)
            .gap(2.)
            .radius(17.)
            .center_y()
            .fill(Color::srgb(0x0e0e11).alpha(0.84))
            .border(1., Color::WHITE.alpha(0.16));
        if playable {
            let id = item_id.to_owned();
            pill = pill.child(pill_button(
                format!("{card_key}:play"),
                "Play",
                format!("Play {title}"),
                move |app: &mut App| {
                    app.discover.grid_selected = index;
                    app.discover.focus = DiscoverFocus::Grid;
                    app.play_item(id.clone(), None);
                },
            ));
        }
        let id = item_id.to_owned();
        pill = pill.child(pill_button(
            format!("{card_key}:open"),
            "Open",
            format!("Open {title}"),
            move |app: &mut App| {
                app.discover.grid_selected = index;
                app.discover.focus = DiscoverFocus::Grid;
                app.navigate(Route::Detail(id.clone()));
            },
        ));
        pill.pin(Some(8.), None, None, Some(8.))
            .group_opacity(0., 1.)
    }

    fn pill_button(
        key: String,
        label: &'static str,
        spoken: String,
        press: impl Fn(&mut App) + 'static,
    ) -> El {
        row()
            .key(key)
            .h(24.)
            .px(8.)
            .radius(12.)
            .center_y()
            .cursor(Cursor::Pointer)
            .hover_fill(Color::WHITE.alpha(0.18))
            .on_press(move |app: &mut App| press(app))
            .focusable(false)
            .label(spoken)
            .child(
                text(label)
                    .font(sans(11.5, 600., 15.))
                    .color(Color::srgb(0xf4f0e8)),
            )
    }
}

// Dossier

mod dossier {
    use super::*;
    use crate::state::{DiscoverAction, seerr_allowed_seasons};
    use crate::theme::{
        ambient_glow_layer, clipped_content, primary_cta, raised_sheet, shadow_carrier,
        specular_rim,
    };
    use crate::views::action_focus;
    use rune::{Align, Cursor, Image, ScrollFade, ScrollSpec, Spring};
    use runefin_core::models::{SeerrDetail, SeerrSearchResult, format_runtime_short};
    use std::f32::consts::PI;

    thread_local! {
        static MORE_BELOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    const PEEK_MASK: [(f32, f32); 6] = [
        (0., 0.94),
        (0.28, 0.86),
        (0.52, 0.58),
        (0.74, 0.24),
        (0.90, 0.05),
        (1., 0.),
    ];

    pub(super) fn body(s: &App, p: Paint) -> El {
        let mut sheet = raised_sheet(p, dossier_content(s, p)).w_full();
        if !p.dark() {
            sheet = sheet
                .fill(Color::srgb(0xfffdf8))
                .border(p.hair, p.spec.ink.alpha(0.22));
        }
        if s.discover_peek_docked() {
            el().key("disc-dossier")
                .w(356.)
                .min_w(356.)
                .h_full()
                .py(10.)
                .pr(10.)
                .child(sheet.h_full())
        } else {
            let base = s
                .discover
                .peek_subject
                .as_ref()
                .map(base_key)
                .unwrap_or_else(|| "disc:peek:none".into());
            let back = back_button(p, &base);
            let column = col()
                .w_full()
                .max_w(640.)
                .h_full()
                .pb(8.)
                .child(
                    row()
                        .w_full()
                        .h(34.)
                        .center_y()
                        .child(back)
                        .child(spacer())
                        .children(
                            MORE_BELOW
                                .get()
                                .then(|| crate::theme::hint_pair("PgDn", "more", p)),
                        ),
                )
                .child(sheet.grow(1.).min_h(0.));
            col().key("disc-dossier").w_full().grow(1.).min_h(0.).child(
                row()
                    .w_full()
                    .grow(1.)
                    .min_h(0.)
                    .justify_center()
                    .child(column),
            )
        }
    }

    fn back_button(p: Paint, base: &str) -> El {
        ghost_action(format!("{base}:back"), "Back", None, p)
            .focusable(true)
            .on_press(|app: &mut App| {
                if let Some((kind, id)) = app.discover.peek_trail.pop() {
                    app.discover.peek_subject = None;
                    app.show_discover_peek_subject(&kind, id);
                } else {
                    app.toggle_discover_peek();
                }
            })
    }

    fn dossier_content(s: &App, p: Paint) -> El {
        let Some(subject) = s.discover.peek_subject.clone() else {
            return col().w_full().h_full().center().child(
                text("Nothing to inspect")
                    .font(sans(12.5, 450., 18.))
                    .color(p.muted()),
            );
        };
        let base = base_key(&subject);
        let detail = s
            .discover
            .peek_detail
            .as_ref()
            .filter(|d| detail_matches(d, &subject));
        let meta = meta_for(s, &subject, detail);
        let loading = detail.is_none() && s.discover.peek_error.is_none();
        let failed = detail.is_none() && s.discover.peek_error.is_some();
        let actions = s.discover_peek_actions();
        let compact = s.win_h < 620.;

        let mut scroll = col()
            .key(format!("{base}:scroll"))
            .w_full()
            .grow(1.)
            .min_h(0.)
            .scroll(ScrollSpec::default())
            .on_scroll_tail_gap_if(1., |_: &mut App, more| MORE_BELOW.replace(more) != more)
            .scroll_fade(
                ScrollFade::strength(16.)
                    .linear()
                    .with_end(ScrollFade::strength(20.).linear()),
            );

        if let Some(meta) = &meta
            && let Some(band) = still_band(
                s,
                p,
                &base,
                meta.backdrop.as_deref(),
                meta.poster.as_deref(),
            )
        {
            scroll = scroll.child(band);
        }

        let mut content = col()
            .w_full()
            .px(18.)
            .pt(4.)
            .pb(20.)
            .gap(if compact { 6. } else { 14. });
        let title = meta.as_ref().map_or_else(
            || {
                if loading {
                    "Loading…".to_owned()
                } else {
                    "Details unavailable".to_owned()
                }
            },
            |meta| meta.title.clone(),
        );
        let mut heading = col().w_full().gap(if compact { 2. } else { 6. }).child(
            text(title)
                .key(format!("{base}:title"))
                .font(serif(22., 600., 27.))
                .color(p.text())
                .wrap(),
        );
        if let Some(meta) = &meta {
            let facts = facts_line(meta);
            let label = status_label(meta);
            let note = status_note(meta);
            if !facts.is_empty() || label.is_some() {
                let mut line = row().w_full().flex_wrap().gap(8.).center_y();
                if !facts.is_empty() {
                    line = line.child(
                        text(facts)
                            .key(format!("{base}:facts"))
                            .font(num(12.5, 500., 17.))
                            .color(p.muted())
                            .wrap(),
                    );
                }
                if let Some(label) = label {
                    line = line.child(badge(p, format!("{base}:status"), label));
                }
                if let Some(note) = note {
                    line = line.child(
                        text(format!("· {note}"))
                            .key(format!("{base}:status-note"))
                            .font(sans(11.5, 450., 16.))
                            .color(p.muted())
                            .wrap(),
                    );
                }
                heading = heading.child(line);
            }
        }
        content = content.child(heading);

        if loading {
            content = content.child(
                text("Loading details…")
                    .key(format!("{base}:loading"))
                    .font(sans(12.5, 450., 18.))
                    .color(p.muted())
                    .wrap(),
            );
        } else if failed {
            content = content.child(
                row()
                    .w_full()
                    .padding(10.)
                    .radius(8.)
                    .fill(p.spec.ink.alpha(0.055))
                    .child(
                        text("Could not load details")
                            .key(format!("{base}:error"))
                            .font(sans(12.5, 470., 18.))
                            .color(p.text())
                            .wrap(),
                    ),
            );
        }

        if let Some(meta) = &meta {
            if let Some(download) = dossier_download_line(meta, p, &base) {
                content = content.child(download);
            }
            if !meta.genres.is_empty() {
                let mut genres = row()
                    .key(format!("{base}:genres"))
                    .w_full()
                    .flex_wrap()
                    .gap(6.);
                for (i, genre) in meta.genres.iter().enumerate() {
                    genres = genres.child(
                        row()
                            .key(format!("{base}:genre-{i}"))
                            .px(7.)
                            .py(3.)
                            .radius(6.)
                            .fill(p.spec.ink.alpha(0.055))
                            .child(
                                text(genre.clone())
                                    .font(sans(11.5, 500., 16.))
                                    .color(p.muted())
                                    .wrap(),
                            ),
                    );
                }
                content = content.child(genres);
            }

            if let Some(raw) = meta
                .overview
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                let copy = crate::views::home::synopsis(raw, if compact { 156 } else { 220 });
                if !copy.is_empty() {
                    content = content.child(
                        text(copy)
                            .key(format!("{base}:overview"))
                            .font(sans(13., 420., 20.))
                            .color(p.text().alpha(0.82))
                            .wrap(),
                    );
                }
            }

            let mut lines = Vec::new();
            if !meta.directors.is_empty() {
                lines.push(credit_line(
                    p,
                    format!("{base}:directors"),
                    if meta.directors.len() == 1 {
                        "Director"
                    } else {
                        "Directors"
                    },
                    &meta.directors,
                ));
            }
            if !meta.cast.is_empty() {
                let cast = meta.cast.iter().take(4).cloned().collect::<Vec<_>>();
                lines.push(credit_line(p, format!("{base}:cast"), "Cast", &cast));
            }
            if !lines.is_empty() {
                content = content.child(
                    col()
                        .key(format!("{base}:credits"))
                        .w_full()
                        .gap(6.)
                        .children(lines),
                );
            }

            if let Some(detail) = detail
                && let Some(similar) = similar_section(s, p, &base, &subject, &detail.similar)
            {
                content = content.child(similar);
            }
        }

        scroll = scroll.child(content);
        let mut shell = col().w_full().h_full();
        if s.discover_peek_docked() && !s.discover.peek_trail.is_empty() {
            shell = shell.child(row().px(8.).py(4.).child(back_button(p, &base)));
        }
        shell = shell.child(scroll);
        if s.discover_peek_docked() && MORE_BELOW.get() {
            shell = shell.child(
                row()
                    .w_full()
                    .h(24.)
                    .px(18.)
                    .center_y()
                    .child(crate::theme::hint_pair("PgDn", "more", p)),
            );
        }
        if !actions.is_empty() {
            shell = shell
                .child(divider_keyed(&p, format!("{base}:divider")))
                .child(actions_bar(s, p, &base, &actions));
        }
        shell
    }

    fn actions_bar(s: &App, p: Paint, base: &str, actions: &[DiscoverAction]) -> El {
        let mut bar = col()
            .w_full()
            .px(18.)
            .py(if s.win_h < 620. { 8. } else { 14. })
            .gap(8.);
        let stacked = actions.len() > 2
            || s.discover_peek_docked()
                && actions
                    .iter()
                    .any(|action| action.label().chars().count() >= 16);
        if actions.len() <= 2 && !stacked {
            let mut line = row().w_full().gap(8.);
            for (i, action) in actions.iter().enumerate() {
                let button = action_button(s, p, base, i, action);
                let cell = if actions.len() == 2 && i == 0 {
                    let first = if matches!(action, DiscoverAction::Play) {
                        92.
                    } else {
                        132.
                    };
                    el().w(first).min_w(first)
                } else {
                    el().grow(1.).min_w(0.).w(0.)
                };
                line = line.child(cell.child(button));
            }
            bar = bar.child(line);
        } else {
            for (i, action) in actions.iter().enumerate() {
                bar = bar.child(action_button(s, p, base, i, action));
            }
        }
        bar
    }

    fn action_button(s: &App, p: Paint, base: &str, index: usize, action: &DiscoverAction) -> El {
        let label = match action {
            DiscoverAction::Request { .. } => "Review request…",
            _ => action.label(),
        };
        let active = s.discover.focus == DiscoverFocus::Peek && s.discover.peek_action_btn == index;
        let key = format!("{base}:action-{}", action_part(action));
        let button = if index == 0 {
            primary_cta(key, label, None, p).h(34.).justify_center()
        } else {
            ghost_action(key, label, None, p)
                .h(34.)
                .justify_center()
                .fill(p.spec.ink.alpha(0.055))
                .hover_fill(p.spec.ink.alpha(0.11))
        };
        let expected = action.clone();
        let subject = s.discover.peek_subject.clone();
        let button = button.w_full().on_press(move |app: &mut App, tx: &mut Tx| {
            if app.discover.peek_subject != subject
                || app.discover_peek_actions().get(index) != Some(&expected)
            {
                return;
            }
            app.discover.focus = DiscoverFocus::Peek;
            app.discover.peek_action_btn = index;
            let _ = app.activate_discover(false, tx);
        });
        action_focus(button, p, active, "disc-peek-hot").w_full()
    }

    fn action_part(action: &DiscoverAction) -> &'static str {
        match action {
            DiscoverAction::Play => "play",
            DiscoverAction::OpenLocal(_) => "open-local",
            DiscoverAction::Request { .. } => "request",
            DiscoverAction::RequestSeasons { .. } => "request-seasons",
            DiscoverAction::ViewRequests { .. } => "view-requests",
            DiscoverAction::Refresh => "refresh",
            DiscoverAction::Retry => "retry",
        }
    }

    struct Meta {
        title: String,
        year: Option<String>,
        overview: Option<String>,
        poster: Option<String>,
        backdrop: Option<String>,
        rating: Option<f64>,
        runtime: Option<i32>,
        seasons: Option<usize>,
        genres: Vec<String>,
        directors: Vec<String>,
        cast: Vec<String>,
        jellyfin_id: Option<String>,
        media_status: Option<i32>,
        request_status: Option<i32>,
        is_in_library: bool,
        download_progress: Option<f64>,
        download_eta: Option<String>,
        partial: bool,
    }

    fn meta_for(s: &App, subject: &(String, i64), detail: Option<&SeerrDetail>) -> Option<Meta> {
        let basic = basic_for(s, subject);
        if detail.is_none() && basic.is_none() {
            return None;
        }
        let d = detail;
        let b = basic.as_ref();
        let pick = |a: Option<&str>, b: Option<&str>| {
            a.map(str::trim)
                .filter(|value| !value.is_empty())
                .or_else(|| b.map(str::trim).filter(|value| !value.is_empty()))
                .map(str::to_owned)
        };
        let jellyfin_id = match d {
            Some(detail) => detail.jellyfin_media_id.as_deref(),
            None => b.and_then(|b| b.jellyfin_media_id.as_deref()),
        }
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
        let media_status =
            d.map_or_else(|| b.and_then(|b| b.media_status_code), |d| d.media_status);
        let request_status = d.map_or_else(
            || b.and_then(|b| b.request_status_code),
            |d| {
                d.requests
                    .iter()
                    .map(|row| row.request_status)
                    .find(|code| matches!(code, 1 | 2))
                    .or_else(|| {
                        d.requests
                            .iter()
                            .map(|row| row.request_status)
                            .find(|code| matches!(code, 3 | 4))
                    })
                    .or_else(|| d.requests.first().map(|row| row.request_status))
            },
        );
        // Detail carries progress; the loaded request row carries the same download's ETA.
        let request_row = s.discover.requests.iter().find(|row| {
            row.tmdb_id == subject.1 && kind_of(&row.media_type) == Some(subject.0.as_str())
        });
        let download_progress = d
            .and_then(|d| d.download_progress)
            .or_else(|| request_row.and_then(|row| row.download_progress))
            .filter(|value| value.is_finite() && (0.0..=100.0).contains(value));
        let download_eta = eta_label(request_row.and_then(|row| row.download_eta.as_deref()));
        let partial = media_status == Some(4)
            || (jellyfin_id.is_some()
                && subject.0 == "tv"
                && d.is_some_and(|d| !seerr_allowed_seasons(d).is_empty()));
        let seasons = d.and_then(|d| {
            let mut numbers = std::collections::BTreeSet::new();
            for season in &d.seasons {
                if season.season_number >= 1 {
                    numbers.insert(season.season_number);
                }
            }
            (!numbers.is_empty()).then_some(numbers.len())
        });
        let rating = |value: f64| {
            value
                .is_finite()
                .then_some(value)
                .filter(|value| *value > 0.)
        };
        Some(Meta {
            title: pick(d.map(|d| d.title.as_str()), b.map(|b| b.title.as_str()))
                .unwrap_or_else(|| "Untitled".into()),
            year: pick(
                d.and_then(|d| d.year.as_deref()),
                b.and_then(|b| b.year.as_deref()),
            ),
            overview: pick(
                d.and_then(|d| d.overview.as_deref()),
                b.and_then(|b| b.overview.as_deref()),
            ),
            poster: valid_path(d.and_then(|d| d.poster_path.as_deref()))
                .or_else(|| valid_path(b.and_then(|b| b.poster_path.as_deref()))),
            backdrop: valid_path(d.and_then(|d| d.backdrop_path.as_deref()))
                .or_else(|| valid_path(b.and_then(|b| b.backdrop_path.as_deref()))),
            rating: d
                .and_then(|d| d.vote_average)
                .and_then(rating)
                .or_else(|| b.and_then(|b| b.vote_average).and_then(rating)),
            runtime: d.and_then(|d| d.runtime_mins).filter(|mins| *mins > 0),
            seasons,
            genres: d.map(|d| clean_list(&d.genres)).unwrap_or_default(),
            directors: d.map(|d| clean_list(&d.directors)).unwrap_or_default(),
            cast: d.map(|d| clean_list(&d.cast)).unwrap_or_default(),
            jellyfin_id,
            media_status,
            request_status,
            is_in_library: d.is_none() && b.is_some_and(|b| b.is_in_library),
            download_progress,
            download_eta,
            partial,
        })
    }

    fn basic_for(s: &App, subject: &(String, i64)) -> Option<SeerrSearchResult> {
        let matches = |result: &SeerrSearchResult| {
            result.id == subject.1 && kind_of(&result.media_type) == Some(subject.0.as_str())
        };
        if let Some(payload) = &s.discover.payload {
            for shelf in [
                &payload.trending,
                &payload.movies,
                &payload.tv,
                &payload.upcoming_movies,
                &payload.upcoming_tv,
            ] {
                if let Some(result) = shelf.iter().find(|result| matches(result)) {
                    return Some(result.clone());
                }
            }
        }
        if let Some(result) = s
            .discover
            .search_results
            .iter()
            .find(|result| matches(result))
        {
            return Some(result.clone());
        }
        s.discover
            .requests
            .iter()
            .find(|row| {
                row.tmdb_id == subject.1 && kind_of(&row.media_type) == Some(subject.0.as_str())
            })
            .map(|row| SeerrSearchResult {
                id: row.tmdb_id,
                media_type: row.media_type.clone(),
                title: row.title.clone(),
                year: row.year.clone(),
                overview: None,
                poster_path: row.poster_path.clone(),
                status: None,
                backdrop_path: None,
                vote_average: None,
                jellyfin_media_id: row.jellyfin_media_id.clone(),
                media_status_code: row.media_status,
                request_status_code: Some(row.request_status),
                is_in_library: row
                    .jellyfin_media_id
                    .as_deref()
                    .is_some_and(|id| !id.trim().is_empty()),
            })
    }

    fn facts_line(meta: &Meta) -> String {
        let mut facts = Vec::new();
        if let Some(year) = &meta.year {
            facts.push(year.clone());
        }
        if let Some(rating) = meta.rating {
            facts.push(format!("TMDB ★ {rating:.1}"));
        }
        if let Some(runtime) = meta.runtime
            && meta.seasons.is_none()
        {
            facts.push(format_runtime_short(f64::from(runtime) * 60.));
        }
        if let Some(seasons) = meta.seasons {
            facts.push(format!(
                "{seasons} season{}",
                if seasons == 1 { "" } else { "s" }
            ));
        }
        facts.join(" · ")
    }

    fn status_label(meta: &Meta) -> Option<&'static str> {
        if meta.partial {
            return Some("Partial");
        }
        if meta.jellyfin_id.is_some() {
            return Some("In Library");
        }
        let downloading = meta.download_progress.is_some() || meta.download_eta.is_some();
        match meta.media_status {
            Some(2) => Some(if downloading {
                "Downloading"
            } else {
                "Pending"
            }),
            Some(3) => Some(if downloading {
                "Downloading"
            } else {
                "Processing"
            }),
            Some(4) => Some("Partial"),
            Some(5) => Some("Available"),
            _ => match meta.request_status {
                Some(1) => Some("Pending"),
                Some(2) => Some("Approved"),
                Some(3) => Some("Declined"),
                Some(4) => Some("Failed"),
                Some(5) => Some("Completed"),
                _ if meta.is_in_library => Some("Available"),
                _ => None,
            },
        }
    }

    fn status_note(meta: &Meta) -> Option<&'static str> {
        let available_without_local = meta.jellyfin_id.is_none()
            && !meta.partial
            && (meta.media_status == Some(5)
                || (meta.media_status.is_none() && meta.is_in_library));
        available_without_local.then_some("Not linked locally")
    }

    fn dossier_download_line(meta: &Meta, p: Paint, base: &str) -> Option<El> {
        if meta.media_status == Some(5)
            || meta.is_in_library
            || matches!(meta.request_status, Some(3..=5))
        {
            return None;
        }
        download_line(
            p,
            format!("{base}:download"),
            meta.download_progress,
            meta.download_eta.as_deref(),
        )
    }

    fn credit_line(p: Paint, key: String, label: &str, names: &[String]) -> El {
        row()
            .key(key)
            .w_full()
            .gap(8.)
            .items_start()
            .child(
                text(label.to_owned())
                    .w(56.)
                    .min_w(56.)
                    .pt(1.)
                    .font(sans(11.5, 450., 15.))
                    .color(p.muted()),
            )
            .child(
                text(names.join(", "))
                    .grow(1.)
                    .min_w(0.)
                    .font(sans(12.5, 470., 18.))
                    .color(p.text().alpha(0.84))
                    .wrap(),
            )
    }

    fn similar_section(
        s: &App,
        p: Paint,
        base: &str,
        subject: &(String, i64),
        items: &[SeerrSearchResult],
    ) -> Option<El> {
        let parent = format!("{}:{}", subject.0, subject.1);
        let mut seen: Vec<(&'static str, i64)> = Vec::new();
        let mut cards = Vec::new();
        for child in items {
            if cards.len() >= 4 {
                break;
            }
            let Some(kind) = kind_of(&child.media_type) else {
                continue;
            };
            if child.id <= 0 || (kind == subject.0.as_str() && child.id == subject.1) {
                continue;
            }
            if seen
                .iter()
                .any(|(known, id)| *known == kind && *id == child.id)
            {
                continue;
            }
            seen.push((kind, child.id));
            if let Some(card) = similar_card(s, p, &parent, child) {
                cards.push(card);
            }
        }
        if cards.is_empty() {
            return None;
        }
        Some(
            col()
                .key(format!("{base}:similar"))
                .w_full()
                .gap(6.)
                .child(
                    p.section_label("similar titles")
                        .key(format!("{base}:similar-label")),
                )
                .child(
                    row()
                        .key(format!("{base}:similar-strip"))
                        .w_full()
                        .gap(10.)
                        .py(8.)
                        .children(cards),
                ),
        )
    }

    fn similar_card(s: &App, p: Paint, parent: &str, child: &SeerrSearchResult) -> Option<El> {
        let kind = kind_of(&child.media_type)?;
        if child.id <= 0 {
            return None;
        }
        let key = format!("disc:similar:{parent}:{kind}:{}", child.id);
        let title = child.title.trim();
        let title = if title.is_empty() { "Untitled" } else { title };
        let label = match child
            .year
            .as_deref()
            .map(str::trim)
            .filter(|year| !year.is_empty())
        {
            Some(year) => format!("{title}, {year}"),
            None => title.to_owned(),
        };
        let poster = valid_path(child.poster_path.as_deref());
        let image = poster
            .as_deref()
            .and_then(|path| s.get_seerr_art(Some(path), "w185"));
        let w = if s.discover_peek_docked() { 68. } else { 104. };
        let h = w * 1.5;
        let mut plate = shadow_carrier(p).w(w).h(h).radius(6.).fill(p.spec.bg_card);
        let art = match image {
            Some(img) => el().w(w).h(h).child(fill_art(img, Align::Center)),
            None => col().w(w).h(h).center().child(
                text(title.chars().take(1).collect::<String>())
                    .font(serif(20., 550., 24.))
                    .color(p.muted())
                    .truncate(),
            ),
        };
        plate = plate
            .child(clipped_content(6., art))
            .child(specular_rim(6., p.hair).inert());
        let media_type = kind.to_owned();
        let tmdb_id = child.id;
        let mut card = col()
            .key(key)
            .w(w)
            .min_w(w)
            .focusable(true)
            .focus_ring(2., 2., p.spec.accent)
            .cursor(Cursor::Pointer)
            .radius(6.)
            .label(label)
            .on_press(move |app: &mut App| {
                app.show_discover_peek_subject(&media_type, tmdb_id);
            })
            .gap(5.)
            .child(plate)
            .child(
                text(title.to_owned())
                    .w_full()
                    .font(sans(11.5, 500., 15.))
                    .color(p.text())
                    .truncate(),
            );
        if let Some(path) = poster {
            card = card.on_visible(move |app: &mut App, visible, _| {
                if visible {
                    app.request_seerr_art(Some(path.as_str()), "w185");
                }
            });
        }
        Some(card)
    }

    fn still_band(
        s: &App,
        p: Paint,
        base: &str,
        backdrop: Option<&str>,
        poster: Option<&str>,
    ) -> Option<El> {
        if backdrop.is_none() && poster.is_none() {
            return None;
        }
        let tint = backdrop
            .and_then(|path| s.seerr_ambient_tint(Some(path), "w780"))
            .or_else(|| poster.and_then(|path| s.seerr_ambient_tint(Some(path), "w342")))
            .unwrap_or(p.spec.bg_panel.alpha(0.));
        let mut glow = ambient_glow_layer(tint, p.dark()).key(format!("{base}:glow"));
        if p.reduced_motion {
            glow = glow.motion(Spring::NONE);
        }
        let request_backdrop = backdrop.map(str::to_owned);
        let request_poster = poster.map(str::to_owned);
        let h = if s.win_h < 620. {
            62.
        } else if s.discover_peek_docked() {
            194.
        } else {
            120.
        };
        let mut band = el()
            .key(format!("{base}:band"))
            .w_full()
            .h(h)
            .clip_rounded(0.);
        if request_backdrop.is_some() || request_poster.is_some() {
            band = band.on_visible(move |app: &mut App, visible, _| {
                if !visible {
                    return;
                }
                if let Some(path) = &request_backdrop {
                    app.request_seerr_art(Some(path.as_str()), "w780");
                }
                if let Some(path) = &request_poster {
                    app.request_seerr_art(Some(path.as_str()), "w342");
                }
            });
        }
        if let Some(image) = s.get_seerr_art(backdrop, "w780") {
            let feathered = el()
                .absolute(0., 0.)
                .w_full()
                .h_full()
                .mask_linear(PI, PEEK_MASK)
                .child(fill_art(image, Align::Center))
                .child(glow);
            return Some(band.child(feathered));
        }
        let Some(path) = poster else {
            return Some(band.child(glow));
        };
        let image = s.get_seerr_art(Some(path), "w342");
        let ph = (h - 8.).min(132.);
        let pw = ph * 2. / 3.;
        let mut plate = shadow_carrier(p)
            .w(pw)
            .h(ph)
            .radius(8.)
            .fill(p.spec.bg_card);
        let art = match image {
            Some(img) => el().w(pw).h(ph).child(fill_art(img, Align::Center)),
            None => el().w(pw).h(ph),
        };
        plate = plate
            .child(clipped_content(8., art))
            .child(specular_rim(8., p.hair).inert());
        let feathered = el()
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .mask_linear(PI, PEEK_MASK)
            .child(glow);
        Some(
            band.child(feathered).child(
                row()
                    .absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .justify_center()
                    .center_y()
                    .child(plate),
            ),
        )
    }

    fn fill_art(img: &Image, vertical: Align) -> El {
        crate::views::cover_art(img, false, vertical)
    }

    fn base_key(subject: &(String, i64)) -> String {
        format!(
            "disc:peek:{}:{}",
            kind_of(&subject.0).unwrap_or("unknown"),
            subject.1
        )
    }

    fn detail_matches(detail: &SeerrDetail, subject: &(String, i64)) -> bool {
        detail.id == subject.1 && kind_of(&detail.media_type) == Some(subject.0.as_str())
    }

    fn kind_of(media_type: &str) -> Option<&'static str> {
        match media_type.trim().to_ascii_lowercase().as_str() {
            "movie" => Some("movie"),
            "tv" => Some("tv"),
            _ => None,
        }
    }

    fn valid_path(raw: Option<&str>) -> Option<String> {
        raw.filter(|path| crate::client::tmdb_filename(path).is_some())
            .map(str::to_owned)
    }

    fn clean_list(items: &[String]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for item in items {
            let name = item.trim();
            if !name.is_empty() && !out.iter().any(|known| known.eq_ignore_ascii_case(name)) {
                out.push(name.to_owned());
            }
        }
        out
    }
}

// Requests

mod requests {
    use super::*;
    use crate::state::{DISCOVER_REQUESTS_SCROLL, RequestFilter, discover_request_key};
    use rune::{Align, Cursor, ScrollSpec, SurfaceFit};
    use rune_ui::{ConfirmButton, ConfirmState, EmptyState, Segmented, icons};
    use runefin_core::models::SeerrRequestItem;

    const FILTERS: [RequestFilter; 4] = [
        RequestFilter::All,
        RequestFilter::Active,
        RequestFilter::Available,
        RequestFilter::Mine,
    ];
    const DOCK_W: f32 = 356.;
    const INSET_X: f32 = 28.;
    const STATUS_W: f32 = 136.;
    const CONTROLS_W: f32 = 152.;
    const ROW_GAP: f32 = 12.;
    const WIDE_MIN: f32 = 640.;

    fn age_label(raw: &str) -> Option<String> {
        let at = chrono::DateTime::parse_from_rfc3339(raw.trim()).ok()?;
        let secs = chrono::Utc::now()
            .signed_duration_since(at.with_timezone(&chrono::Utc))
            .num_seconds()
            .max(0);
        Some(match secs {
            0..60 => format!("{secs}s ago"),
            60..3600 => format!("{}m ago", secs / 60),
            3600..86_400 => format!("{}h ago", secs / 3600),
            _ => format!("{}d ago", secs / 86_400),
        })
    }

    fn seasons_label(seasons: &[i32]) -> Option<String> {
        let mut numbers: Vec<i32> = seasons.iter().copied().filter(|n| *n > 0).collect();
        numbers.sort_unstable();
        numbers.dedup();
        if numbers.is_empty() {
            return None;
        }
        let mut parts = Vec::new();
        let mut i = 0;
        while i < numbers.len() {
            let start = numbers[i];
            let mut end = start;
            let mut j = i + 1;
            while j < numbers.len() && numbers[j] == end + 1 {
                end = numbers[j];
                j += 1;
            }
            if j - i >= 3 {
                parts.push(format!("S{start}–S{end}"));
            } else {
                for n in &numbers[i..j] {
                    parts.push(format!("S{n}"));
                }
            }
            i = j;
        }
        Some(parts.join(", "))
    }

    fn meta_line(item: &SeerrRequestItem) -> Option<String> {
        let kind = match item.media_type.trim().to_ascii_lowercase().as_str() {
            "movie" => "Movie",
            "tv" => "TV",
            _ => "",
        };
        let mut parts = Vec::new();
        if let Some(year) = item
            .year
            .as_deref()
            .map(str::trim)
            .filter(|y| !y.is_empty())
        {
            parts.push(year.to_owned());
        }
        if !kind.is_empty() {
            parts.push(kind.to_owned());
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    fn request_status_label(code: i32) -> &'static str {
        match code {
            1 => "Pending approval",
            2 => "Approved",
            3 => "Declined",
            4 => "Failed",
            5 => "Completed",
            _ => "Unknown",
        }
    }

    fn media_status_label(code: i32) -> Option<&'static str> {
        match code {
            1 => Some("Unknown"),
            2 => Some("Pending"),
            3 => Some("Processing"),
            4 => Some("Partial"),
            5 => Some("Available"),
            _ => None,
        }
    }

    fn error_copy(reason: &str) -> String {
        let lower = reason.to_ascii_lowercase();
        let why = if lower.contains("not configured") {
            "Seerr is not configured."
        } else if lower.contains("unlink") || lower.contains("not linked") || lower.contains("link")
        {
            "Your Jellyfin account is not linked to Seerr."
        } else {
            "Seerr could not be reached."
        };
        format!("Could not load requests. {why}")
    }

    fn summary(s: &App) -> Option<String> {
        let d = &s.discover;
        let known = !d.requests.is_empty()
            || (d.requests_gen > 0 && !d.requests_loading && d.requests_error.is_none());
        if !known {
            return None;
        }
        Some(format!(
            "{} loaded · {} active",
            d.requests.len(),
            s.discover_active_count()
        ))
    }

    fn controls(s: &App, p: Paint) -> El {
        let labels = FILTERS.map(RequestFilter::label);
        let selected = FILTERS.iter().position(|f| *f == s.discover.request_filter);
        let mut bar = row()
            .key("req-controls")
            .w_full()
            .px(INSET_X)
            .py(8.)
            .gap(10.)
            .center_y()
            .flex_wrap()
            .child(
                Segmented::new("req-filter", &labels, selected)
                    .fit()
                    .segment_disabled(
                        3,
                        s.discover
                            .status
                            .as_ref()
                            .and_then(|st| st.seerr_user_id)
                            .is_none(),
                    )
                    .segment_help(3, "Requests from your linked Seerr account")
                    .on_pick(|app: &mut App, i, _| {
                        let filter = match i {
                            0 => RequestFilter::All,
                            1 => RequestFilter::Active,
                            2 => RequestFilter::Available,
                            _ => RequestFilter::Mine,
                        };
                        app.set_request_filter(filter);
                    })
                    .build(p),
            )
            .child(spacer());
        if let Some(summary) = summary(s) {
            bar = bar.child(
                text(summary)
                    .key("req-summary")
                    .font(num(12., 500., 16.))
                    .color(p.muted()),
            );
        }
        bar
    }

    fn poster(s: &App, item: &SeerrRequestItem, p: Paint) -> El {
        let mut frame = el()
            .key(discover_request_key(item.id, "poster"))
            .w(48.)
            .min_w(48.)
            .h(72.)
            .radius(6.)
            .fill(p.spec.bg_card);
        if let Some(img) = s.get_seerr_art(item.poster_path.as_deref(), "w185") {
            frame = frame.child(
                el().absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .clip_rounded(6.)
                    .child(
                        el().absolute(0., 0.)
                            .w_full()
                            .h_full()
                            .pixels_fit(img.pixels(), SurfaceFit::Fill)
                            .surface_anchor(Align::Center, Align::Start),
                    ),
            );
        } else {
            let raw = item.poster_path.clone();
            frame = frame
                .border(1., p.spec.border)
                .on_visible(move |app: &mut App, visible, _| {
                    if visible {
                        app.request_seerr_art(raw.as_deref(), "w185");
                    }
                });
        }
        frame
    }

    fn status_badges(item: &SeerrRequestItem, p: Paint, wide: bool) -> El {
        let mut column = col()
            .key(discover_request_key(item.id, "statuscol"))
            .gap(4.);
        column = if wide {
            column.w(STATUS_W).items_end()
        } else {
            column.items_start()
        };
        if item.request_status == 5 && item.media_status == Some(5) {
            return column.child(super::badge(
                p,
                discover_request_key(item.id, "media"),
                "Available",
            ));
        }
        column = column.child(super::badge(
            p,
            discover_request_key(item.id, "status"),
            request_status_label(item.request_status),
        ));
        if let Some(code) = item.media_status
            && let Some(label) = media_status_label(code)
        {
            column = column.child(super::badge(
                p,
                discover_request_key(item.id, "media"),
                label,
            ));
        }
        column
    }

    fn progress_line(item: &SeerrRequestItem, p: Paint) -> Option<El> {
        let active = matches!(item.request_status, 1 | 2) && item.media_status != Some(5);
        if !active {
            return None;
        }
        download_line(
            p,
            discover_request_key(item.id, "progress"),
            item.download_progress,
            eta_label(item.download_eta.as_deref()).as_deref(),
        )
    }

    fn copy_block(item: &SeerrRequestItem, p: Paint) -> El {
        let mut block = col()
            .key(discover_request_key(item.id, "copy"))
            .grow(1.)
            .min_w(0.)
            .gap(4.)
            .child(
                text(item.title.clone())
                    .font(serif(18., 550., 23.))
                    .color(p.text())
                    .wrap(),
            );
        if let Some(meta) = meta_line(item) {
            let mut facts = row().w_full().gap(8.).center_y().flex_wrap().child(
                text(meta)
                    .font(sans(12., 450., 16.))
                    .color(p.muted())
                    .wrap(),
            );
            if item.media_type.trim().eq_ignore_ascii_case("tv")
                && let Some(seasons) = seasons_label(&item.seasons)
            {
                facts = facts.child(
                    row().px(6.).radius(4.).fill(p.spec.ink.alpha(0.08)).child(
                        text(seasons)
                            .font(num(12., 650., 17.))
                            .color(p.text())
                            .wrap(),
                    ),
                );
            }
            block = block.child(facts);
        }
        let name = item
            .requested_by
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty());
        let age = item.created_at.as_deref().and_then(age_label);
        if name.is_some() || age.is_some() {
            let mut chips = row()
                .key(discover_request_key(item.id, "requester"))
                .w_full()
                .gap(6.)
                .flex_wrap()
                .center_y();
            if let Some(name) = name {
                chips = chips.child(
                    row()
                        .key(discover_request_key(item.id, "requester-chip"))
                        .max_w_full()
                        .py(2.)
                        .px(8.)
                        .radius(5.)
                        .fill(p.spec.ink.alpha(if p.dark() { 0.08 } else { 0.06 }))
                        .child(
                            text(name.to_owned())
                                .font(sans(11.5, 500., 15.))
                                .color(p.muted())
                                .wrap_anywhere()
                                .min_w(0.),
                        ),
                );
            }
            if let Some(age) = age {
                let label = if name.is_some() {
                    format!("· {age}")
                } else {
                    age
                };
                chips = chips.child(text(label).font(num(11.5, 500., 16.)).color(p.muted()));
            }
            block = block.child(chips);
        }
        if let Some(progress) = progress_line(item, p) {
            block = block.child(progress);
        }
        block
    }

    fn local_action(
        s: &App,
        p: Paint,
        item: &SeerrRequestItem,
        idx: usize,
        selected: bool,
    ) -> Option<El> {
        let local = item
            .jellyfin_media_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())?;
        let library_id = local.to_owned();
        let local = local.to_owned();
        let id = item.id;
        let movie = item.media_type.trim().eq_ignore_ascii_case("movie");
        let (label, part) = if movie {
            ("Play", "play")
        } else {
            ("Open", "open")
        };
        let active = selected
            && s.discover.focus == DiscoverFocus::Requests
            && s.discover.request_action_btn == 1;
        let button = ghost_action(discover_request_key(item.id, part), label, None, p)
            .focusable(true)
            .on_press(move |app: &mut App, tx: &mut Tx| {
                if !app
                    .discover_filtered_requests()
                    .get(idx)
                    .is_some_and(|row| {
                        row.id == id && row.jellyfin_media_id.as_deref() == Some(local.as_str())
                    })
                {
                    return;
                }
                app.discover.focus = DiscoverFocus::Requests;
                app.discover.request_selected = idx;
                app.discover.request_action_btn = 1;
                let _ = app.activate_discover(true, tx);
            });
        let target = crate::views::action_focus(button, p, active, "req-action-focus");
        if !movie {
            return Some(row().w(CONTROLS_W).center_y().child(target));
        }
        let open = ghost_action(discover_request_key(id, "open"), "Open", None, p)
            .focusable(true)
            .on_press(move |app: &mut App| {
                if app.discover.requests.iter().any(|r| {
                    r.id == id && r.jellyfin_media_id.as_deref() == Some(library_id.as_str())
                }) {
                    app.navigate(crate::state::Route::Detail(library_id.clone()));
                }
            });
        Some(
            row()
                .w(CONTROLS_W)
                .gap(4.)
                .center_y()
                .child(open)
                .child(target),
        )
    }

    fn cancel_action(s: &App, p: Paint, item: &SeerrRequestItem) -> Option<El> {
        let removable =
            item.can_remove && matches!(item.request_status, 1 | 2) && item.media_status != Some(5);
        if !removable {
            return None;
        }
        let id = item.id;
        let confirm = s
            .discover
            .cancel_confirm
            .get(&id)
            .copied()
            .unwrap_or(ConfirmState::default());
        let blocked = s.discover.requests_error.is_some()
            || s.discover.status_error.is_some()
            || s.discover.requests_loading
            || s.discover.cancelling.contains(&id)
            || !s.discover.status.as_ref().is_some_and(|st| {
                st.active && st.seerr_user_id.is_some() && st.seerr_user_id == item.requested_by_id
            });
        Some(
            ConfirmButton::new(
                discover_request_key(id, "cancel"),
                "Cancel",
                confirm,
                move |app: &mut App| app.discover.cancel_confirm.entry(id).or_default(),
            )
            .confirm_label("Cancel request?")
            .danger_at_rest(true)
            .disabled(blocked)
            .on_confirm(move |app: &mut App, _tx: &mut Tx| app.cancel_seerr_request(id))
            .build(p),
        )
    }

    fn controls_wrap(id: i64, wide: bool, actions: Vec<El>) -> El {
        let key = discover_request_key(id, "controls");
        if wide {
            col()
                .key(key)
                .w(CONTROLS_W)
                .gap(6.)
                .items_start()
                .children(actions)
        } else {
            row().key(key).gap(6.).center_y().children(actions)
        }
    }

    fn entry(
        s: &App,
        p: Paint,
        item: &SeerrRequestItem,
        idx: usize,
        selected: bool,
        wide: bool,
    ) -> El {
        let select = move |app: &mut App| {
            app.discover.focus = DiscoverFocus::Requests;
            if app.discover.request_selected != idx {
                app.disarm_discover_confirms();
                app.discover.request_selected = idx;
            } else {
                app.discover.request_action_btn = 0;
            }
        };
        let fill = if selected {
            p.spec.accent.alpha(if p.dark() { 0.09 } else { 0.18 })
        } else {
            Color::TRANSPARENT
        };
        let hover = if selected {
            p.spec.accent.alpha(if p.dark() { 0.13 } else { 0.22 })
        } else {
            p.spec.ink.alpha(0.055)
        };
        let border = if selected && s.discover.focus == DiscoverFocus::Requests {
            p.spec.accent.alpha(if p.dark() { 0.5 } else { 0.85 })
        } else {
            Color::TRANSPARENT
        };
        let mut actions = Vec::new();
        if let Some(button) = local_action(s, p, item, idx, selected) {
            actions.push(button);
        }
        if let Some(button) = cancel_action(s, p, item) {
            actions.push(button);
        }
        let status = status_badges(item, p, wide);
        let controls = controls_wrap(item.id, wide, actions);
        let key = discover_request_key(item.id, "row");
        if wide {
            row()
                .key(key)
                .w_full()
                .min_h(94.)
                .py(11.)
                .px(10.)
                .gap(ROW_GAP)
                .center_y()
                .radius(6.)
                .fill(fill)
                .hover_fill(hover)
                .border(1., border)
                .cursor(Cursor::Pointer)
                .on_press(select)
                .child(poster(s, item, p))
                .child(copy_block(item, p))
                .child(status)
                .child(controls)
        } else {
            col()
                .key(key)
                .w_full()
                .min_h(94.)
                .py(11.)
                .px(10.)
                .gap(10.)
                .radius(6.)
                .fill(fill)
                .hover_fill(hover)
                .border(1., border)
                .cursor(Cursor::Pointer)
                .on_press(select)
                .child(
                    row()
                        .w_full()
                        .gap(ROW_GAP)
                        .items_start()
                        .child(poster(s, item, p))
                        .child(copy_block(item, p)),
                )
                .child(
                    row()
                        .w_full()
                        .gap(8.)
                        .flex_wrap()
                        .center_y()
                        .child(status)
                        .child(spacer())
                        .child(controls),
                )
        }
    }

    fn loading(p: Paint) -> El {
        col()
            .key("req-loading")
            .w_full()
            .grow(1.)
            .min_h(0.)
            .center()
            .child(
                text("Loading requests…")
                    .font(sans(13., 450., 18.))
                    .color(p.muted()),
            )
    }

    fn empty_state(s: &App, p: Paint, no_requests: bool) -> El {
        let d = &s.discover;
        let mine_unlinked = d.request_filter == RequestFilter::Mine
            && d.status.as_ref().and_then(|st| st.seerr_user_id).is_none();
        let state = if mine_unlinked {
            EmptyState::new(
                "req-empty",
                &icons::INBOX,
                "Mine needs a linked Seerr account",
            )
            .description(
                "Ownership cannot be determined until your Jellyfin account is linked to Seerr.",
            )
            .action(
                ghost_action("req-clear-filter", "Clear filter", None, p)
                    .focusable(true)
                    .on_press(|app: &mut App| app.set_request_filter(RequestFilter::All)),
            )
            .build(p)
        } else if no_requests || d.request_filter == RequestFilter::All {
            EmptyState::new("req-empty", &icons::INBOX, "No requests yet")
                .description("Request a film or show from Discover and follow it here.")
                .action(
                    ghost_action("req-browse-discover", "Browse Discover", None, p)
                        .focusable(true)
                        .on_press(|app: &mut App| app.set_discover_tab(DiscoverTab::Discover)),
                )
                .build(p)
        } else {
            EmptyState::new("req-empty", &icons::INBOX, "No matching requests")
                .description("No matches in loaded requests.")
                .action(
                    ghost_action("req-clear-filter", "Clear filter", None, p)
                        .focusable(true)
                        .on_press(|app: &mut App| app.set_request_filter(RequestFilter::All)),
                )
                .build(p)
        };
        col()
            .key("req-empty-area")
            .w_full()
            .grow(1.)
            .min_h(0.)
            .center()
            .child(state)
    }

    pub(super) fn body(s: &App, p: Paint) -> El {
        let d = &s.discover;
        let docked = d.focus == DiscoverFocus::Peek && s.discover_peek_docked();
        let inner =
            (crate::views::sheet_width(s, p) - if docked { DOCK_W } else { 0. } - INSET_X * 2.)
                .max(0.);
        let wide = inner >= WIDE_MIN;
        let mut body = col()
            .key("req-body")
            .w_full()
            .h_full()
            .min_h(0.)
            .child(controls(s, p))
            .child(divider_keyed(&p, "req-controls-divider"));
        let area =
            if d.requests.is_empty() {
                if d.requests_loading {
                    loading(p)
                } else if let Some(reason) = d.requests_error.as_deref() {
                    col()
                        .key("req-error-area")
                        .w_full()
                        .grow(1.)
                        .min_h(0.)
                        .px(INSET_X)
                        .pt(16.)
                        .child(super::error_banner(
                            p,
                            "req-error",
                            &error_copy(reason),
                            super::refresh,
                        ))
                } else if d.requests_gen == 0 {
                    loading(p)
                } else {
                    empty_state(s, p, true)
                }
            } else {
                let rows = s.discover_filtered_requests();
                let mut area = col().key("req-loaded").w_full().grow(1.).min_h(0.);
                if d.requests_error.is_some() {
                    area = area.child(col().w_full().px(INSET_X).pt(16.).child(
                        super::error_banner(
                            p,
                            "req-stale",
                            "Could not refresh requests",
                            super::refresh,
                        ),
                    ));
                }
                if rows.is_empty() {
                    area = area.child(empty_state(s, p, false));
                } else {
                    let selected = d.request_selected.min(rows.len() - 1);
                    let mut list = col().w_full().px(INSET_X).py(16.).gap(4.);
                    for (idx, item) in rows.iter().enumerate() {
                        list = list.child(entry(s, p, item, idx, idx == selected, wide));
                    }
                    area = area.child(
                        col()
                            .key(DISCOVER_REQUESTS_SCROLL)
                            .w_full()
                            .grow(1.)
                            .min_h(0.)
                            .scroll(ScrollSpec::default())
                            .child(list),
                    );
                }
                area
            };
        body = body.child(area);
        body
    }

    #[cfg(test)]
    mod tests {
        use super::super::tests::{rect, render};
        use super::*;
        use crate::client::{DaemonBridge, DaemonReq};
        use crate::state::Route;
        use rune::Runtime;
        use runefin_core::models::SeerrStatus;
        use std::sync::mpsc::{self, Receiver};

        fn status() -> SeerrStatus {
            SeerrStatus {
                configured: true,
                active: true,
                seerr_user_id: Some(7),
                ..Default::default()
            }
        }

        fn app_with(rows: Vec<SeerrRequestItem>) -> App {
            let mut app = App::new();
            app.route = Route::Discover;
            app.discover.tab = DiscoverTab::Requests;
            app.discover.focus = DiscoverFocus::Requests;
            app.discover.status = Some(status());
            app.discover.requests = rows;
            app.discover.requests_gen = 3;
            app.discover.requests_loading = false;
            app.discover.requests_error = None;
            app.discover.status_error = None;
            app
        }

        fn request(
            id: i64,
            kind: &str,
            request_status: i32,
            media_status: Option<i32>,
            owner: Option<i64>,
        ) -> SeerrRequestItem {
            SeerrRequestItem {
                id,
                media_type: kind.into(),
                tmdb_id: 100 + id,
                title: format!("Request {id}"),
                request_status,
                media_status,
                requested_by: Some("tetraslam".into()),
                requested_by_id: owner,
                can_remove: true,
                ..Default::default()
            }
        }

        fn has(rt: &Runtime<App>, key: &str) -> bool {
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some(key) && !e.exiting)
        }

        fn text_of(rt: &Runtime<App>, key: &str) -> Option<String> {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
                .and_then(|e| e.text.or(e.label).or(e.accessible_name))
        }

        fn bridge(rt: &mut Runtime<App>) -> Receiver<DaemonReq> {
            let (tx, sent) = mpsc::channel();
            rt.state.bridge = Some(DaemonBridge {
                tx,
                rx: mpsc::channel().1,
                base_url: String::new(),
            });
            sent
        }

        fn settle(rt: &mut Runtime<App>) {
            for _ in 0..8 {
                rt.frame(1. / 60.);
            }
        }

        fn redraw(rt: &mut Runtime<App>) {
            rt.update(|_, _| {});
            settle(rt);
        }

        #[test]
        fn available_film_opens_the_verified_library_id() {
            let mut film = request(42, "movie", 5, Some(5), Some(7));
            film.jellyfin_media_id = Some("verified-film".into());
            let mut show = request(43, "tv", 2, Some(4), Some(7));
            show.jellyfin_media_id = Some("verified-show".into());
            let mut rt = render(app_with(vec![film, show]), 900., 700.);
            assert!(!has(&rt, "req:42:status"));
            assert!(has(&rt, "req:42:media"));
            assert!(has(&rt, "req:43:status") && has(&rt, "req:43:media"));
            let open_x = |id| super::super::tests::rect(&rt, &format!("req:{id}:open"))[0];
            assert_eq!(open_x(42), open_x(43));
            assert!(has(&rt, "req:42:play"));
            assert!(!has(&rt, "req:42:cancel"));
            rt.click("req:42:open");
            settle(&mut rt);
            assert_eq!(rt.state.route, Route::Detail("verified-film".into()));
        }

        #[test]
        fn mine_is_unavailable_without_a_linked_account() {
            let mut app = app_with(vec![request(1, "movie", 1, Some(2), Some(7))]);
            app.discover.status.as_mut().unwrap().seerr_user_id = None;
            let mut rt = render(app, 900., 700.);
            rt.click("req-filter-3");
            settle(&mut rt);
            assert_eq!(rt.state.discover.request_filter, RequestFilter::All);
            assert!(has(&rt, "req:1:row"));
        }

        #[test]
        fn requests_filter_and_two_press_cancel() {
            let mut rows = vec![
                request(1, "movie", 2, Some(3), Some(7)),
                request(2, "movie", 1, Some(2), Some(7)),
                request(3, "tv", 5, Some(5), Some(8)),
                request(4, "tv", 3, Some(5), Some(7)),
            ];
            rows[0].download_progress = Some(40.0);
            rows[1].download_progress = Some(0.0);
            rows[2].download_progress = Some(99.0);
            rows[2].seasons = vec![1, 2];
            rows[2].jellyfin_media_id = Some("jf-3".into());
            rows[2].can_remove = false;
            rows[3].download_progress = Some(50.0);
            rows[3].seasons = vec![1, 3, 4];
            rows[3].can_remove = false;

            let mut rt = render(app_with(rows), 900., 700.);
            for id in 1..=4 {
                let key = format!("req:{id}:row");
                assert!(has(&rt, &key), "row {id} mounted");
            }
            assert!(
                has(&rt, "req:1:progress"),
                "reported progress draws a meter"
            );
            assert!(
                has(&rt, "req:2:progress"),
                "zero progress is still reported"
            );
            assert!(!has(&rt, "req:3:progress"), "terminal rows keep no meter");
            assert!(!has(&rt, "req:4:progress"));
            assert!(
                has(&rt, "req:1:cancel"),
                "approved removable row can cancel"
            );
            assert!(has(&rt, "req:2:cancel"), "pending removable row can cancel");
            assert!(!has(&rt, "req:4:cancel"), "declined row offers no cancel");
            assert!(has(&rt, "req:3:open"), "verified local show opens");
            assert!(!has(&rt, "req:3:cancel"));
            assert!(has(&rt, "req-filter-0"));
            assert!(has(&rt, "req-summary"));

            rt.click("req-filter-2");
            settle(&mut rt);
            assert_eq!(rt.state.discover.request_filter, RequestFilter::Available);
            assert!(has(&rt, "req:3:row"));
            assert!(has(&rt, "req:4:row"));
            assert!(!has(&rt, "req:1:row"));
            assert!(!has(&rt, "req:2:row"));

            rt.click("req-filter-3");
            settle(&mut rt);
            assert_eq!(rt.state.discover.request_filter, RequestFilter::Mine);
            assert!(has(&rt, "req:1:row"));
            assert!(has(&rt, "req:2:row"));
            assert!(has(&rt, "req:4:row"));
            assert!(
                !has(&rt, "req:3:row"),
                "another owner's request is not mine"
            );

            rt.click("req-filter-0");
            settle(&mut rt);
            assert_eq!(rt.state.discover.request_filter, RequestFilter::All);
            assert!(has(&rt, "req:1:row"));
            assert!(has(&rt, "req:2:row"));

            let sent = bridge(&mut rt);
            let cancel = discover_request_key(1, "cancel");
            rt.click(&cancel);
            settle(&mut rt);
            assert!(
                rt.state
                    .discover
                    .cancel_confirm
                    .get(&1)
                    .is_some_and(|st| st.is_armed()),
                "first press only arms"
            );
            assert!(
                sent.try_iter()
                    .all(|req| !matches!(req, DaemonReq::SeerrCancelRequest { .. })),
                "first press sends nothing"
            );

            rt.click(&cancel);
            settle(&mut rt);
            let cancelled: Vec<i64> = sent
                .try_iter()
                .filter_map(|req| match req {
                    DaemonReq::SeerrCancelRequest { request_id } => Some(request_id),
                    _ => None,
                })
                .collect();
            assert_eq!(cancelled, vec![1], "second press sends one delete");
            assert!(rt.state.discover.cancelling.contains(&1));
            assert!(!rt.state.discover.cancel_confirm.contains_key(&1));
            assert!(has(&rt, "req:1:row"), "row stays until the server confirms");
        }

        #[test]
        fn requests_render_download_eta_alongside_progress() {
            let mut rows = vec![
                request(1, "movie", 2, Some(3), Some(7)),
                request(2, "movie", 2, Some(3), Some(7)),
                request(3, "movie", 2, Some(3), Some(7)),
                request(4, "movie", 5, Some(5), Some(7)),
                request(5, "movie", 2, Some(3), Some(7)),
            ];
            rows[0].download_progress = Some(42.0);
            rows[0].download_eta = Some("6m left".into());
            rows[1].download_progress = Some(42.0);
            rows[2].download_eta = Some("6m left".into());
            rows[3].download_progress = Some(88.0);
            rows[3].download_eta = Some("1m left".into());
            rows[4].download_progress = Some(10.0);
            rows[4].download_eta = Some("   ".into());
            let rt = render(app_with(rows), 900., 700.);
            assert_eq!(
                text_of(&rt, "req:1:progress-label").as_deref(),
                Some("42% · 6m left")
            );
            assert!(has(&rt, "req:1:progress"));
            assert_eq!(text_of(&rt, "req:2:progress-label").as_deref(), Some("42%"));
            assert_eq!(
                text_of(&rt, "req:3:progress-label").as_deref(),
                Some("6m left")
            );
            assert!(has(&rt, "req:3:progress"));
            assert!(!has(&rt, "req:4:progress"));
            assert!(!has(&rt, "req:4:progress-label"));
            assert_eq!(text_of(&rt, "req:5:progress-label").as_deref(), Some("10%"));
        }

        #[test]
        fn requests_error_retry_and_stale_refresh() {
            let mut app = app_with(vec![]);
            app.discover.requests_error = Some("Seerr is not configured".into());
            app.discover.requests_gen = 4;
            let mut rt = render(app, 900., 700.);
            assert!(has(&rt, "req-error"));
            assert!(has(&rt, "req-error-retry"));
            assert!(
                !has(&rt, "req-empty"),
                "a failed read never claims emptiness"
            );
            assert!(!has(&rt, "req-loading"));
            assert!(!has(&rt, "req-summary"), "unknown counts are not zero");

            let sent = bridge(&mut rt);
            rt.click("req-error-retry");
            settle(&mut rt);
            assert!(rt.state.discover.requests_loading);
            assert!(
                rt.state.discover.requests_error.is_some(),
                "stale error stays until a current success"
            );
            assert!(
                sent.try_iter()
                    .any(|req| matches!(req, DaemonReq::FetchSeerrRequests { .. })),
                "Retry refetches requests"
            );
            assert!(
                has(&rt, "req-loading"),
                "retry waits without an error claim"
            );
            assert!(!has(&rt, "req-error"));

            rt.state.discover.requests_loading = false;
            rt.state.discover.requests_error = None;
            rt.state.discover.requests_gen = 5;
            redraw(&mut rt);
            assert!(has(&rt, "req-empty"));
            assert!(has(&rt, "req-browse-discover"));
            assert!(!has(&rt, "req-loading"));
            assert!(!has(&rt, "req-error"));
            let [_, empty_y, _, _] = rect(&rt, "req-empty");
            let [_, bar_y, _, bar_h] = rect(&rt, "req-controls");
            assert!(
                empty_y >= bar_y + bar_h,
                "empty state sits below the controls"
            );

            let mut stale = app_with(vec![request(9, "movie", 2, Some(3), Some(7))]);
            stale.discover.requests_error = Some("runefind is not running".into());
            let stale_rt = render(stale, 900., 700.);
            assert!(has(&stale_rt, "req-stale"));
            assert!(has(&stale_rt, "req-stale-retry"));
            assert!(has(&stale_rt, "req:9:row"), "stale rows stay visible");
            assert!(has(&stale_rt, "req:9:cancel"));
            assert!(
                stale_rt.elements().iter().any(|e| {
                    e.key.as_deref() == Some("req:9:cancel") && !e.exiting && e.disabled
                }),
                "stale refresh suspends destructive controls"
            );
            assert!(!has(&stale_rt, "req-empty"));
        }
    }
}

// Headless layout
#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Route, discover_shelf_viewport};
    use runefin_core::{SeerrDetail, SeerrDiscoverPayload, SeerrSearchResult, SeerrStatus};

    pub(super) fn render(mut app: App, w: f32, h: f32) -> rune::Runtime<App> {
        app.route = Route::Discover;
        (app.win_w, app.win_h) = (w, h);
        let mut rt = rune::Runtime::new(app, crate::view, (w, h), rune::Env::new(true, 1.));
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut rune::Runtime<App>) {
        for _ in 0..80 {
            rt.frame(1. / 60.);
        }
        assert!(rt.duplicate_keys().is_empty(), "{:?}", rt.duplicate_keys());
    }

    pub(super) fn rect(rt: &rune::Runtime<App>, key: &str) -> [f32; 4] {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
            .rect
    }

    fn movie(id: i64) -> SeerrSearchResult {
        SeerrSearchResult {
            id,
            media_type: "movie".into(),
            title: format!("Archive print {id}"),
            year: Some("1975".into()),
            media_status_code: Some(3),
            ..Default::default()
        }
    }

    #[test]
    fn shelf_returns_to_the_print_gutter() {
        let mut app = App::new();
        app.discover.payload = Some(SeerrDiscoverPayload {
            status: SeerrStatus {
                configured: true,
                active: true,
                seerr_user_id: Some(1),
                version: Some("3.4.1".into()),
                ..Default::default()
            },
            trending: (1..=12).map(movie).collect(),
            movies: vec![movie(1)],
            tv: vec![SeerrSearchResult {
                media_type: "tv".into(),
                ..movie(1)
            }],
            upcoming_movies: vec![movie(1)],
            ..Default::default()
        });
        let mut rt = render(app, 1440., 900.);
        let viewport = discover_shelf_viewport("trending");
        let gutter = |rt: &rune::Runtime<App>| {
            rect(rt, "disc:trending:movie:1:card")[0] - rect(rt, &viewport)[0]
        };
        assert_eq!(gutter(&rt), 28.);
        rt.update(|s, tx| {
            s.discover.col = 1;
            tx.scroll_to_with(viewport.clone(), 180., 0., rune::tok::motion::SNAPPY);
        });
        settle(&mut rt);
        assert!(gutter(&rt) < 0.);
        rt.update(|s, tx| {
            assert!(s.move_discover(-1, 0, tx));
        });
        settle(&mut rt);
        assert_eq!(gutter(&rt), 28.);
    }

    #[test]
    fn filters_retarget_the_first_visible_shelf() {
        let mut app = App::new();
        app.dark = false;
        app.discover.payload = Some(SeerrDiscoverPayload {
            trending: vec![movie(1)],
            tv: vec![
                SeerrSearchResult {
                    media_type: "tv".into(),
                    is_in_library: true,
                    ..movie(3)
                },
                SeerrSearchResult {
                    media_type: "tv".into(),
                    ..movie(4)
                },
            ],
            ..Default::default()
        });
        let mut rt = render(app, 760., 520.);
        rt.click("disc-kind-2");
        settle(&mut rt);
        assert_eq!(rt.state.discover.kind, DiscoverKind::Shows);
        assert_eq!(rt.state.discover.shelf, 2);
        rt.click("disc-missing");
        settle(&mut rt);
        assert_eq!(rt.state.discover_selected_shelf_item().unwrap().id, 4);
        let [x, y, w, h] = rect(&rt, "disc:tv:tv:4:card");
        let [bx, by, bw, bh] = rect(&rt, "disc-body");
        assert!(
            x >= bx && x + w <= bx + bw && y >= by && y + h <= by + bh + 1.,
            "{x} {y} {w} {h} in {bx} {by} {bw} {bh}"
        );
    }

    #[test]
    fn search_reveals_selected_caption_above_the_fade() {
        for (w, h) in [(760., 520.), (900., 700.), (1440., 900.)] {
            let mut app = App::new();
            app.discover.search.edit = rune::TextEdit::new("archive");
            app.discover.search_query_sent = "archive".into();
            app.discover.search_local = vec![runefin_core::models::MediaItem {
                id: "local".into(),
                item_type: "Movie".into(),
                name: "First print".into(),
                ..Default::default()
            }];
            app.discover.grid_selected = 1;
            app.discover.search_results = (1..=10).map(movie).collect();
            let rt = render(app, w, h);
            let [left, top, _, height] = rect(&rt, "disc-scroll");
            let [x, y, _, card_h] = rect(&rt, "disc:results:movie:1:card");
            assert_eq!(x - left, 28.);
            assert!(
                y + card_h <= top + height - 18.,
                "{w}: card {y} + {card_h}, viewport {top} + {height}"
            );
        }
    }

    #[test]
    fn search_and_peek_share_one_hot_ring() {
        for (w, h) in [(1440., 900.), (900., 700.), (760., 520.)] {
            let mut app = App::new();
            app.discover.search.edit = rune::TextEdit::new("archive");
            app.discover.search_query_sent = "archive".into();
            app.discover.search_results = (1..=10).map(movie).collect();
            let mut rt = render(app, w, h);
            let hot = |rt: &rune::Runtime<App>| {
                rt.elements()
                    .iter()
                    .filter_map(|e| e.key.as_deref())
                    .filter(|k| k.ends_with(":hot") || *k == "disc-peek-hot")
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            };
            assert_eq!(hot(&rt), ["disc:results:movie:1:card:hot"]);
            rt.update(|s, _| {
                let d = &mut s.discover;
                d.peek_subject = Some(("movie".into(), 1));
                d.peek_open = true;
                d.focus = DiscoverFocus::Peek;
                d.peek_detail = Some(SeerrDetail {
                    id: 1,
                    media_type: "movie".into(),
                    title: "Archive print 1".into(),
                    backdrop_path: Some("/still.jpg".into()),
                    cast: vec!["First actor".into(), "Second actor".into()],
                    directors: vec!["Director name".into()],
                    genres: vec!["Drama".into(), "History".into()],
                    overview: Some("A screening in the archive. ".repeat(20)),
                    jellyfin_media_id: Some("local".into()),
                    similar: (2..=8).map(movie).collect(),
                    ..Default::default()
                });
            });
            settle(&mut rt);
            assert_eq!(hot(&rt), ["disc-peek-hot"]);
            let [x, y, width, height] = rect(&rt, "disc-dossier");
            let [left, top, bw, bh] = rect(&rt, "disc-body");
            assert!(
                x >= left && y >= top && x + width <= left + bw + 1. && y + height <= top + bh + 1.
            );
            let [ax, ay, aw, ah] = rect(&rt, "disc-peek-hot");
            let [_, cy, _, ch] = rect(&rt, "disc:peek:movie:1:credits");
            let [_, sy, sw, sh] = rect(&rt, "disc:peek:movie:1:scroll");
            assert!(
                cy + ch <= sy + sh,
                "{w}: credits {cy}+{ch}, scroll {sy}+{sh}"
            );
            assert_eq!(sw, rect(&rt, "disc:peek:movie:1:band")[2]);
            assert!(sw >= if w < 1040. { 600. } else { 340. });
            assert_eq!(
                rt.elements()
                    .iter()
                    .filter(|e| e
                        .key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("disc:similar:")))
                    .count(),
                4
            );
            assert!(
                aw > 0.
                    && ah > 0.
                    && ax >= x
                    && ay >= y
                    && ax + aw <= x + width
                    && ay + ah <= y + height
            );
            if w >= 1040. {
                assert_eq!(width, 356.);
                rect(&rt, "disc:results:movie:1:card:locator");
                let [gx, _, gw, _] = rect(&rt, "disc-scroll");
                assert!(gx + gw <= x + 1.);
            } else {
                assert!(
                    !rt.elements()
                        .iter()
                        .any(|e| e.key.as_deref() == Some("disc-scroll"))
                );
            }
        }
    }

    #[test]
    fn tab_switch_dismisses_inspection_and_preserves_the_query() {
        let mut app = App::new();
        let d = &mut app.discover;
        d.search.edit = rune::TextEdit::new("archive");
        d.search_query_sent = "archive".into();
        d.search_results = vec![movie(2)];
        d.peek_open = true;
        d.peek_subject = Some(("movie".into(), 2));
        d.peek_trail.push(("movie".into(), 1));
        d.focus = DiscoverFocus::Peek;
        let mut rt = render(app, 900., 700.);
        rt.click("tab-requests");
        settle(&mut rt);
        assert_eq!(rt.state.discover.tab, DiscoverTab::Requests);
        assert!(rt.state.discover.peek_trail.is_empty());
        assert!(!rt.state.discover.peek_open);
        rt.click("tab-discover");
        settle(&mut rt);
        assert_eq!(rt.state.discover.focus, DiscoverFocus::Grid);
        assert_eq!(rt.state.discover.search.query(), "archive");
        rect(&rt, "disc:results:movie:2:card:hot");
    }

    #[test]
    fn similar_back_does_not_clear_search() {
        for w in [900., 1440.] {
            let mut app = App::new();
            let d = &mut app.discover;
            d.search.edit = rune::TextEdit::new("archive");
            d.search_query_sent = "archive".into();
            d.search_results = vec![movie(1)];
            d.peek_open = true;
            d.peek_subject = Some(("movie".into(), 1));
            d.focus = DiscoverFocus::Peek;
            d.peek_detail = Some(SeerrDetail {
                id: 1,
                media_type: "movie".into(),
                title: "First".into(),
                similar: vec![movie(1), movie(2), movie(2)],
                ..Default::default()
            });
            let mut rt = render(app, w, 700.);
            rt.click("disc:similar:movie:1:movie:2");
            settle(&mut rt);
            assert_eq!(rt.state.discover.peek_trail.len(), 1);
            rt.click("disc:peek:movie:2:back");
            settle(&mut rt);
            assert_eq!(rt.state.discover.peek_subject, Some(("movie".into(), 1)));
            assert!(rt.state.discover.peek_trail.is_empty());
            assert_eq!(rt.state.discover.search.query(), "archive");
        }
    }

    #[test]
    fn remote_retry_preserves_the_local_archive() {
        let mut app = App::new();
        app.discover.search.edit = rune::TextEdit::new("print");
        app.discover.search_query_sent = "print".into();
        app.discover.search_local = vec![runefin_core::MediaItem {
            id: "local".into(),
            item_type: "Movie".into(),
            name: "Print".into(),
            ..Default::default()
        }];
        app.discover.search_error = Some("Seerr is unavailable".into());
        let mut rt = render(app, 900., 700.);
        rect(&rt, "disc:local:local:card");
        rt.click("disc-refresh");
        settle(&mut rt);
        assert!(rt.state.discover.search_loading);
        assert_eq!(rt.state.discover.search_gen, 1);
        rect(&rt, "disc:local:local:card");
    }

    #[test]
    fn peek_dossier_renders_download_eta_alongside_progress() {
        for (w, h) in [(900., 700.), (1440., 900.)] {
            for (progress, eta, expected) in [
                (Some(42.0), Some("6m left"), "42% · 6m left"),
                (Some(42.0), None, "42%"),
                (None, Some("6m left"), "6m left"),
            ] {
                let mut app = App::new();
                app.discover.peek_open = true;
                app.discover.peek_subject = Some(("movie".into(), 101));
                app.discover.focus = DiscoverFocus::Peek;
                app.discover.requests = vec![runefin_core::SeerrRequestItem {
                    id: 7,
                    media_type: "movie".into(),
                    tmdb_id: 101,
                    title: "Archive print 101".into(),
                    request_status: 2,
                    media_status: Some(3),
                    download_progress: progress,
                    download_eta: eta.map(str::to_owned),
                    ..Default::default()
                }];
                app.discover.peek_detail = Some(SeerrDetail {
                    id: 101,
                    media_type: "movie".into(),
                    title: "Archive print 101".into(),
                    media_status: Some(3),
                    download_progress: progress,
                    ..Default::default()
                });
                let rt = render(app, w, h);
                let label = rt
                    .elements()
                    .into_iter()
                    .find(|e| {
                        e.key.as_deref() == Some("disc:peek:movie:101:download-label") && !e.exiting
                    })
                    .unwrap_or_else(|| {
                        panic!("missing dossier download label at {w}x{h} for {expected}")
                    });
                assert_eq!(
                    label.text.as_deref(),
                    Some(expected),
                    "dossier download copy at {w}x{h}"
                );
            }
        }
    }

    #[test]
    fn status_ink_keeps_contrast_on_both_stocks() {
        let luma = |rgb: u32| {
            let linear = |shift: u32| {
                let s = ((rgb >> shift) & 255) as f64 / 255.;
                if s <= 0.04045 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
        };
        for dark in [false, true] {
            for label in ["In Library", "Processing", "Pending", "Failed"] {
                let (ink, stock) = badge_colors(dark, label);
                let (a, b) = (luma(ink), luma(stock));
                assert!((a.max(b) + 0.05) / (a.min(b) + 0.05) >= 5.2, "{label}");
            }
        }
    }
}
