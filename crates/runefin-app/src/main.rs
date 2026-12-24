mod client;
mod commands;
mod overlays;
mod state;
mod theme;
mod views;

use rune::{AppSpec, Cx, El, Key, KeyEvent, Tx, Waker, col, el, row, spacer, text};
use rune_ui::{
    AppShell, ChordBar, ChordHint, CommandPalette, NavItem, Paint, ToastOverlay, fonts, icons,
    nav_group, surface,
};

use runefin_player::PlayerCmd;

use crate::client::DaemonReq;
use state::{AdminTab, App, Dialog, PlayerPopover, Route};
use theme::{hint_pair, sans};

fn setup(app: &mut App, waker: Waker) {
    app.setup(waker);
}

fn is_primary_key(ev: &KeyEvent, target: char) -> bool {
    ev.is_command(target)
        || ((ev.mods.ctrl || ev.mods.cmd)
            && matches!(&ev.key, Key::Text(c) if c.len() == 1 && c.eq_ignore_ascii_case(&target.to_string())))
}

fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let bare = !ev.mods.shift && !ev.mods.alt;

    // Ctrl+K / Cmd+K toggles Command Palette from anywhere.
    if is_primary_key(ev, 'k') && bare {
        if s.dialog.is_none() {
            s.palette.toggle();
            if !s.palette.is_open() {
                tx.blur();
            }
            tx.instant();
        }
        return true;
    }

    // Let open Command Palette or Modal handle its own keys (Escape, typing, arrows, Enter).
    if s.palette.is_open() || s.dialog.is_some() {
        return false;
    }

    // Ctrl+B / Ctrl+\ toggles sidebar.
    if (is_primary_key(ev, 'b') || is_primary_key(ev, '\\')) && bare && s.route != Route::Player {
        s.sidebar.toggle();
        return true;
    }

    // Two-key `g` navigation chords.
    if s.chord.active {
        if ev.key == Key::Escape {
            s.chord.cancel();
            return true;
        }
        if let Some(ch) = s.chord.consume(ev) {
            match ch.to_ascii_lowercase() {
                'h' => s.navigate(Route::Home),
                'm' => {
                    if let Some(id) = find_library_id(s, "movies") {
                        s.navigate(Route::Library(id));
                    }
                }
                's' => {
                    if let Some(id) = find_library_id(s, "shows") {
                        s.navigate(Route::Library(id));
                    }
                }
                'y' => {
                    if let Some(id) = find_library_id(s, "youtube") {
                        s.navigate(Route::Library(id));
                    }
                }
                'q' => s.navigate(Route::Queue),
                'd' => s.navigate(Route::Downloads),
                'p' => s.navigate(Route::SyncPlay),
                'a' => s.navigate(Route::Admin(AdminTab::DailyOps)),
                ',' => s.navigate(Route::Settings),
                _ => {}
            }
            return true;
        }
    }

    // Layered Escape: inline player popover -> search bar -> focus blur -> Detail/Collection back -> Player to PiP.
    if ev.key == Key::Escape {
        if s.player_popover != PlayerPopover::None {
            s.player_popover = PlayerPopover::None;
            return true;
        }
        if s.search_bar.is_active() {
            s.search_bar.clear_and_close(tx);
            tx.blur();
            return true;
        }
        if tx.focused().is_some() {
            tx.blur();
            return true;
        }
        if matches!(
            s.route,
            Route::Detail(_) | Route::Person(_) | Route::Studio(_)
        ) {
            let prev = s.prev_route.clone();
            s.navigate(prev);
            return true;
        }
        if s.route == Route::Player {
            let prev = s.prev_route.clone();
            s.navigate(prev);
            return true;
        }
        return false;
    }

    // Respect focused text inputs.
    let typing =
        s.search_bar.is_active() || (matches!(s.route, Route::SyncPlay) && tx.focused().is_some());
    if typing {
        return false;
    }

    let plain = !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt;

    // ---- Fullscreen Cinema Player Keys ----
    if s.route == Route::Player {
        match &ev.key {
            Key::Text(c) if c == " " && plain => {
                s.touch_hud();
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::TogglePause);
                }
                return true;
            }
            Key::Left => {
                s.touch_hud();
                let delta = if ev.mods.shift { -60.0 } else { -10.0 };
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::SeekRelative(delta));
                }
                return true;
            }
            Key::Right => {
                s.touch_hud();
                let delta = if ev.mods.shift { 60.0 } else { 10.0 };
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::SeekRelative(delta));
                }
                return true;
            }
            Key::Text(c) if c.eq_ignore_ascii_case("a") && plain => {
                s.trigger_line_rewind();
                return true;
            }
            Key::Text(c) if c.eq_ignore_ascii_case("s") && plain => {
                s.skip_active_segment(tx);
                return true;
            }
            Key::Text(c) if c == "," && plain => {
                s.touch_hud();
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::FrameBackStep);
                }
                return true;
            }
            Key::Text(c) if c == "." && plain => {
                s.touch_hud();
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::FrameStep);
                }
                return true;
            }
            Key::Text(c) if c == "[" && plain => {
                s.playback.clip_mark_in = Some(s.playback.position_secs);
                s.touch_hud();
                s.toast("clip in-point marked ([)", None, tx);
                return true;
            }
            Key::Text(c) if c == "]" && plain => {
                s.playback.clip_mark_out = Some(s.playback.position_secs);
                s.touch_hud();
                s.trigger_clip_export(true, tx);
                return true;
            }
            Key::Text(c) if c.eq_ignore_ascii_case("z") && plain => {
                let next = s.playback.sub_delay_secs - 0.1;
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::SetSubDelay(next));
                }
                if let Some(ref id) = s.playback.item_id {
                    s.send(DaemonReq::SaveSubDelay {
                        item_id: id.clone(),
                        delay_secs: next,
                    });
                }
                s.toast(format!("subtitle delay {next:+.1}s"), None, tx);
                return true;
            }
            Key::Text(c) if c.eq_ignore_ascii_case("x") && plain => {
                let next = s.playback.sub_delay_secs + 0.1;
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::SetSubDelay(next));
                }
                if let Some(ref id) = s.playback.item_id {
                    s.send(DaemonReq::SaveSubDelay {
                        item_id: id.clone(),
                        delay_secs: next,
                    });
                }
                s.toast(format!("subtitle delay {next:+.1}s"), None, tx);
                return true;
            }
            Key::Text(c) if c.eq_ignore_ascii_case("u") && plain => {
                s.touch_hud();
                s.player_popover = if s.player_popover == PlayerPopover::Tracks {
                    PlayerPopover::None
                } else {
                    PlayerPopover::Tracks
                };
                return true;
            }
            Key::Text(c) if c.eq_ignore_ascii_case("o") && plain => {
                s.touch_hud();
                s.player_popover = if s.player_popover == PlayerPopover::AudioOutput {
                    PlayerPopover::None
                } else {
                    PlayerPopover::AudioOutput
                };
                return true;
            }
            Key::Text(c) if c.eq_ignore_ascii_case("c") && plain => {
                s.touch_hud();
                s.player_popover = if s.player_popover == PlayerPopover::Chapters {
                    PlayerPopover::None
                } else {
                    PlayerPopover::Chapters
                };
                return true;
            }
            Key::Text(c) if c.eq_ignore_ascii_case("p") && plain => {
                let prev = s.prev_route.clone();
                s.navigate(prev);
                return true;
            }
            _ => {}
        }
    }

    if !plain {
        return false;
    }

    // ---- Spatial Browsing & Global Shortcuts ----
    match &ev.key {
        Key::Down => return s.move_selection(0, 1),
        Key::Up => return s.move_selection(0, -1),
        Key::Right => return s.move_selection(1, 0),
        Key::Left => return s.move_selection(-1, 0),
        Key::Enter => return s.open_selected(),
        Key::Text(c) => match c.as_str() {
            "j" => return s.move_selection(0, 1),
            "k" => return s.move_selection(0, -1),
            "l" => return s.move_selection(1, 0),
            "h" => return s.move_selection(-1, 0),
            " " => {
                if s.playback.active {
                    if let Some(ref pl) = s.player {
                        pl.send(PlayerCmd::TogglePause);
                    }
                    return true;
                }
                return s.play_selected();
            }
            "v" if matches!(s.route, Route::Library(_)) => {
                s.peek_open = !s.peek_open;
                if s.peek_open {
                    s.sync_peek_for_selected_library_item();
                }
                return true;
            }
            "d" => {
                if let Some(id) = s.selected_item_id() {
                    s.send(DaemonReq::DownloadAdd(id));
                    return true;
                }
            }
            "q" => {
                if let Some(id) = s.selected_item_id() {
                    s.send(DaemonReq::QueueAdd(id));
                    return true;
                }
            }
            "p" if s.playback.active => {
                s.navigate(Route::Player);
                return true;
            }
            "g" => {
                s.chord.arm();
                return true;
            }
            "/" => {
                if matches!(s.route, Route::Library(_)) {
                    s.search_bar.open_and_focus("lib-filter-input", tx);
                } else {
                    s.palette.open();
                    tx.instant();
                }
                return true;
            }
            "t" => {
                s.dark = !s.dark;
                s.config.dark_mode = s.dark;
                s.send(DaemonReq::SaveConfig(s.config.clone()));
                tx.instant();
                return true;
            }
            "?" => {
                s.dialog = Some(Dialog::Shortcuts);
                return true;
            }
            "," => {
                s.navigate(Route::Settings);
                return true;
            }
            _ => {}
        },
        _ => {}
    }

    false
}

