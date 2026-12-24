mod client;
mod commands;
mod overlays;
mod state;
mod theme;
mod views;

use rune::{AppSpec, Cx, El, Key, KeyEvent, Tx, Waker, col, row, text};
use rune_ui::{
    AppShell, ChordBar, ChordHint, CommandPalette, NavItem, Paint, ToastOverlay, fonts, icons,
    nav_group, surface,
};

use runefin_player::PlayerCmd;

use state::{AdminTab, App, Dialog, Route};

fn setup(app: &mut App, waker: Waker) {
    app.setup(waker);
}

fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let bare = !ev.mods.shift && !ev.mods.alt;

    // Ctrl+K / Cmd+K toggles Command Palette from anywhere.
    if ev.is_command('k') && bare {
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
    if (ev.is_command('b') || ev.is_command('\\')) && bare && s.route != Route::Player {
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

    // Escape closes active search bar (and blurs so single-key shortcuts recover) or exits fullscreen player to PiP.
    if ev.key == Key::Escape {
        if s.search_bar.is_active() {
            s.search_bar.clear_and_close(tx);
            tx.blur();
            return true;
        }
        if tx.focused().is_some() {
            tx.blur();
            return true;
        }
        if s.route == Route::Player {
            let prev = s.prev_route.clone();
            s.navigate(prev);
            return true;
        }
        return false;
    }

    // Respect focused text inputs (library search bar, SyncPlay room fields, etc.).
    let typing =
        s.search_bar.is_active() || (matches!(s.route, Route::SyncPlay) && tx.focused().is_some());
    if typing {
        return false;
    }

    let plain = !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt;

    // Player shortcuts when in cinema view or while video is playing (including corner PiP).
    if plain && (s.route == Route::Player || s.playback.active) {
        match &ev.key {
            Key::Text(c) if c == " " => {
                s.touch_hud();
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::TogglePause);
                }
                return true;
            }
            Key::Left => {
                s.touch_hud();
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::SeekRelative(-10.0));
                }
                return true;
            }
            Key::Right => {
                s.touch_hud();
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::SeekRelative(10.0));
                }
                return true;
            }
            Key::Text(c) if c.eq_ignore_ascii_case("a") => {
                s.touch_hud();
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::SubSeek(-1));
                }
                return true;
            }
            Key::Text(c) if c.eq_ignore_ascii_case("s") && s.route == Route::Player => {
                s.skip_active_segment(tx);
                return true;
            }
            Key::Text(c) if c == "," && s.route == Route::Player => {
                s.touch_hud();
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::FrameBackStep);
                }
                return true;
            }
            Key::Text(c) if c == "." && s.route == Route::Player => {
                s.touch_hud();
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::FrameStep);
                }
                return true;
            }
            Key::Text(c) if c == "[" && s.route == Route::Player => {
                s.playback.clip_mark_in = Some(s.playback.position_secs);
                s.touch_hud();
                s.toast("clip in-point marked ([)", None, tx);
                return true;
            }
            Key::Text(c) if c == "]" && s.route == Route::Player => {
                s.playback.clip_mark_out = Some(s.playback.position_secs);
                s.touch_hud();
                s.trigger_clip_export(true, tx);
                return true;
            }
            Key::Text(c) if c.eq_ignore_ascii_case("z") && s.route == Route::Player => {
                let next = s.playback.sub_delay_secs - 0.1;
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::SetSubDelay(next));
                }
                if let Some(ref id) = s.playback.item_id {
                    s.send(client::DaemonReq::SaveSubDelay {
                        item_id: id.clone(),
                        delay_secs: next,
                    });
                }
                s.toast(format!("subtitle delay {next:+.1}s"), None, tx);
                return true;
            }
            Key::Text(c) if c.eq_ignore_ascii_case("x") && s.route == Route::Player => {
                let next = s.playback.sub_delay_secs + 0.1;
                if let Some(ref pl) = s.player {
                    pl.send(PlayerCmd::SetSubDelay(next));
                }
                if let Some(ref id) = s.playback.item_id {
                    s.send(client::DaemonReq::SaveSubDelay {
                        item_id: id.clone(),
                        delay_secs: next,
                    });
                }
                s.toast(format!("subtitle delay {next:+.1}s"), None, tx);
                return true;
            }
            Key::Text(c) if c.eq_ignore_ascii_case("p") && s.playback.active => {
                if s.route == Route::Player {
                    let prev = s.prev_route.clone();
                    s.navigate(prev);
                } else {
                    s.navigate(Route::Player);
                }
                return true;
            }
            _ => {}
        }
    }

    // Global single-key shortcuts.
    if plain && let Key::Text(c) = &ev.key {
        match c.as_str() {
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
                s.send(client::DaemonReq::SaveConfig(s.config.clone()));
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
        }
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
    let status = if s.home.as_ref().is_some_and(|h| h.offline_mode) {
        "offline archive"
    } else {
        "tetrapod · direct"
    };
    col()
        .key("brand-head")
        .w_full()
        .px(p.m.sidebar_px)
        .py(8.0)
        .gap(2.0)
        .child(text("runefin").font(p.display()).color(p.text()))
        .child(text(status).font(p.meta()).color(p.spec.accent))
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

fn view(s: &App, cx: &mut Cx<App>) -> El {
    cx.keyboard_focus_only();
    let p = theme::paint_for(cx, s.theme, s.dark, s.density);
    let mut layer = Vec::new();

    let window = if s.route == Route::Player {
        views::player::view_fullscreen(s, p)
    } else {
        let body = match &s.route {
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
        layer.push(row().key("pip-layer").absolute(936.0, 560.0).child(pip));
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
        .placeholder("Jump to a movie, show, library, admin action, or theme…")
        .focus_return("nav-cmd")
        .mount(p, &mut layer);
    }

    ToastOverlay::new(&s.toasts, |app: &mut App| &mut app.toasts).mount(p, cx, &mut layer);

    rune_kit::root(window, layer)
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
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("Runefin", (1280.0, 800.0), App::new, view)
    });
}
