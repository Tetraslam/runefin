use rune::{El, ScrollSpec, Tx, col, el, row, spacer, text};
use rune_ui::{Button, ButtonSize, EmptyState, Paint, SearchBar, Segmented, icons};

use runefin_core::models::MediaItem;

use super::{backdrop, card_at_width, catalog_register, credits, facts, secondary};
use crate::client::DaemonReq;
use crate::state::{App, Route};
use crate::theme::{clean_display_title, ghost_action, num, primary_cta, sans, serif};

pub fn view_library(s: &App, p: Paint, library_id: &str) -> El {
    let lib = s
        .home
        .as_ref()
        .and_then(|h| h.libraries.iter().find(|l| l.id == library_id));
    let title = lib.map(|l| l.name.as_str()).unwrap_or("Library");
    let is_youtube = lib.is_some_and(|l| l.is_youtube);
    let items = s
        .library_items
        .get(library_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let sort_idx = match s.library_sort.as_str() {
        "recent" => 1,
        "year" => 2,
        "runtime" => 3,
        _ => 0,
    };

    let lid_sort = library_id.to_string();
    let lid_unw = library_id.to_string();
    let lid_search = library_id.to_string();

    let show_peek = s.peek_open && s.win_w >= 1040.;
    let toolbar = row()
        .wrap()
        .w_full()
        .px(28.0)
        .py(14.0)
        .gap(12.0)
        .center_y()
        .child(
            text(title.to_ascii_lowercase())
                .font(serif(24., 600., 30.))
                .color(p.text()),
        )
        .child(
            text(format!("{}", items.len()))
                .font(num(12., 500., 16.))
                .color(p.faint()),
        )
        .child(spacer())
        .child(
            SearchBar::new("lib-filter", &s.search_bar, |app: &mut App| {
                &mut app.search_bar
            })
            .shortcut_hint("/")
            .width(180.)
            .placeholder(format!("filter {}…", title.to_ascii_lowercase()))
            .on_change(move |app: &mut App, val: &str| {
                app.lib_selected = 0;
                app.send(DaemonReq::FetchLibrary {
                    library_id: lid_search.clone(),
                    unwatched: app.library_unwatched,
                    sort: app.library_sort.clone(),
                    filter: val.to_string(),
                });
            })
            .build(p),
        )
        .child(
            Segmented::new(
                "lib-sort",
                &["Title", "Recent", "Year", "Runtime"],
                Some(sort_idx),
            )
            .fit()
            .on_pick(move |app: &mut App, idx, _| {
                app.library_sort = ["title", "recent", "year", "runtime"][idx.min(3)].into();
                app.lib_selected = 0;
                app.send(DaemonReq::FetchLibrary {
                    library_id: lid_sort.clone(),
                    unwatched: app.library_unwatched,
                    sort: app.library_sort.clone(),
                    filter: app.search_bar.query().to_string(),
                });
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
                .on_press(move |app: &mut App| {
                    app.library_unwatched = !app.library_unwatched;
                    app.lib_selected = 0;
                    app.send(DaemonReq::FetchLibrary {
                        library_id: lid_unw.clone(),
                        unwatched: app.library_unwatched,
                        sort: app.library_sort.clone(),
                        filter: app.search_bar.query().to_string(),
                    });
                }),
        )
        .child(
            ghost_action("lib-peek", "Peek", Some("V"), p)
                .fill(p.spec.accent.alpha(if show_peek { 0.17 } else { 0. }))
                .on_press(|app: &mut App, tx: &mut Tx| {
                    app.peek_open = !app.peek_open;
                    if app.peek_open {
                        app.sync_peek_for_selected_library_item();
                    }
                    if let Some(id) = app.selected_item_id() {
                        tx.scroll_into_view_in("lib-scroll", format!("lib-card-{id}"));
                    }
                }),
        );
    let grid = col()
        .key("lib-scroll")
        .grow(1.)
        .min_w(0.)
        .h_full()
        .scroll(ScrollSpec::default())
        .px(24.)
        .py(20.)
        .child(poster_grid(s, p, items, "lib", is_youtube));
    let mut body = row().w_full().grow(1.).min_h(0.).child(grid);
    if show_peek && let Some(item) = items.get(s.lib_selected) {
        body = body
            .child(el().w(p.hair).h_full().fill(p.spec.border))
            .child(peek(s, p, item));
    }
    col()
        .w_full()
        .h_full()
        .child(toolbar)
        .child(p.divider())
        .child(body)
}

fn peek(s: &App, p: Paint, selected: &MediaItem) -> El {
    let detail = s.peek_detail.as_ref().filter(|d| d.item.id == selected.id);
    let item = detail.map(|d| &d.item).unwrap_or(selected);
    let id = item.id.clone();
    let q = id.clone();
    let dl = id.clone();
    let open = id.clone();
    let mut info = col()
        .w_full()
        .px(20.)
        .gap(14.)
        .child(
            text(clean_display_title(&item.name))
                .font(serif(22., 600., 27.))
                .color(p.text())
                .wrap()
                .max_lines(3),
        )
        .child(
            row()
                .gap(8.)
                .child(
                    primary_cta("peek-play", "Play", Some("Space"), p)
                        .on_press(move |app: &mut App| app.play_item(id.clone(), None)),
                )
                .child(
                    secondary("peek-open", "Open Detail", Some("Enter"), p)
                        .on_press(move |app: &mut App| app.navigate(Route::Detail(open.clone()))),
                ),
        )
        .child(
            row()
                .gap(6.)
                .child(
                    ghost_action("peek-queue", "Queue", Some("Q"), p)
                        .on_press(move |app: &mut App| app.send(DaemonReq::QueueAdd(q.clone()))),
                )
                .child(
                    ghost_action("peek-download", "Download", Some("D"), p).on_press(
                        move |app: &mut App| app.send(DaemonReq::DownloadAdd(dl.clone())),
                    ),
                ),
        );
    let fields = facts(item, false);
    if !fields.is_empty() {
        info = info.child(catalog_register(p, &fields));
    }
    if let Some(master) = item.video_badge() {
        info = info.child(
            text(master)
                .font(num(12., 550., 17.))
                .color(p.text())
                .wrap(),
        );
    }
    if let Some(decision) = detail.and_then(|d| d.track_decision.as_ref()) {
        info = info.child(
            col()
                .w_full()
                .gap(4.)
                .child(p.section_label("track brain"))
                .child(
                    text(decision.reason.clone())
                        .font(sans(12., 450., 17.))
                        .color(p.muted())
                        .wrap(),
                ),
        );
    }
    if let Some(overview) = &item.overview {
        info = info.child(
            text(overview.clone())
                .font(sans(13., 420., 20.))
                .color(p.text().alpha(0.82))
                .wrap()
                .max_lines(4),
        );
    }
    if let Some(chips) = credits(p, item, true) {
        info = info.child(chips);
    }
    col()
        .key(format!("peek-{}", item.id))
        .w(356.)
        .min_w(356.)
        .h_full()
        .scroll(ScrollSpec::default())
        .pb(24.)
        .child(backdrop(s, p, item, 356. * 9. / 16., true))
        .child(info)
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
                .on_press(|app: &mut App| {
                    let prev = app.prev_route.clone();
                    app.navigate(prev);
                })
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
            col()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .px(28.0)
                .py(20.0)
                .child(poster_grid(s, p, items, kind, false)),
        )
}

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

    let cols = s.compute_lib_cols(wide);
    let sidebar = if s.sidebar.open && !p.layout.compact_nav {
        s.sidebar.width
    } else {
        0.
    };
    let peek = if prefix == "lib" && s.peek_open && s.win_w >= 1040. {
        356.
    } else {
        0.
    };
    let width = ((s.win_w - sidebar - peek - 88. - 12. * (cols - 1) as f32) / cols as f32)
        .floor()
        .clamp(80., if wide { 340. } else { 214. });
    let mut grid = col().w_full().gap(22.).pb(36.);
    for (r_idx, chunk) in items.chunks(cols).enumerate() {
        let mut r = row().w_full().gap(12.);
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