fn find_library_id(s: &App, name_hint: &str) -> Option<String> {
    s.home.as_ref()?.libraries.iter().find_map(|l| {
        if l.name.eq_ignore_ascii_case(name_hint)
            || l.collection_type.eq_ignore_ascii_case(name_hint)
            || (name_hint == "youtube" && l.is_youtube)
        {
            Some(l.id.clone())
        } else {
            None
        }
    })
}

fn count_trailing(n: usize, p: Paint) -> Option<El> {
    (n > 0).then(|| {
        text(n.to_string())
            .font(p.tabular(p.meta()))
            .color(p.faint())
    })
}

fn nav_items(s: &App, p: Paint) -> Vec<El> {
    let shell = s.theme.shell();
    let mut items = Vec::new();

    items.push(
        NavItem::new("nav-home", &icons::ARCHIVE, "Home")
            .selected(s.route == Route::Home)
            .shell(shell)
            .on_press(|app: &mut App| app.navigate(Route::Home))
            .build(p),
    );

    if let Some(ref home) = s.home
        && !home.libraries.is_empty()
    {
        items.push(nav_group(p, "grp-libraries", "Libraries"));
        for lib in &home.libraries {
            let lid = lib.id.clone();
            let selected = s.route == Route::Library(lid.clone());
            let ic = if lib.is_youtube {
                &icons::MONITOR
            } else {
                &icons::FOLDER
            };
            items.push(
                NavItem::new(format!("nav-lib-{}", lib.id), ic, lib.name.clone())
                    .trailing_opt(count_trailing(lib.item_count.max(0) as usize, p))
                    .selected(selected)
                    .shell(shell)
                    .on_press(move |app: &mut App| app.navigate(Route::Library(lid.clone())))
                    .build(p),
            );
        }
    }

    items.push(nav_group(p, "grp-screening", "Screening"));
    items.push(
        NavItem::new("nav-queue", &icons::INBOX, "Queue")
            .trailing_opt(count_trailing(s.queue.len(), p))
            .selected(s.route == Route::Queue)
            .shell(shell)
            .on_press(|app: &mut App| app.navigate(Route::Queue))
            .build(p),
    );
    items.push(
        NavItem::new("nav-downloads", &icons::DOWNLOAD, "Downloads")
            .trailing_opt(count_trailing(s.downloads.len(), p))
            .selected(s.route == Route::Downloads)
            .shell(shell)
            .on_press(|app: &mut App| app.navigate(Route::Downloads))
            .build(p),
    );
    items.push(
        NavItem::new("nav-syncplay", &icons::GLOBE, "SyncPlay")
            .selected(s.route == Route::SyncPlay)
            .shell(shell)
            .on_press(|app: &mut App| app.navigate(Route::SyncPlay))
            .build(p),
    );

    if s.playback.active {
        items.push(
            NavItem::new("nav-now-playing", &icons::MONITOR, "Now Playing")
                .selected(s.route == Route::Player)
                .shell(shell)
                .on_press(|app: &mut App| app.navigate(Route::Player))
                .build(p),
        );
    }

    items.push(nav_group(p, "grp-server", "Server"));
    items.push(
        NavItem::new("nav-admin", &icons::SHIELD, "Admin")
            .selected(matches!(s.route, Route::Admin(_)))
            .shell(shell)
            .on_press(|app: &mut App| app.navigate(Route::Admin(AdminTab::DailyOps)))
            .build(p),
    );
    items
}

