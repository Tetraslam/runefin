use crate::state::{App, DiscoverTab};
use rune::{El, col, text};
use rune_ui::{Paint, SearchBar};

pub fn view(s: &App, p: Paint) -> El {
    let body = col().padding(24.).gap(12.);
    match s.discover.tab {
        DiscoverTab::Discover => body.child(
            SearchBar::new("disc-search", &s.discover.search, |app: &mut App| {
                &mut app.discover.search
            })
            .shortcut_hint("/")
            .placeholder("Search movies and shows…")
            .build(p),
        ),
        DiscoverTab::Requests => body.child(text("Requests").color(p.text())),
    }
}
