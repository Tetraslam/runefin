use rune::{El, ScrollSpec, Tx, col, row, spacer, text};
use rune_ui::{Button, ButtonSize, EmptyState, Paint, SearchBar, Segmented, icons};

use runefin_core::models::MediaItem;

use crate::client::DaemonReq;
use crate::state::App;
use crate::views::media_card;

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

    let toolbar = row()
        .w_full()
        .px(28.0)
        .py(14.0)
        .gap(12.0)
        .center_y()
        .child(
            text(title.to_ascii_lowercase())
                .font(p.headline())
                .color(p.text()),
        )
        .child(
            text(format!("{}", items.len()))
                .font(p.tabular(p.meta()))
                .color(p.faint()),
        )
        .child(spacer())
        .child(
            SearchBar::new("lib-filter", &s.search_bar, |app: &mut App| {
                &mut app.search_bar
            })
            .placeholder(format!("filter {}…", title.to_ascii_lowercase()))
            .on_change(move |app: &mut App, val: &str| {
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
            Button::new(if s.library_unwatched {
                "Unwatched: On"
            } else {
                "Unwatched"
            })
            .key("lib-unwatched")
            .size(ButtonSize::Small)
            .on_press(move |app: &mut App| {
                app.library_unwatched = !app.library_unwatched;
                app.send(DaemonReq::FetchLibrary {
                    library_id: lid_unw.clone(),
                    unwatched: app.library_unwatched,
                    sort: app.library_sort.clone(),
                    filter: app.search_bar.query().to_string(),
                });
            })
            .build(p),
        );

    let grid = poster_grid(s, p, items, "lib", is_youtube);

    col()
        .w_full()
        .h_full()
        .child(toolbar)
        .child(p.divider())
        .child(
            col()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .px(28.0)
                .py(20.0)
                .child(grid),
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
                .child(text(name.to_string()).font(p.headline()).color(p.text())),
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

    let cols = if wide { 4 } else { 6 };
    let mut grid = col().w_full().gap(22.0).pb(36.0);
    for (r_idx, chunk) in items.chunks(cols).enumerate() {
        let mut r = row().w_full().gap(16.0);
        for item in chunk {
            r = r.child(media_card(s, p, item, prefix, wide));
        }
        grid = grid.child(r.key(format!("{prefix}-row-{r_idx}")));
    }
    grid
}