fn sidebar_head(s: &App, p: Paint) -> El {
    let online = !s.home.as_ref().is_some_and(|h| h.offline_mode);
    let dot_color = if online { p.spec.accent } else { p.faint() };
    let status = if online {
        "tetrapod · direct"
    } else {
        "offline archive"
    };
    col()
        .key("brand-head")
        .w_full()
        .px(p.m.sidebar_px)
        .py(8.0)
        .gap(4.0)
        .child(
            text("runefin")
                .font(theme::serif(20.0, 600.0, 24.0))
                .color(p.text()),
        )
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color))
                .child(text(status).font(sans(11.5, 500.0, 14.0)).color(p.muted())),
        )
}

fn sidebar_foot(s: &App, p: Paint) -> El {
    let shell = s.theme.shell();
    col()
        .key("sidebar-foot")
        .w_full()
        .gap(2.0)
        .child(
            NavItem::new("nav-cmd", &icons::SEARCH, "Commands")
                .utility(true)
                .trailing(surface::mini_caps(p, "cmd-cap", &["Ctrl", "K"], 18.0))
                .shell(shell)
                .on_press_tx(|app: &mut App, tx: &mut Tx| {
                    app.palette.open();
                    tx.instant();
                })
                .build(p),
        )
        .child(
            NavItem::new("nav-settings", &icons::SETTINGS, "Settings")
                .utility(true)
                .trailing(surface::mini_caps(p, "set-cap", &[","], 18.0))
                .selected(s.route == Route::Settings)
                .shell(shell)
                .on_press(|app: &mut App| app.navigate(Route::Settings))
                .build(p),
        )
}

/// Quiet `post`-grade footer key hint strip contextual to the active screen.
fn footer_hints(s: &App, p: Paint) -> El {
    let mut r = row()
        .key("footer-hints")
        .w_full()
        .h(32.0)
        .px(20.0)
        .gap(16.0)
        .center_y()
        .fill(p.spec.bg_panel)
        .child(hint_pair("H J K L", "move", p));

    match &s.route {
        Route::Library(_) => {
            r = r
                .child(hint_pair("Enter", "open", p))
                .child(hint_pair("Space", "play", p))
                .child(hint_pair(
                    "V",
                    if s.peek_open { "hide peek" } else { "peek" },
                    p,
                ))
                .child(hint_pair("D", "download", p))
                .child(hint_pair("Q", "queue", p))
                .child(hint_pair("/", "filter", p));
        }
        Route::Detail(_) => {
            r = r
                .child(hint_pair("Enter", "play", p))
                .child(hint_pair("D", "download", p))
                .child(hint_pair("Q", "queue", p))
                .child(hint_pair("Esc", "back", p));
        }
        _ => {
            r = r
                .child(hint_pair("Enter", "open", p))
                .child(hint_pair("Space", "play", p))
                .child(hint_pair("G", "go to", p))
                .child(hint_pair("Ctrl K", "search & commands", p));
        }
    }

    r.child(spacer()).child(hint_pair("?", "all keys", p))
}

fn view(s: &App, cx: &mut Cx<App>) -> El {
    cx.keyboard_focus_only();
    let p = theme::paint_for(cx, s.theme, s.dark, s.density);
    let mut layer = Vec::new();

    let window = if s.route == Route::Player {
        views::player::view_fullscreen(s, p)
    } else {
        let content = match &s.route {
            Route::Home => views::home::view(s, p),
            Route::Library(id) => views::library::view_library(s, p, id),
            Route::Detail(_) => views::detail::view(s, p),
            Route::Person(name) => {
                let items = s.person.as_ref().map(|x| x.items.as_slice()).unwrap_or(&[]);
                views::library::view_collection(s, p, "person", name, items)
            }
            Route::Studio(name) => {
                let items = s.studio.as_ref().map(|x| x.items.as_slice()).unwrap_or(&[]);
                views::library::view_collection(s, p, "studio", name, items)
            }
            Route::Queue => views::queue_downloads::view_queue(s, p),
            Route::Downloads => views::queue_downloads::view_downloads(s, p),
            Route::SyncPlay => views::syncplay::view(s, p),
            Route::Admin(tab) => views::admin::view(s, p, *tab),
            Route::Settings => views::settings::view(s, p),
            Route::Player => views::player::view_fullscreen(s, p),
        };

        let body = col()
            .w_full()
            .h_full()
            .child(el().grow(1.0).min_h(0.0).w_full().child(content))
            .child(p.divider())
            .child(footer_hints(s, p));

        let is_settings = s.route == Route::Settings;
        let shell = AppShell::new("Runefin", body)
            .fill_body(!is_settings)
            .style(s.theme.shell())
            .sidebar_toggle(false)
            .sidebar_top(12.0);
        let shell = if is_settings {
            shell.header(true)
        } else {
            shell.header_idiomatic()
        };

        shell
            .head(sidebar_head(s, p))
            .nav(nav_items(s, p))
            .foot(sidebar_foot(s, p))
            .sidebar(&s.sidebar, |app: &mut App| &mut app.sidebar)
            .build(p)
    };

    if let Some(pip) = views::player::pip_overlay(s, p) {
        let (w, h) = cx.window_size();
        let pip_x = (w - 344.0).max(20.0);
        let pip_y = (h - 246.0).max(20.0);
        layer.push(row().key("pip-layer").absolute(pip_x, pip_y).child(pip));
    }

    if s.chord.active {
        ChordBar::new(
            "g",
            vec![
                ChordHint::new("H", "Home"),
                ChordHint::new("M", "Movies"),
                ChordHint::new("S", "Shows"),
                ChordHint::new("Y", "YouTube"),
                ChordHint::new("Q", "Queue"),
                ChordHint::new("D", "Downloads"),
                ChordHint::new("P", "SyncPlay"),
                ChordHint::new("A", "Admin"),
                ChordHint::new(",", "Settings"),
            ],
        )
        .mount(p, &mut layer);
    }

    overlays::mount(s, p, &mut layer);

    if s.palette.is_open() {
        CommandPalette::new(
            &s.palette,
            commands::items(s),
            |app: &mut App| &mut app.palette,
            commands::run,
        )
        .placeholder("Search movies, shows, directors, Seerr, or run any command…")
        .focus_return("nav-cmd")
        .mount(p, &mut layer);
    }

    ToastOverlay::new(&s.toasts, |app: &mut App| &mut app.toasts).mount(p, cx, &mut layer);

    el().key("runefin-window-root")
        .w_full()
        .h_full()
        .on_layout(|app: &mut App, [_, _, w, h]| {
            app.win_w = w;
            app.win_h = h;
        })
        .child(rune_kit::root(window, layer))
}

fn poll(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
    s.poll(tx)
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn,runefin=info")),
        )
        .init();

    rune::run(AppSpec {
        fonts: fonts::FONTS,
        families: fonts::FAMILIES,
        min_size: Some((760.0, 520.0)),
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("Runefin", (1360.0, 860.0), App::new, view)
    });
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use rune::Mods;

    fn text_key(ch: &str) -> KeyEvent {
        KeyEvent {
            key: Key::Text(ch.into()),
            mods: Mods::default(),
        }
    }

    fn cmd_key(ch: char) -> KeyEvent {
        KeyEvent {
            key: Key::Command(ch),
            mods: Mods {
                ctrl: true,
                cmd: true,
                ..Mods::default()
            },
        }
    }

    #[test]
    fn global_and_chord_and_player_shortcuts_all_dispatch() {
        let mut app = App::new();
        let mut tx = Tx::default();

        // Ctrl+K (`Key::Command('k')`) opens & closes Command Palette
        assert!(on_key(&mut app, &cmd_key('k'), &mut tx));
        assert!(app.palette.is_open());
        assert!(on_key(&mut app, &cmd_key('k'), &mut tx));
        assert!(!app.palette.is_open());

        // `g` then `a` navigates to Admin · Daily Ops
        assert!(on_key(&mut app, &text_key("g"), &mut tx));
        assert!(app.chord.active);
        assert!(on_key(&mut app, &text_key("a"), &mut tx));
        assert!(!app.chord.active);
        assert_eq!(app.route, Route::Admin(AdminTab::DailyOps));

        // `,` navigates to Settings
        assert!(on_key(&mut app, &text_key(","), &mut tx));
        assert_eq!(app.route, Route::Settings);

        // `?` opens Shortcuts modal
        assert!(on_key(&mut app, &text_key("?"), &mut tx));
        assert_eq!(app.dialog, Some(Dialog::Shortcuts));
        app.dialog = None;

        // `t` toggles dark/light
        let was_dark = app.dark;
        assert!(on_key(&mut app, &text_key("t"), &mut tx));
        assert_eq!(app.dark, !was_dark);

        // `v` toggles Peek pane in Library
        app.route = Route::Library("lib-movies".into());
        let was_peek = app.peek_open;
        assert!(on_key(&mut app, &text_key("v"), &mut tx));
        assert_eq!(app.peek_open, !was_peek);

        // Player inline popovers (`u`, `o`, `c`) & Escape dismiss
        app.route = Route::Player;
        assert!(on_key(&mut app, &text_key("u"), &mut tx));
        assert_eq!(app.player_popover, PlayerPopover::Tracks);
        let esc = KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        };
        assert!(on_key(&mut app, &esc, &mut tx));
        assert_eq!(app.player_popover, PlayerPopover::None);
    }
}
