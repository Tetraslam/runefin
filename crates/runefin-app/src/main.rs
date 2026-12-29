pub mod ambient;
mod client;
mod commands;
mod desktop_media;
mod overlays;
mod state;
pub mod theme;
mod views;

use rune::{
    AppSpec, Current, Cx, El, Icon, Key, KeyEvent, Tx, Waker, col, el, icon, row, spacer, text,
};
use rune_ui::{
    AppShell, ChordBar, ChordHint, CommandPalette, NavItem, PANEL_INSET, PANEL_RADIUS, Paint,
    ShellStyle, SurfaceLevel, ToastOverlay, fonts, icons, nav_group, surface,
};

use runefin_core::models::MediaItem;
use runefin_player::PlayerCmd;

use crate::client::DaemonReq;
use state::{AdminTab, App, Dialog, DiscoverFocus, DiscoverTab, PlayerPopover, Route};
use theme::{hint_pair, sans};

fn setup(app: &mut App, waker: Waker) {
    app.setup(waker);
}

fn is_primary_key(ev: &KeyEvent, target: char) -> bool {
    ev.is_command(target)
        || ((ev.mods.ctrl || ev.mods.cmd)
            && matches!(&ev.key, Key::Text(c) if c.len() == 1 && c.eq_ignore_ascii_case(&target.to_string())))
}

const ADMIN_TABS: [AdminTab; 5] = [
    AdminTab::DailyOps,
    AdminTab::Users,
    AdminTab::Tasks,
    AdminTab::KeysPlugins,
    AdminTab::Logs,
];

/// The printable character of a key with caps lock folded away. A held Shift keeps its case, so
/// Shift+J is not J while Shift+/ is still `?`.
fn letter(ev: &KeyEvent) -> Option<char> {
    let Key::Text(t) = &ev.key else { return None };
    let mut chars = t.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(if ev.mods.shift {
        c
    } else {
        c.to_ascii_lowercase()
    })
}

/// Held keys repeat only where repeating is the point. Everything else fires once per press.
fn may_repeat(s: &App, ev: &KeyEvent) -> bool {
    match &ev.key {
        Key::Left | Key::Right | Key::Up | Key::Down => true,
        _ => match letter(ev) {
            Some('h' | 'j' | 'k' | 'l') => true,
            Some(',' | '.' | 'z' | 'x') => s.route == Route::Player,
            _ => false,
        },
    }
}

/// Runs before a focused control sees the key, for keys a focused control must not steal.
fn on_key_preview(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // Ctrl+Enter / Cmd+Enter inside the Seerr request sheet submits from any focused control,
    // ahead of `press_on_return` on the focused profile pill or season row.
    if matches!(s.dialog, Some(Dialog::SeerrRequest { .. })) && overlays::is_seerr_submit_chord(ev)
    {
        if !tx.key_repeat() {
            overlays::submit_seerr_sheet(s, tx);
        }
        return true;
    }
    let plain = !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt;
    if s.palette.is_open() || s.dialog.is_some() || !plain {
        return false;
    }
    // While typing in Discover, Enter or Down commits the query and moves to the results without
    // activating the first card; Escape clears the search instead of leaving the route.
    if tx.text_focused() {
        if s.route == Route::Discover {
            s.chord.cancel();
            match &ev.key {
                Key::Escape => {
                    s.clear_discover_search();
                    s.discover.search.clear_and_close(tx);
                    s.discover.focus = DiscoverFocus::Grid;
                    return true;
                }
                Key::Down => {
                    commit_discover(s, tx);
                    return true;
                }
                Key::Enter if !tx.key_repeat() => {
                    commit_discover(s, tx);
                    return true;
                }
                _ => {}
            }
        }
        return false;
    }
    // Space is always play/pause in the cinema, even with a HUD button focused.
    if s.route == Route::Player && letter(ev) == Some(' ') {
        return on_key(s, ev, tx);
    }
    // Discover Space plays a local target or opens the eligible request sheet, even while
    // something else sits in PiP. A focused control still owns its own Space.
    if s.route == Route::Discover && letter(ev) == Some(' ') && tx.focused().is_none() {
        return on_key(s, ev, tx);
    }
    if s.route == Route::Home
        && s.home_shelf == state::HOME_QUEUE
        && (ev.key == Key::Enter || letter(ev) == Some(' '))
        && tx.focused().is_some_and(|key| key.starts_with("home-q-"))
    {
        return on_key(s, ev, tx);
    }
    // A focused filmography card opens on Enter; Space keeps meaning play.
    if letter(ev) == Some(' ') && focused_card(s, tx).is_some() {
        return on_key(s, ev, tx);
    }
    // A second chord key belongs to the chord, not to sidebar typeahead or a focused control.
    if s.chord.active {
        return on_key(s, ev, tx);
    }
    false
}

/// Commit the Discover query and hand focus to the results.
fn commit_discover(s: &mut App, tx: &mut Tx) {
    s.commit_discover_search();
    s.discover.search.open = false;
    s.discover.focus = DiscoverFocus::Grid;
    tx.blur();
}

/// `/` on Discover: land on the Discover tab, leave Peek, and focus the mounted search field.
fn focus_discover_search(s: &mut App, tx: &mut Tx) -> bool {
    s.set_discover_tab(DiscoverTab::Discover);
    s.discover.peek_open = false;
    s.discover.focus = DiscoverFocus::Grid;
    s.discover.search.open_and_focus("disc-search-input", tx);
    true
}

fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    s.expire_chord();
    let bare = !ev.mods.shift && !ev.mods.alt;
    let plain = !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt;

    if ev.key == Key::Function(11) && plain {
        if !tx.key_repeat() {
            if s.route == Route::Player {
                s.touch_hud();
            }
            tx.toggle_full_screen();
        }
        return true;
    }

    // Ctrl+K / Cmd+K toggles Command Palette from anywhere but a sheet.
    if is_primary_key(ev, 'k') && bare {
        s.chord.cancel();
        if s.dialog.is_none() && !tx.key_repeat() {
            s.palette.toggle();
            tx.instant();
        }
        return true;
    }

    if s.palette.is_open() {
        return false;
    }
    if s.dialog.is_some() {
        // The sheet owns its keys. Subtitle delay still works from the track picker.
        if s.dialog == Some(Dialog::TrackPicker) && plain && !tx.text_focused() {
            match letter(ev) {
                Some('z') => return nudge_sub_delay(s, -0.1, tx),
                Some('x') => return nudge_sub_delay(s, 0.1, tx),
                _ => {}
            }
        }
        return false;
    }

    // Typing: the field keeps every key it understands. Only Escape is ours, to leave the field.
    if tx.text_focused() {
        s.chord.cancel();
        if ev.key == Key::Escape {
            if s.search_bar.is_active() && matches!(s.route, Route::Library(_)) {
                clear_library_filter(s, tx);
            } else if s.route == Route::Discover {
                s.clear_discover_search();
                s.discover.search.clear_and_close(tx);
                s.discover.focus = DiscoverFocus::Grid;
            } else {
                tx.blur();
            }
            return true;
        }
        return false;
    }

    // Ctrl+B / Ctrl+\ toggles sidebar.
    if (is_primary_key(ev, 'b') || is_primary_key(ev, '\\')) && bare && s.route != Route::Player {
        s.chord.cancel();
        if !tx.key_repeat() {
            s.sidebar.toggle();
        }
        return true;
    }

    let back = plain && matches!(ev.key, Key::Escape | Key::Backspace);

    // Two-key `g` navigation chords. An arrow, Tab or Enter drops the chord and acts normally.
    if s.chord.active {
        if back {
            s.chord.cancel();
            return true;
        }
        if tx.key_repeat() {
            return true;
        }
        // `/` cancels the chord and focuses Discover search.
        if s.route == Route::Discover && letter(ev) == Some('/') {
            s.chord.cancel();
            return focus_discover_search(s, tx);
        }
        if let Some(ch) = s.chord.consume(ev) {
            go_to(s, ch.to_ascii_lowercase(), tx);
            return true;
        }
    }

    if back {
        return !tx.key_repeat() && step_back(s, &ev.key, tx);
    }
    if !plain {
        return false;
    }
    if tx.key_repeat() && !may_repeat(s, ev) {
        // Swallow repeats of our own actions; leave keys we never handle alone.
        return matches!(ev.key, Key::Enter | Key::Text(_));
    }
    if s.route == Route::Player {
        return player_key(s, ev, tx);
    }

    match &ev.key {
        Key::Down => return move_cursor(s, 0, 1, tx),
        Key::Up => return move_cursor(s, 0, -1, tx),
        Key::Right => return move_cursor(s, 1, 0, tx),
        Key::Left => return move_cursor(s, -1, 0, tx),
        Key::Enter => return activate(s, tx),
        _ => {}
    }
    match letter(ev) {
        Some('j') => move_cursor(s, 0, 1, tx),
        Some('k') => move_cursor(s, 0, -1, tx),
        Some('l') => move_cursor(s, 1, 0, tx),
        Some('h') => move_cursor(s, -1, 0, tx),
        Some(' ') => play_or_pause(s, tx),
        Some('v') if s.route == Route::Discover => {
            s.toggle_discover_peek();
            true
        }
        Some('v') if matches!(s.route, Route::Library(_)) => {
            s.toggle_peek();
            true
        }
        Some('f') => match target_item(s, Some(tx)) {
            Some(item) => {
                s.toggle_favorite(item.id.clone(), item.is_favorite, tx);
                true
            }
            None => false,
        },
        Some('d') if s.route != Route::Downloads && s.route != Route::Discover => {
            match target_id(s, tx) {
                Some(id) => {
                    s.send(DaemonReq::DownloadAdd(id));
                    true
                }
                None => false,
            }
        }
        Some('q') if s.route != Route::Queue && s.route != Route::Discover => {
            match target_id(s, tx) {
                Some(id) => {
                    s.send(DaemonReq::QueueAdd(id));
                    true
                }
                None => false,
            }
        }
        Some('[') => step_tab(s, -1),
        Some(']') => step_tab(s, 1),
        Some('p') if s.playback.active => {
            s.navigate(Route::Player);
            true
        }
        Some('g') => {
            s.arm_chord(tx);
            true
        }
        Some('/') if s.route == Route::Discover => focus_discover_search(s, tx),
        Some('/') if matches!(s.route, Route::Library(_)) => {
            s.focus_library_filter(tx);
            true
        }
        Some(',') => {
            s.navigate(Route::Settings);
            true
        }
        Some(c) => shared_key(s, c, tx),
        None => false,
    }
}

/// Keys that mean the same thing while browsing and in the cinema.
fn shared_key(s: &mut App, c: char, tx: &mut Tx) -> bool {
    match c {
        '/' => {
            s.palette.open();
            tx.instant();
        }
        '?' => s.dialog = Some(Dialog::Shortcuts),
        't' => {
            s.dark = !s.dark;
            s.config.dark_mode = s.dark;
            s.send(DaemonReq::SaveConfig(s.config.clone()));
            tx.instant();
        }
        _ => return false,
    }
    true
}

fn go_to(s: &mut App, suffix: char, tx: &mut Tx) {
    let library = |s: &mut App, name: &str, label: &str, tx: &mut Tx| match find_library_id(s, name)
    {
        Some(id) => s.navigate(Route::Library(id)),
        None => s.toast(format!("no {label} library"), None, tx),
    };
    match suffix {
        'h' => s.navigate(Route::Home),
        'r' => {
            s.navigate(Route::Discover);
            s.set_discover_tab(DiscoverTab::Discover);
        }
        'm' => library(s, "movies", "movies", tx),
        's' => library(s, "shows", "shows", tx),
        'y' => library(s, "youtube", "youtube", tx),
        'q' => s.navigate(Route::Queue),
        'd' => s.navigate(Route::Downloads),
        'p' => s.navigate(Route::SyncPlay),
        'a' => s.navigate(Route::Admin(AdminTab::DailyOps)),
        ',' => s.navigate(Route::Settings),
        _ => {}
    }
}

/// Escape and Backspace: each press undoes exactly one layer.
fn step_back(s: &mut App, key: &Key, tx: &mut Tx) -> bool {
    if s.player_popover != PlayerPopover::None {
        s.player_popover = PlayerPopover::None;
        s.touch_hud();
        tx.blur();
        return true;
    }
    if s.route == Route::Player
        && ((*key == Key::Backspace && s.undo_last_skip(tx)) || s.dismiss_up_next())
    {
        return true;
    }
    // A filter hides titles, so it goes first, even one already applied and with Peek focused.
    if s.search_bar.is_active() && matches!(s.route, Route::Library(_)) {
        clear_library_filter(s, tx);
        return true;
    }
    if s.peek_focus && matches!(s.route, Route::Library(_)) {
        s.peek_focus = false;
        return true;
    }
    // Discover unwinds related titles and Peek before touching the underlying search.
    if s.route == Route::Discover && s.discover_back(tx) {
        return true;
    }
    if s.route == Route::Home {
        return false;
    }
    s.go_back();
    true
}

fn clear_library_filter(s: &mut App, tx: &mut Tx) {
    let had_query = !s.search_bar.query().is_empty();
    s.search_bar.clear_and_close(tx);
    s.peek_focus = false;
    if let Route::Library(id) = &s.route
        && had_query
    {
        let library_id = id.clone();
        s.lib_selected = 0;
        s.send(DaemonReq::FetchLibrary {
            library_id,
            unwatched: s.library_unwatched,
            favorites: s.library_favorites,
            sort: s.library_sort.clone(),
            filter: String::new(),
        });
    }
}

// ---- Cinema ----

fn player_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let popover = s.player_popover != PlayerPopover::None;
    let c = letter(ev);

    // An open popover takes the arrows, so choosing a track never seeks behind it.
    if popover {
        let step = match (&ev.key, c) {
            (Key::Down | Key::Right, _) | (_, Some('j' | 'l')) => 1,
            (Key::Up | Key::Left, _) | (_, Some('k' | 'h')) => -1,
            _ => 0,
        };
        if step != 0 {
            s.touch_hud();
            step_focus(tx, "player-popover-anchor", step);
            return true;
        }
    }

    let seek = if ev.mods.shift { 60.0 } else { 10.0 };
    match &ev.key {
        Key::Left => return send_player(s, PlayerCmd::SeekRelative(-seek)),
        Key::Right => return send_player(s, PlayerCmd::SeekRelative(seek)),
        Key::Up => return nudge_volume(s, 5.0),
        Key::Down => return nudge_volume(s, -5.0),
        Key::Enter => {
            s.touch_hud();
            if s.play_up_next() {
                return true;
            }
            if s.active_segment_at(s.playback.position_secs).is_some() {
                s.skip_active_segment(tx);
            } else {
                tx.focus_when_shown("hud-play-toggle", true);
            }
            return true;
        }
        _ => {}
    }
    match c {
        Some(' ') => {
            // The preview hook also routes Space here, ahead of the repeat filter's callers.
            if tx.key_repeat() {
                return true;
            }
            send_player(s, PlayerCmd::TogglePause)
        }
        Some('h') => send_player(s, PlayerCmd::SeekRelative(-10.0)),
        Some('l') => send_player(s, PlayerCmd::SeekRelative(10.0)),
        Some('k') => nudge_volume(s, 5.0),
        Some('j') => nudge_volume(s, -5.0),
        Some('m') => send_player(s, PlayerCmd::ToggleMute),
        Some('a') => {
            s.trigger_line_rewind();
            true
        }
        Some('s') => {
            s.touch_hud();
            if s.active_segment_at(s.playback.position_secs).is_some() {
                s.skip_active_segment(tx);
            } else {
                s.toast("nothing to skip here", None, tx);
            }
            true
        }
        Some(',') => send_player(s, PlayerCmd::FrameBackStep),
        Some('.') => send_player(s, PlayerCmd::FrameStep),
        Some('[') => {
            s.playback.clip_mark_in = Some(s.playback.position_secs);
            s.playback.clip_mark_out = None;
            s.touch_hud();
            s.toast("clip in-point marked ([)", None, tx);
            true
        }
        Some(']') => {
            s.touch_hud();
            let at = s.playback.position_secs;
            // Keep a bad out-point from sticking; `trigger_clip_export` says what is wrong.
            s.playback.clip_mark_out = s
                .playback
                .clip_mark_in
                .filter(|start| at > start + 0.2)
                .map(|_| at);
            s.trigger_clip_export(true, tx);
            true
        }
        Some('z') => nudge_sub_delay(s, -0.1, tx),
        Some('x') => nudge_sub_delay(s, 0.1, tx),
        Some('u') => toggle_popover(s, PlayerPopover::Tracks, tx),
        Some('o') => toggle_popover(s, PlayerPopover::AudioOutput, tx),
        Some('r') => toggle_popover(s, PlayerPopover::Speed, tx),
        Some('c') => toggle_popover(s, PlayerPopover::Chapters, tx),
        Some('v') => toggle_popover(s, PlayerPopover::Video, tx),
        Some('i') => {
            s.stats_for_nerds = !s.stats_for_nerds;
            s.touch_hud();
            true
        }
        Some('n') => {
            // The queue comes first, then the series.
            if !s.queue.is_empty() || !s.play_up_next() {
                s.send(DaemonReq::QueuePopAndPlay);
            }
            true
        }
        Some('f') => {
            s.touch_hud();
            tx.toggle_full_screen();
            true
        }
        Some('p') => {
            s.enter_pip();
            true
        }
        Some(c) => shared_key(s, c, tx),
        None => false,
    }
}

fn send_player(s: &mut App, cmd: PlayerCmd) -> bool {
    s.touch_hud();
    if let Some(ref pl) = s.player {
        pl.send(cmd);
    }
    true
}

fn nudge_volume(s: &mut App, by: f64) -> bool {
    // Held keys arrive faster than telemetry, so step from our own value.
    let next = (s.playback.volume + by).clamp(0.0, 150.0);
    s.playback.volume = next;
    send_player(s, PlayerCmd::SetVolume(next))
}

fn nudge_sub_delay(s: &mut App, by: f64, tx: &mut Tx) -> bool {
    let Some(item_id) = s.playback.item_id.clone() else {
        return true;
    };
    let next = ((s.playback.sub_delay_secs + by) * 10.0).round() / 10.0;
    s.playback.sub_delay_secs = next;
    send_player(s, PlayerCmd::SetSubDelay(next));
    s.send(DaemonReq::SaveSubDelay {
        item_id,
        delay_secs: next,
    });
    s.toast(format!("subtitle delay {next:+.1}s"), None, tx);
    true
}

fn toggle_popover(s: &mut App, which: PlayerPopover, tx: &mut Tx) -> bool {
    s.touch_hud();
    s.player_popover = if s.player_popover == which {
        PlayerPopover::None
    } else {
        which
    };
    // Focus left on the old popover's row would swallow the next Enter.
    tx.blur();
    true
}

// ---- Browsing ----

fn step_focus(tx: &mut Tx, scope: &str, step: isize) {
    if step > 0 {
        tx.focus_next_in(scope, true);
    } else {
        tx.focus_previous_in(scope, true);
    }
}

fn move_cursor(s: &mut App, dx: isize, dy: isize, tx: &mut Tx) -> bool {
    match &s.route {
        // These are forms: the cursor is keyboard focus itself.
        Route::SyncPlay | Route::Admin(_) | Route::Settings => {
            step_focus(tx, "route-content", dx + dy);
            true
        }
        Route::Discover => s.move_discover(dx, dy, tx),
        Route::Person(_) | Route::Studio(_) => move_collection(s, dx, dy, tx),
        route => {
            if matches!(route, Route::Detail(_)) && !detail_ready(s) {
                return false;
            }
            // One visible cursor: a control left focused by Tab would otherwise take Enter.
            if tx.focused().is_some() {
                tx.blur();
            }
            s.move_selection(dx, dy)
        }
    }
}

/// The card key prefix and titles of a Person or Studio page.
fn collection(s: &App) -> Option<(&'static str, &[MediaItem])> {
    let (kind, name, page) = match &s.route {
        Route::Person(name) => ("person-card-", name, &s.person),
        Route::Studio(name) => ("studio-card-", name, &s.studio),
        _ => return None,
    };
    let page = page
        .as_ref()
        .filter(|p| p.name.eq_ignore_ascii_case(name))?;
    Some((kind, &page.items))
}

/// The collection card holding keyboard focus, which is these pages' only cursor.
fn focused_card(s: &App, tx: &Tx) -> Option<usize> {
    let (prefix, items) = collection(s)?;
    let id = tx.focused()?.strip_prefix(prefix)?;
    items.iter().position(|it| it.id == id)
}

fn move_collection(s: &mut App, dx: isize, dy: isize, tx: &mut Tx) -> bool {
    let Some((prefix, items)) = collection(s).filter(|(_, items)| !items.is_empty()) else {
        return false;
    };
    let next = match focused_card(s, tx) {
        None => 0,
        Some(at) => grid_step(at, items.len(), s.compute_lib_cols(false), dx, dy),
    };
    let key = format!("{prefix}{}", items[next].id);
    s.remember_collection_cursor(next);
    tx.focus(key.clone(), true);
    tx.scroll_into_view(key);
    true
}

/// One step through a grid: rows never spill into each other, and a short last row takes the
/// nearest card.
fn grid_step(at: usize, len: usize, cols: usize, dx: isize, dy: isize) -> usize {
    let row = at / cols;
    if dx != 0 {
        let row_end = (row * cols + cols).min(len) - 1;
        return at.saturating_add_signed(dx).clamp(row * cols, row_end);
    }
    let to = row.saturating_add_signed(dy).min((len - 1) / cols);
    if to == row {
        at
    } else {
        (to * cols + at % cols).min(len - 1)
    }
}

/// Whether the loaded Detail payload belongs to the page on screen.
fn detail_ready(s: &App) -> bool {
    matches!((&s.route, &s.detail), (Route::Detail(id), Some(d)) if d.item.id == *id)
}

/// `[` and `]`: seasons on Detail, tabs on Admin, Discover/Requests on Discover.
fn step_tab(s: &mut App, by: isize) -> bool {
    match s.route {
        Route::Detail(_) if detail_ready(s) => {
            s.set_season(by);
            true
        }
        Route::Discover => {
            s.set_discover_tab(if by < 0 {
                DiscoverTab::Discover
            } else {
                DiscoverTab::Requests
            });
            true
        }
        Route::Admin(tab) => {
            let at = ADMIN_TABS.iter().position(|t| *t == tab).unwrap_or(0) as isize;
            let next = (at + by).rem_euclid(ADMIN_TABS.len() as isize) as usize;
            s.navigate(Route::Admin(ADMIN_TABS[next]));
            true
        }
        _ => false,
    }
}

/// The title under the cursor, as an ID that can be played, queued or downloaded.
fn target_id(s: &App, tx: &Tx) -> Option<String> {
    match &s.route {
        Route::Detail(_) if !detail_ready(s) => None,
        Route::Person(_) | Route::Studio(_) => {
            let at = focused_card(s, tx)?;
            Some(collection(s)?.1[at].id.clone())
        }
        _ => s.selected_item_id(),
    }
}

/// Use the visible copy, not a stale copy of the same title in another library.
fn target_item<'a>(s: &'a App, tx: Option<&Tx>) -> Option<&'a MediaItem> {
    match &s.route {
        Route::Library(id) => s.library_items.get(id)?.get(s.lib_selected),
        Route::Home if s.home_shelf == 0 => s.home.as_ref()?.hero.as_ref(),
        Route::Home if s.home_shelf != state::HOME_QUEUE => {
            let row = s.home_shelf_items(s.home_shelf);
            row.get(s.home_col).or_else(|| row.first())
        }
        Route::Person(_) | Route::Studio(_) => collection(s)?.1.get(focused_card(s, tx?)?),
        Route::Detail(_) if detail_ready(s) => {
            let detail = s.detail.as_ref()?;
            if s.detail_actions_focus {
                Some(&detail.item)
            } else {
                s.visible_detail_episodes()
                    .get(s.detail_ep_selected)
                    .copied()
                    .or(Some(&detail.item))
            }
        }
        Route::Discover
            if s.discover.tab == DiscoverTab::Discover && s.discover_search_active() =>
        {
            match s.discover_selected_grid_item()? {
                state::DiscoverSelected::Local(it) => Some(it),
                state::DiscoverSelected::Remote(_) => None,
            }
        }
        // Queue and download rows carry IDs only. Never guess that an uncached item
        // is unfavorited: that would send an add on every press.
        Route::Queue | Route::Downloads | Route::Home => {
            let id = s.selected_item_id()?;
            s.home
                .iter()
                .flat_map(|h| {
                    h.hero
                        .iter()
                        .chain(&h.favorites)
                        .chain(&h.from_requests)
                        .chain(&h.continue_watching)
                        .chain(&h.next_up)
                        .chain(&h.recently_added)
                })
                .chain(s.library_items.values().flatten())
                .chain(&s.active_item)
                .find(|it| it.id == id)
        }
        _ => None,
    }
}

fn favorite_hint(s: &App) -> Option<(&'static str, &'static str)> {
    let item = target_item(s, None)?;
    Some((
        "F",
        if item.is_favorite {
            "unfavorite"
        } else {
            "favorite"
        },
    ))
}

/// Whether Space pauses what is loaded rather than playing `target`. On a shelf or in a library it
/// plays the selection even while something else sits in PiP.
fn space_pauses(s: &App, target: Option<&str>) -> bool {
    let replaces = (matches!(s.route, Route::Library(_))
        || s.route == Route::Home && s.home_shelf != 0)
        && target.is_some()
        && target != s.playback.item_id.as_deref();
    s.playback.active && !replaces
}

fn play_or_pause(s: &mut App, tx: &mut Tx) -> bool {
    // On Discover, Space plays a verified local target or opens the eligible request sheet, even
    // while an unrelated title sits in PiP.
    if s.route == Route::Discover {
        return s.activate_discover(true, tx);
    }
    let target = target_id(s, tx);
    if space_pauses(s, target.as_deref()) {
        if let Some(ref pl) = s.player {
            pl.send(PlayerCmd::TogglePause);
        }
        return true;
    }
    let Some(id) = target else { return false };
    s.play_item(id, None);
    true
}

fn activate(s: &mut App, tx: &mut Tx) -> bool {
    if s.route == Route::Discover {
        let done = s.activate_discover(false, tx);
        if s.dialog.is_some() {
            tx.instant();
        }
        return done;
    }
    if matches!(s.route, Route::Detail(_)) && !detail_ready(s) {
        return false;
    }
    let done = s.open_selected();
    if s.dialog.is_some() {
        tx.instant();
    }
    done
}

fn find_library_id(s: &App, name_hint: &str) -> Option<String> {
    s.home.as_ref()?.libraries.iter().find_map(|l| {
        if l.name.eq_ignore_ascii_case(name_hint)
            || l.collection_type.eq_ignore_ascii_case(name_hint)
            || (name_hint == "youtube" && l.is_youtube)
            || (name_hint == "shows" && l.collection_type.eq_ignore_ascii_case("tvshows"))
        {
            Some(l.id.clone())
        } else {
            None
        }
    })
}

/// Below this the sidebar folds into a rail above the page.
const COMPACT_W: f32 = 840.0;
/// The sheet's left edge at each window width, widest first. The sidebar ends one inset before it.
const SHEET_LEFT: [(f32, f32); 3] = [(1200.0, 232.0), (1040.0, 210.0), (0.0, 188.0)];

fn sidebar_width(win_w: f32) -> f32 {
    let (_, left) = SHEET_LEFT
        .into_iter()
        .find(|(from, _)| win_w >= *from)
        .unwrap_or(SHEET_LEFT[2]);
    left - PANEL_INSET
}

/// Follows the window with the sidebar, unless the viewer dragged it to a width of their own.
fn fit_sidebar(s: &mut App, win_w: f32) -> bool {
    let ours = SHEET_LEFT
        .iter()
        .any(|(_, left)| (s.sidebar.width - (left - PANEL_INSET)).abs() < 0.5);
    let width = sidebar_width(win_w);
    if !ours || s.sidebar.is_dragging() || s.sidebar.width == width {
        return false;
    }
    s.sidebar.set_width(width);
    true
}

/// A count beside a sidebar item. The compact rail has no room for them.
fn count_trailing(n: usize, p: Paint) -> Option<El> {
    (n > 0 && !p.layout.compact_nav).then(|| {
        text(n.to_string())
            .font(p.tabular(p.meta()))
            .color(p.muted())
    })
}

fn nav_items(s: &App, p: Paint, win_w: f32) -> Vec<El> {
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
            let trailing = if lib.is_youtube {
                // The loaded list can be filtered; the sidebar always counts channels.
                (!p.layout.compact_nav && lib.item_count > 0).then(|| {
                    text(format!("{} ch", lib.item_count))
                        .font(theme::num(11.0, 500.0, 14.0))
                        .color(p.muted())
                })
            } else {
                count_trailing(lib.item_count.max(0) as usize, p)
            };
            items.push(
                NavItem::new(format!("nav-lib-{}", lib.id), ic, lib.name.clone())
                    .trailing_opt(trailing)
                    .selected(selected)
                    .shell(shell)
                    .on_press(move |app: &mut App| app.navigate(Route::Library(lid.clone())))
                    .build(p),
            );
        }
    }

    items.push(nav_group(p, "grp-screening", "Screening"));
    items.push(
        NavItem::new("nav-discover", &icons::SPARKLES, "Discover")
            .trailing_opt(count_trailing(s.discover_active_count(), p))
            .selected(s.route == Route::Discover)
            .shell(shell)
            .on_press(|app: &mut App| {
                app.navigate(Route::Discover);
                app.set_discover_tab(DiscoverTab::Discover);
            })
            .build(p),
    );
    items.push(
        NavItem::new("nav-queue", &icons::INBOX, "Queue")
            .trailing_opt(count_trailing(s.queue.len(), p))
            .selected(s.route == Route::Queue)
            .shell(shell)
            .on_press(|app: &mut App| app.navigate(Route::Queue))
            .build(p),
    );
    if !p.layout.compact_nav {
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
    }

    if s.playback.active {
        items.push(
            NavItem::new("nav-now-playing", &icons::MONITOR, "Now Playing")
                .selected(s.route == Route::Player)
                .shell(shell)
                .on_press(|app: &mut App| app.navigate(Route::Player))
                .build(p),
        );
    }

    let admin = NavItem::new("nav-admin", &icons::SHIELD, "Admin")
        .selected(matches!(s.route, Route::Admin(_)))
        .shell(shell)
        .on_press(|app: &mut App| app.navigate(Route::Admin(AdminTab::DailyOps)))
        .build(p);
    if p.layout.compact_nav {
        return vec![compact_rail(s, p, win_w, items, admin)];
    }
    items.push(nav_group(p, "grp-server", "Server"));
    items.push(admin);
    items
}

/// Keep Downloads and SyncPlay outside the scrolling library strip.
fn compact_rail(s: &App, p: Paint, win_w: f32, places: Vec<El>, admin: El) -> El {
    let h = p.m.row_h_compact;
    row()
        .key("nav-rail")
        // The shell's strip scrolls, so its child needs a width of its own to pin anything.
        .w((win_w - 2.0 * PANEL_INSET).max(0.0))
        .h(h)
        .gap(2.0)
        .center_y()
        .child(
            row()
                .key("nav-places")
                .grow(1.0)
                .flex_basis(0.0)
                .min_w(0.0)
                .h(h)
                .gap(2.0)
                .center_y()
                .scroll_x()
                .scroll_x_wheel(true)
                .scroll_edge_fade(24.0)
                .scroll_margin(24.0)
                .children(places),
        )
        .child(
            compact_tool(
                "nav-downloads",
                "Downloads",
                &icons::DOWNLOAD,
                s.route == Route::Downloads,
                p,
            )
            .on_press(|app: &mut App| app.navigate(Route::Downloads)),
        )
        .child(
            compact_tool(
                "nav-syncplay",
                "SyncPlay",
                &icons::GLOBE,
                s.route == Route::SyncPlay,
                p,
            )
            .on_press(|app: &mut App| app.navigate(Route::SyncPlay)),
        )
        .child(admin)
        .child(
            compact_tool("nav-cmd", "Commands", &icons::SEARCH, false, p).on_press(
                |app: &mut App, tx: &mut Tx| {
                    app.palette.open();
                    tx.instant();
                },
            ),
        )
        .child(
            compact_tool(
                "nav-settings",
                "Settings",
                &icons::SETTINGS,
                s.route == Route::Settings,
                p,
            )
            .on_press(|app: &mut App| app.navigate(Route::Settings)),
        )
}

fn compact_tool(key: &str, label: &str, glyph: &'static Icon, selected: bool, p: Paint) -> El {
    let c = &p.k.c;
    let tool = row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .size(34.0, p.m.row_h_compact)
        .center()
        .radius(p.m.radii.sm)
        .hover_fill(c.hover)
        .focusable(true)
        .keyboard_focus_only()
        .focus_ring(2.0, -2.0, p.spec.accent)
        .child(
            icon(glyph, p.m.icon)
                .color(if selected { c.icon_base } else { c.icon_muted })
                .a11y_hidden(),
        );
    if selected {
        tool.fill(p.spec.ink.alpha(0.11)).current(Current::Page)
    } else {
        tool
    }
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
                // The narrowest sidebar has room for the word or the keys, not both.
                .trailing_opt(
                    (s.sidebar.width >= 200.0)
                        .then(|| surface::mini_caps(p, "cmd-cap", &["Ctrl", "K"], 18.0)),
                )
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

/// Whether Play picks this title up partway, as the hero's own button label says.
fn resumes(s: &App, item: &MediaItem) -> bool {
    let pb = &s.playback;
    let live = pb.active
        && pb.item_id.as_deref() == Some(item.id.as_str())
        && pb.duration_secs.is_finite()
        && pb.duration_secs > 1.0
        && pb.position_secs.is_finite();
    let (position, duration) = if live {
        (pb.position_secs, pb.duration_secs)
    } else if item.played {
        return false;
    } else {
        (item.position_secs, item.runtime_secs)
    };
    position > 10.0 && position < duration
}

/// What Enter does on Home.
fn home_enter(s: &App) -> &'static str {
    if s.home_shelf != 0 {
        return "open";
    }
    match s.home_hero_btn {
        1 => "open details",
        2 => "queue",
        3 => "download",
        _ => {
            let hero = s.home.as_ref().and_then(|h| h.hero.as_ref());
            if hero.is_some_and(|item| resumes(s, item)) {
                "resume"
            } else {
                "play"
            }
        }
    }
}

/// Enter and Space, as one hint when both would start the same title.
fn enter_and_space(s: &App, enter: &'static str, hints: &mut Vec<(&'static str, &'static str)>) {
    if space_pauses(s, s.selected_item_id().as_deref()) {
        hints.extend([("Enter", enter), ("Space", "pause / resume")]);
    } else if matches!(enter, "play" | "resume") {
        hints.push(("Enter", enter));
    } else {
        hints.extend([("Enter", enter), ("Space", "play")]);
    }
}

fn discover_hints(s: &App) -> Option<(&'static str, bool)> {
    if s.discover.focus == DiscoverFocus::Peek {
        let actions = s.discover_peek_actions();
        let action = actions.get(s.discover.peek_action_btn)?;
        return Some((
            match action {
                state::DiscoverAction::Request { .. }
                | state::DiscoverAction::RequestSeasons { .. } => "review request",
                _ => action.label(),
            },
            actions.contains(&state::DiscoverAction::Play),
        ));
    }
    if s.discover.tab == DiscoverTab::Requests {
        let row = s.discover_selected_result_request()?;
        let play = row.jellyfin_media_id.is_some() && row.media_type == "movie";
        return Some((
            if s.discover.request_action_btn == 0 {
                "inspect"
            } else if play {
                "play"
            } else {
                "open"
            },
            play,
        ));
    }
    let sr = if s.discover_search_active() {
        match s.discover_selected_grid_item()? {
            state::DiscoverSelected::Local(item) => {
                return Some(("open", item.item_type.eq_ignore_ascii_case("movie")));
            }
            state::DiscoverSelected::Remote(sr) => sr,
        }
    } else {
        s.discover_selected_shelf_item()?
    };
    Some(if state::local_id(sr).is_some() {
        ("open", sr.media_type == "movie")
    } else if state::requestable(sr) {
        ("review request", false)
    } else if matches!(sr.media_status_code, Some(2 | 3))
        || matches!(sr.request_status_code, Some(1 | 2))
    {
        ("requests", false)
    } else {
        ("inspect", false)
    })
}

/// The `(keys, action)` hints for the screen being shown.
fn footer_actions(s: &App) -> Vec<(&'static str, &'static str)> {
    let compact = s.win_w < COMPACT_W;
    let mut hints = vec![("H J K L", "move")];
    match &s.route {
        Route::Library(_) => {
            let enter = match s.peek_action_btn {
                0 if s.peek_focus => "play",
                2 if s.peek_focus => "queue",
                3 if s.peek_focus => "download",
                _ => "open",
            };
            enter_and_space(s, enter, &mut hints);
            if s.can_dock_peek() {
                hints.push(("V", if s.peek_open { "hide peek" } else { "peek" }));
            }
            if let Some(hint) = favorite_hint(s) {
                hints.push(hint);
            }
            hints.extend([("D", "download"), ("Q", "queue"), ("/", "filter")]);
        }
        Route::Detail(_) => {
            hints.push((
                "Enter",
                match s.detail_action_btn {
                    _ if !s.detail_actions_focus => "play",
                    1 => "queue",
                    2 => "download",
                    3 => "toggle watched",
                    4 => "identify",
                    5 => "request seasons",
                    _ => "play",
                },
            ));
            if !s.visible_detail_episodes().is_empty() {
                hints.push(("[ ]", "season"));
            }
            if let Some(hint) = favorite_hint(s) {
                hints.push(hint);
            }
            hints.extend([("D", "download"), ("Q", "queue"), ("Esc", "back")]);
        }
        Route::SyncPlay | Route::Admin(_) | Route::Settings => {
            hints.push(("Enter", "activate"));
            if matches!(s.route, Route::Admin(_)) {
                hints.push(("[ ]", "tab"));
            }
            hints.extend([("Esc", "back"), ("G", "go to")]);
        }
        Route::Queue | Route::Downloads => {
            if (s.route == Route::Queue && !s.queue.is_empty())
                || (s.route == Route::Downloads && !s.downloads.is_empty())
            {
                hints.push(("Enter", "play"));
            }
            if let Some(hint) = favorite_hint(s) {
                hints.push(hint);
            }
            hints.extend([("Esc", "back"), ("G", "go to")]);
        }
        Route::Discover => {
            if let Some((enter, play)) = discover_hints(s) {
                hints.push(("Enter", enter));
                if !compact && play && enter != "play" && enter != "Play" {
                    hints.push(("Space", "play"));
                }
            }
            if s.discover_can_peek() {
                hints.push((
                    "V",
                    if s.discover.peek_open {
                        "hide peek"
                    } else {
                        "peek"
                    },
                ));
            }
            if let Some(hint) = favorite_hint(s) {
                hints.push(hint);
            }
            hints.push(("[ ]", "tabs"));
            if s.discover.tab == DiscoverTab::Discover && !compact {
                hints.push(("/", "search"));
            }
            hints.push(("Esc", "back"));
        }
        route => {
            let enter = if *route == Route::Home {
                home_enter(s)
            } else {
                "open"
            };
            enter_and_space(s, enter, &mut hints);
            if let Some(hint) = favorite_hint(s) {
                hints.push(hint);
            }
            hints.extend([("G", "go to"), ("Ctrl K", "search & commands")]);
        }
    }
    hints
}

/// Quiet `post`-grade footer key hint strip contextual to the active screen.
fn footer_hints(s: &App, p: Paint) -> El {
    let compact = s.win_w < COMPACT_W && s.route == Route::Discover;
    row()
        .key("footer-hints")
        .w_full()
        .h(32.0)
        .px(if compact { 12.0 } else { 28.0 })
        .gap(if compact { 10.0 } else { 16.0 })
        .center_y()
        .fill(p.spec.bg_panel)
        .children(
            footer_actions(s)
                .into_iter()
                .map(|(keys, action)| hint_pair(keys, action, p)),
        )
        .child(spacer())
        .child(hint_pair("?", "all keys", p))
}

/// Rounds the page off to the floating sheet's corners. The shell's panel keeps its shadow, and
/// its rim is drawn again on top, where edge-to-edge artwork would otherwise cover it.
fn clip_sheet(s: &App, p: Paint, body: El) -> El {
    let radius = PANEL_RADIUS.min(p.m.radii.xl);
    if s.theme.shell() != ShellStyle::FloatingPanel || radius == 0.0 {
        return body;
    }
    let (top, bottom) = SurfaceLevel::Panel.rim(p);
    let mut clipped = body.key("sheet-clip").radius(radius).clip_rounded(radius);
    // Cover the panel's own translucent rim, so the two never add up.
    if p.spec.material.panel.is_none() {
        clipped = clipped.fill(p.spec.bg_panel);
    }
    col().key("sheet").w_full().h_full().child(clipped).child(
        el().key("sheet-rim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .radius(radius)
            .border_gradient(p.spec.border_width.max(surface::RIM), top, bottom)
            .inert()
            .a11y_hidden(),
    )
}

/// Right and bottom insets that hang the toast stack from the top right: under the page's toolbar,
/// or in the cinema under the top bar and beside any open panel. `stack_h` is its current height.
fn toast_inset(s: &App, p: Paint, (w, h): (f32, f32), stack_h: f32) -> (f32, f32) {
    let cinema = s.route == Route::Player;
    let top = match (cinema, p.layout.compact_nav) {
        (true, _) => 82.0,
        (_, true) => 108.0,
        _ => 72.0,
    };
    let right = if cinema && s.player_popover != PlayerPopover::None {
        480.0_f32.min(w - rune_ui::toast::TOAST_WIDTH - 12.0)
    } else {
        20.0
    };
    (right.max(12.0), (h - top - stack_h).max(12.0))
}

// The HUD uses pointer rows rather than kit buttons. Give those same handlers
// keyboard activation, without making the backdrop or popover shell tab stops.
fn player_controls(node: &mut El, p: Paint) {
    if node
        .key_ref()
        .is_some_and(|k| k.starts_with("hud-") || k.starts_with("pop-"))
        && node.handlers.on_press.is_some()
        && !matches!(
            node.key_ref(),
            Some(
                "hud-top"
                    | "hud-bottom"
                    | "pop-tracks"
                    | "pop-audio"
                    | "pop-speed"
                    | "pop-chapters"
                    | "pop-video"
            )
        )
        && !node.key_ref().is_some_and(|k| k.ends_with("-close"))
    {
        *node = std::mem::replace(node, el())
            .role("button")
            .focusable(true)
            .focus_ring(2.0, 2.0, p.spec.accent);
    }
    for child in &mut node.children {
        player_controls(child, p);
    }
}

fn view(s: &App, cx: &mut Cx<App>) -> El {
    cx.keyboard_focus_only();
    cx.press_on_return();
    let (win_w, win_h) = cx.window_size();
    let mut p = theme::paint_for(cx, s.theme, s.dark, s.density);
    p.layout.compact_nav = win_w < COMPACT_W;
    let mut layer = Vec::new();

    let is_full_screen = cx.is_full_screen();
    let window = if s.route == Route::Player {
        let mut player = views::player::view_fullscreen(s, p, is_full_screen);
        player_controls(&mut player, p);
        player
    } else {
        let content = match &s.route {
            Route::Home => {
                if let Some(at) = views::home::next_label_change(s, cx.unix_ms()) {
                    cx.wake_at_unix(at);
                }
                views::home::view(s, p)
            }
            Route::Library(id) => views::library::view_library(s, p, id),
            Route::Discover => views::discover::view(s, p),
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
            Route::Player => views::player::view_fullscreen(s, p, is_full_screen),
        };

        let body = col()
            .w_full()
            .h_full()
            .child(
                el().key("route-content")
                    .grow(1.0)
                    .min_h(0.0)
                    .w_full()
                    .child(content),
            )
            .child(theme::divider_keyed(&p, "footer-divider"))
            .child(footer_hints(s, p));

        let shell = AppShell::new("Runefin", clip_sheet(s, p, body))
            .fill_body(true)
            .style(s.theme.shell())
            .sidebar_toggle(false)
            .sidebar_top(12.0)
            .header_idiomatic();

        shell
            .head(sidebar_head(s, p))
            .nav(nav_items(s, p, win_w))
            .foot(sidebar_foot(s, p))
            .sidebar(&s.sidebar, |app: &mut App| &mut app.sidebar)
            .build(p)
    };

    if let Some(pip) = views::player::pip_overlay(s, p) {
        let pip_x = (win_w - 344.0).max(20.0);
        let pip_y = (win_h - 246.0).max(20.0);
        layer.push(row().key("pip-layer").absolute(pip_x, pip_y).child(pip));
    }

    if s.chord.active {
        // At compact widths the legend stays on one line: H, R, Q, D, A and comma. The rest
        // still work and live in `?`.
        let mut chord = vec![ChordHint::new("H", "Home"), ChordHint::new("R", "Discover")];
        if win_w >= COMPACT_W {
            chord.extend([
                ChordHint::new("M", "Movies"),
                ChordHint::new("S", "Shows"),
                ChordHint::new("Y", "YouTube"),
            ]);
        }
        chord.extend([
            ChordHint::new("Q", "Queue"),
            ChordHint::new("D", "Downloads"),
        ]);
        if win_w >= COMPACT_W {
            chord.push(ChordHint::new("P", "SyncPlay"));
        }
        chord.extend([
            ChordHint::new("A", "Admin"),
            ChordHint::new(",", "Settings"),
        ]);
        ChordBar::new("g", chord).mount(p, &mut layer);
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
        .mount(p, &mut layer);
        commands::fit_palette(&mut layer, p);
    }

    if !s.toasts.is_empty() {
        let stack_h = cx.layout_size("toast-region").map_or(54.0, |[_, h]| h);
        let (right, bottom) = toast_inset(s, p, (win_w, win_h), stack_h);
        ToastOverlay::new(&s.toasts, |app: &mut App| &mut app.toasts)
            .inset(right, bottom)
            .mount(p, cx, &mut layer);
    }

    let scale = cx.env().scale.max(1.0);
    el().key("runefin-window-root")
        .w_full()
        .h_full()
        .on_key_preview(on_key_preview)
        .on_layout_tx(move |app: &mut App, [_, _, w, h], tx| {
            app.note_viewport(w, h, scale, tx);
            // The grids count columns from this width, so it lands with the resize.
            if fit_sidebar(app, w) {
                tx.instant();
            }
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
    use crate::client::DaemonBridge;
    use rune::Mods;
    use runefin_core::models::{HomePayload, ItemDetailPayload, LibraryView, PersonPayload};
    use std::sync::mpsc::{self, Receiver};

    struct Rig {
        app: App,
        tx: Tx,
        sent: Receiver<DaemonReq>,
    }

    fn key(key: Key) -> KeyEvent {
        KeyEvent {
            key,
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

    fn item(id: &str, name: &str, kind: &str) -> MediaItem {
        MediaItem {
            id: id.into(),
            name: name.into(),
            item_type: kind.into(),
            ..MediaItem::default()
        }
    }

    fn movies(n: usize) -> Vec<MediaItem> {
        (0..n)
            .map(|i| item(&format!("m{i}"), &format!("Movie {i}"), "Movie"))
            .collect()
    }

    fn library(id: &str, name: &str, kind: &str) -> LibraryView {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": name, "collection_type": kind,
            "item_count": 3, "is_youtube": false
        }))
        .expect("library fixture")
    }

    impl Rig {
        fn new() -> Self {
            let mut app = App::new();
            let (req, sent) = mpsc::channel();
            app.bridge = Some(DaemonBridge {
                tx: req,
                rx: mpsc::channel().1,
                base_url: String::new(),
            });
            app.route = Route::Home;
            app.win_w = 1360.0;
            app.win_h = 860.0;
            app.home = Some(HomePayload {
                hero: Some(item("kfh", "Kung Fu Hustle", "Movie")),
                continue_watching: movies(3),
                next_up: Vec::new(),
                recently_added: movies(5),
                queue: Vec::new(),
                libraries: vec![
                    library("lib-movies", "Movies", "movies"),
                    library("lib-shows", "TV", "tvshows"),
                ],
                last_sync_epoch_ms: 0,
                offline_mode: false,
                ..Default::default()
            });
            Self {
                app,
                tx: Tx::default(),
                sent,
            }
        }

        fn press(&mut self, ev: KeyEvent) -> bool {
            on_key(&mut self.app, &ev, &mut self.tx)
        }

        /// Presses each character in turn; every one must be handled.
        fn keys(&mut self, chars: &str) -> &mut Self {
            for c in chars.chars() {
                assert!(
                    self.press(key(Key::Text(c.to_string()))),
                    "{c:?} was not handled on {:?}",
                    self.app.route
                );
            }
            self
        }

        fn enter(&mut self) -> &mut Self {
            assert!(self.press(key(Key::Enter)), "Enter was not handled");
            self
        }

        fn esc(&mut self) -> &mut Self {
            assert!(self.press(key(Key::Escape)), "Escape was not handled");
            self
        }

        /// Requests sent since the last call, without background prefetching.
        fn requests(&self) -> Vec<DaemonReq> {
            self.sent
                .try_iter()
                .filter(|r| !matches!(r, DaemonReq::Prewarm(_) | DaemonReq::FetchArtwork { .. }))
                .collect()
        }

        fn played(&self) -> Vec<String> {
            self.requests()
                .into_iter()
                .filter_map(|r| match r {
                    DaemonReq::DecideTracksAndPlay { item_id, .. } => Some(item_id),
                    _ => None,
                })
                .collect()
        }

        fn in_library(n: usize) -> Self {
            let mut rig = Self::new();
            rig.app.navigate(Route::Library("lib-movies".into()));
            rig.app.library_items.insert("lib-movies".into(), movies(n));
            rig.requests();
            rig
        }

        fn on_series() -> Self {
            let mut rig = Self::new();
            rig.app.navigate(Route::Detail("show".into()));
            let episode = |season: i32, n: i32| MediaItem {
                season_number: Some(season),
                episode_number: Some(n),
                ..item(&format!("s{season}e{n}"), "Episode", "Episode")
            };
            rig.app.detail = Some(ItemDetailPayload {
                item: item("show", "Frieren", "Series"),
                seasons: Vec::new(),
                episodes: vec![episode(1, 1), episode(1, 2), episode(2, 1)],
                next_episode: Some(episode(1, 2)),
                track_decision: None,
                similar: Vec::new(),
            });
            rig.requests();
            rig
        }

        fn in_player() -> Self {
            let mut rig = Self::new();
            rig.app.navigate(Route::Player);
            rig.app.playback.active = true;
            rig.app.playback.item_id = Some("kfh".into());
            rig.app.active_item = Some(item("kfh", "Kung Fu Hustle", "Movie"));
            rig.requests();
            rig
        }
    }

    // ---- Home ----

    #[test]
    fn hero_l_then_enter_opens_kung_fu_hustle_details() {
        let mut rig = Rig::new();
        rig.keys("l");
        assert_eq!(rig.app.home_hero_btn, 1);
        rig.enter();
        assert_eq!(rig.app.route, Route::Detail("kfh".into()));
        assert!(rig.played().is_empty(), "Details must not start playback");
    }

    #[test]
    fn hero_enter_plays_on_the_first_button() {
        let mut rig = Rig::new();
        rig.enter();
        assert_eq!(rig.played(), ["kfh"]);
    }

    #[test]
    fn hero_queue_and_download_buttons_send_one_request_each() {
        let mut rig = Rig::new();
        rig.keys("ll").enter();
        assert!(matches!(&rig.requests()[..], [DaemonReq::QueueAdd(id)] if id == "kfh"));
        rig.keys("l").enter();
        assert!(matches!(&rig.requests()[..], [DaemonReq::DownloadAdd(id)] if id == "kfh"));
    }

    #[test]
    fn hero_arrows_match_letters_and_stop_at_the_ends() {
        let mut rig = Rig::new();
        assert!(rig.press(key(Key::Left)));
        assert_eq!(rig.app.home_hero_btn, 0);
        for _ in 0..5 {
            assert!(rig.press(key(Key::Right)));
        }
        assert_eq!(rig.app.home_hero_btn, 3);
    }

    #[test]
    fn hero_details_of_an_episode_opens_its_series() {
        let mut rig = Rig::new();
        rig.app.home.as_mut().unwrap().hero = Some(MediaItem {
            series_id: Some("show".into()),
            ..item("s1e1", "Pilot", "Episode")
        });
        rig.keys("l").enter();
        assert_eq!(rig.app.route, Route::Detail("show".into()));
    }

    #[test]
    fn shelf_l_then_h_scrolls_back_to_zero() {
        let mut rig = Rig::new();
        rig.keys("jl");
        assert_eq!((rig.app.home_shelf, rig.app.home_col), (1, 1));
        rig.app.scroll_target_pending = None;
        rig.keys("h");
        assert_eq!(rig.app.home_col, 0);
        let (scroller, x, _) = rig
            .app
            .scroll_target_pending
            .clone()
            .expect("scroll target");
        assert_eq!(scroller, "shelf-scroll-continue-watching");
        assert_eq!(x, 0.0);
    }

    #[test]
    fn shelves_skip_empty_rows_and_k_returns_to_the_hero() {
        let mut rig = Rig::new();
        rig.keys("jj");
        assert_eq!(rig.app.home_shelf, 3, "next up is empty");
        rig.keys("kk");
        assert_eq!(rig.app.home_shelf, 0);
    }

    #[test]
    fn home_queue_uses_only_the_six_visible_entries() {
        let mut rig = Rig::new();
        rig.app.home.as_mut().unwrap().queue = (0..8)
            .map(|id| runefin_core::models::QueueEntry {
                id,
                position: id,
                item_id: format!("q{id}"),
                title: format!("movie {id}"),
                subtitle: String::new(),
                item_type: "Movie".into(),
                runtime_secs: 1.0,
                added_at: String::new(),
            })
            .collect();
        rig.keys("jjlllllll ");
        assert_eq!(rig.played(), ["q5"]);
        rig.keys("j");
        assert_eq!(rig.app.home_shelf, 3);
        rig.keys("k").enter();
        assert_eq!(rig.app.route, Route::Detail("q4".into()));
    }

    #[test]
    fn shelf_enter_opens_and_space_plays() {
        let mut rig = Rig::new();
        rig.keys("jl ");
        assert_eq!(rig.played(), ["m1"]);
        rig.enter();
        assert_eq!(rig.app.route, Route::Detail("m1".into()));
    }

    // ---- Library ----

    #[test]
    fn grid_moves_by_one_and_by_row_and_updates_peek_at_once() {
        let mut rig = Rig::in_library(40);
        let cols = rig.app.compute_lib_cols(false);
        rig.keys("lj");
        assert_eq!(rig.app.lib_selected, cols + 1);
        assert_eq!(rig.app.peek_item_id, Some(format!("m{}", cols + 1)));
        rig.keys("kh");
        assert_eq!(rig.app.lib_selected, 0);
        rig.keys("h");
        assert_eq!(rig.app.lib_selected, 0);
    }

    #[test]
    fn grid_right_edge_enters_peek_and_h_returns() {
        let mut rig = Rig::in_library(40);
        let cols = rig.app.compute_lib_cols(false);
        rig.keys(&"l".repeat(cols));
        assert!(rig.app.peek_focus);
        assert_eq!(rig.app.lib_selected, cols - 1, "no spill to the next row");
        rig.keys("h");
        assert!(!rig.app.peek_focus);
        assert_eq!(rig.app.lib_selected, cols - 1);
    }

    #[test]
    fn v_toggles_peek() {
        let mut rig = Rig::in_library(4);
        let was = rig.app.peek_open;
        rig.keys("v");
        assert_eq!(rig.app.peek_open, !was);
        rig.keys("v");
        assert_eq!(rig.app.peek_open, was);
    }

    #[test]
    fn favorite_targets_the_series_header_or_the_selected_episode() {
        let mut rig = Rig::on_series();
        rig.app.detail_actions_focus = true;
        rig.keys("f");
        let detail = rig.app.detail.as_ref().unwrap();
        assert!(detail.item.is_favorite);
        assert!(!detail.next_episode.as_ref().unwrap().is_favorite);
        rig.app.detail_actions_focus = false;
        rig.app.detail_ep_selected = 0;
        rig.keys("f");
        assert!(rig.app.detail.as_ref().unwrap().episodes[0].is_favorite);
    }

    #[test]
    fn f_toggles_the_selected_local_favorite() {
        let mut rig = Rig::in_library(4);
        rig.keys("l");
        let favorite_writes = |rig: &Rig| {
            rig.requests()
                .into_iter()
                .filter_map(|r| match r {
                    DaemonReq::SetFavorite { item_id, favorite } => Some((item_id, favorite)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert!(rig.press(key(Key::Text("f".into()))));
        assert_eq!(favorite_writes(&rig), [("m1".to_string(), true)]);
        assert!(footer_actions(&rig.app).contains(&("F", "unfavorite")));
        assert!(rig.press(key(Key::Text("f".into()))));
        assert_eq!(favorite_writes(&rig), [("m1".to_string(), false)]);
        assert!(footer_actions(&rig.app).contains(&("F", "favorite")));
    }

    #[test]
    fn library_enter_opens_and_back_returns() {
        let mut rig = Rig::in_library(4);
        rig.keys("l").enter();
        assert_eq!(rig.app.route, Route::Detail("m1".into()));
        rig.esc();
        assert_eq!(rig.app.route, Route::Library("lib-movies".into()));
    }

    #[test]
    fn library_space_plays_the_selection_over_pip() {
        let mut rig = Rig::in_library(4);
        rig.app.playback.active = true;
        rig.app.playback.item_id = Some("other".into());
        rig.keys("l ");
        assert_eq!(rig.played(), ["m1"]);
        // Space on the title already playing pauses it instead of restarting it.
        rig.app.playback.item_id = Some("m1".into());
        rig.keys(" ");
        assert!(rig.played().is_empty());
    }

    #[test]
    fn library_q_and_d_act_on_the_selection() {
        let mut rig = Rig::in_library(4);
        rig.keys("l");
        rig.requests();
        rig.keys("qd");
        assert!(matches!(
            &rig.requests()[..],
            [DaemonReq::QueueAdd(a), DaemonReq::DownloadAdd(b)] if a == "m1" && b == "m1"
        ));
    }

    #[test]
    fn committed_filter_leaves_keys_live_and_escape_refetches_once() {
        let mut rig = Rig::in_library(4);
        rig.app.search_bar.edit = rune::TextEdit::new("dune");
        rig.keys("l");
        assert_eq!(rig.app.lib_selected, 1);
        rig.requests();
        rig.esc();
        assert!(!rig.app.search_bar.is_active());
        assert_eq!(rig.app.route, Route::Library("lib-movies".into()));
        let sent = rig.requests();
        let fetches: Vec<_> = sent
            .iter()
            .filter(|r| matches!(r, DaemonReq::FetchLibrary { filter, .. } if filter.is_empty()))
            .collect();
        assert_eq!(fetches.len(), 1, "{sent:?}");
    }

    #[test]
    fn escape_clears_an_applied_filter_before_leaving_peek() {
        let mut rig = Rig::in_library(40);
        rig.app.search_bar.edit = rune::TextEdit::new("blade");
        rig.app.search_bar.open = false;
        rig.app.peek_focus = true;
        rig.esc();
        assert!(rig.app.search_bar.query().is_empty());
        assert!(!rig.app.peek_focus);
        assert_eq!(rig.app.route, Route::Library("lib-movies".into()));
    }

    #[test]
    fn slash_takes_the_keyboard_out_of_peek() {
        let mut rig = Rig::in_library(40);
        rig.app.peek_focus = true;
        rig.keys("/");
        assert!(rig.app.search_bar.open && !rig.app.peek_focus);
    }

    // ---- Chrome ----

    #[test]
    fn footer_names_what_enter_does_and_never_says_play_twice() {
        let mut rig = Rig::new();
        let enter = |app: &App| {
            let hints = footer_actions(app);
            let find = |key| hints.iter().find(|h| h.0 == key).map(|h| h.1);
            (find("Enter").unwrap(), find("Space"))
        };
        assert_eq!(enter(&rig.app), ("play", None));
        let hero = rig.app.home.as_mut().unwrap().hero.as_mut().unwrap();
        (hero.position_secs, hero.runtime_secs) = (1200.0, 5400.0);
        assert_eq!(enter(&rig.app), ("resume", None));
        for verb in ["open details", "queue", "download"] {
            rig.keys("l");
            assert_eq!(enter(&rig.app), (verb, Some("play")));
        }
        rig.keys("j");
        assert_eq!(enter(&rig.app), ("open", Some("play")));
        rig.app.home_shelf = 0;
        rig.app.playback.active = true;
        assert_eq!(enter(&rig.app).1, Some("pause / resume"));
    }

    #[test]
    fn empty_lists_do_not_advertise_play() {
        let mut app = Rig::new().app;
        for route in [Route::Queue, Route::Downloads] {
            app.navigate(route);
            assert!(!footer_actions(&app).contains(&("Enter", "play")));
        }
    }

    #[test]
    fn footer_offers_peek_only_where_it_fits() {
        let mut rig = Rig::in_library(4);
        let offered = |app: &App| footer_actions(app).iter().any(|h| h.0 == "V");
        assert!(offered(&rig.app));
        rig.app.win_w = 960.0;
        assert!(!offered(&rig.app));
    }

    #[test]
    fn sidebar_steps_with_the_window_but_keeps_a_dragged_width() {
        let mut app = App::new();
        for (win_w, sheet_left) in [
            (1360.0, 232.0),
            (1199.0, 210.0),
            (1040.0, 210.0),
            (1039.0, 188.0),
            (1200.0, 232.0),
        ] {
            fit_sidebar(&mut app, win_w);
            assert_eq!(app.sidebar.width + PANEL_INSET, sheet_left, "at {win_w}");
        }
        app.sidebar.set_width(300.0);
        assert!(!fit_sidebar(&mut app, 1000.0));
        assert_eq!(app.sidebar.width, 300.0);
    }

    // ---- Detail ----

    #[test]
    fn detail_actions_run_the_highlighted_button() {
        let mut rig = Rig::on_series();
        rig.enter();
        assert_eq!(rig.played(), ["s1e2"], "Play resolves the next episode");
        rig.keys("l").enter();
        assert!(matches!(&rig.requests()[..], [DaemonReq::QueueAdd(id)] if id == "s1e2"));
        rig.keys("ll").enter();
        assert!(matches!(
            &rig.requests()[..],
            [DaemonReq::SetPlayed { item_id, played: true }] if item_id == "show"
        ));
        rig.keys("lll").enter();
        assert!(matches!(rig.app.dialog, Some(Dialog::Identify { .. })));
    }

    #[test]
    fn series_request_seasons_is_the_last_keyboard_action() {
        let mut rig = Rig::on_series();
        assert_eq!(rig.app.detail_action_count(), 5);
        rig.app
            .detail
            .as_mut()
            .unwrap()
            .item
            .provider_ids
            .insert("Tmdb".into(), "123".into());
        rig.keys("llllll");
        assert_eq!(rig.app.detail_action_btn, 5);
        assert!(footer_actions(&rig.app).contains(&("Enter", "request seasons")));
        rig.keys("h");
        assert_eq!(rig.app.detail_action_btn, 4);
        rig.keys("l").enter();
        assert!(
            matches!(&rig.app.dialog, Some(Dialog::SeerrRequest { media_type, tmdb_id: 123 }) if media_type == "tv")
        );
    }

    #[test]
    fn detail_j_enters_episodes_and_k_returns_to_the_actions() {
        let mut rig = Rig::on_series();
        rig.app.detail_season = 0;
        rig.app.detail_ep_selected = 0;
        rig.keys("j").enter();
        assert_eq!(rig.played(), ["s1e1"]);
        rig.keys("j").enter();
        assert_eq!(rig.played(), ["s1e2"]);
        rig.keys("kk");
        assert!(rig.app.detail_actions_focus);
        let (scroller, _, y) = rig
            .app
            .scroll_target_pending
            .clone()
            .expect("scroll target");
        assert_eq!((scroller.as_str(), y), ("detail-scroll", 0.0));
    }

    #[test]
    fn brackets_change_season_and_clamp() {
        let mut rig = Rig::on_series();
        rig.app.detail_season = 0;
        rig.keys("]]");
        assert_eq!((rig.app.detail_season, rig.app.detail_ep_selected), (1, 0));
        rig.enter();
        assert_eq!(rig.played(), ["s2e1"]);
        rig.keys("[[");
        assert_eq!(rig.app.detail_season, 0);
    }

    #[test]
    fn stale_detail_payload_takes_no_actions() {
        let mut rig = Rig::on_series();
        rig.app.route = Route::Detail("another".into());
        for ev in [key(Key::Enter), key(Key::Text("q".into()))] {
            assert!(!rig.press(ev));
        }
        assert!(rig.requests().is_empty());
    }

    #[test]
    fn detail_person_detail_stack_unwinds_one_page_per_escape() {
        let mut rig = Rig::in_library(4);
        let pages = [
            Route::Detail("m1".into()),
            Route::Person("Stephen Chow".into()),
            Route::Detail("m2".into()),
        ];
        for page in &pages {
            rig.app.navigate(page.clone());
        }
        rig.esc();
        assert_eq!(rig.app.route, pages[1]);
        rig.esc();
        assert_eq!(rig.app.route, pages[0]);
        assert!(rig.press(key(Key::Backspace)));
        assert_eq!(rig.app.route, Route::Library("lib-movies".into()));
    }

    fn intro_segment() -> runefin_core::models::MediaSegment {
        runefin_core::models::MediaSegment {
            id: "intro-1".into(),
            kind: "Intro".into(),
            start_secs: 0.0,
            end_secs: 90.0,
            source: "jellyfin".into(),
        }
    }

    #[test]
    fn backspace_undoes_a_skip_and_suppresses_auto_skip() {
        let seg = intro_segment();
        let mut rig = Rig::in_player();
        rig.app.config.playback.auto_skip_intro = true;
        rig.app.active_segments.push(seg.clone());
        rig.app.playback.position_secs = 20.0;

        assert!(rig.app.auto_skip_segment(&seg, 20.0, &mut rig.tx));
        assert_eq!(rig.app.seek_cmds, vec![90.0]);
        assert_eq!(
            rig.app.last_skip_undo.as_ref().map(|u| u.from_secs),
            Some(20.0)
        );
        assert_eq!(rig.app.toasts.len(), 1, "skip toast offers undo");

        rig.app.playback.position_secs = 90.0;
        assert!(rig.press(key(Key::Backspace)));
        assert_eq!(rig.app.seek_cmds, vec![90.0, 20.0]);
        assert!(rig.app.suppressed_segments.contains("intro-1"));
        assert!(rig.app.last_skip_undo.is_none());
        assert!(rig.app.last_skipped_seg_id.is_none());
        assert!(
            !rig.app.auto_skip_segment(&seg, 20.0, &mut rig.tx),
            "undone segment stays put"
        );
        assert_eq!(rig.app.seek_cmds, vec![90.0, 20.0]);

        // Manual skips record the same undo.
        let mut rig = Rig::in_player();
        rig.app.active_segments.push(seg.clone());
        rig.app.playback.position_secs = 15.0;
        rig.app.skip_active_segment(&mut rig.tx);
        assert_eq!(rig.app.seek_cmds, vec![90.0]);
        assert!(rig.press(key(Key::Backspace)));
        assert_eq!(rig.app.seek_cmds, vec![90.0, 15.0]);
        assert!(rig.app.suppressed_segments.contains("intro-1"));
    }

    #[test]
    fn escape_leaves_the_player_and_expired_undo_falls_through() {
        let seg = intro_segment();
        let mut rig = Rig::in_player();
        rig.app.config.playback.auto_skip_intro = true;
        rig.app.active_segments.push(seg.clone());
        rig.app.playback.position_secs = 20.0;
        assert!(rig.app.auto_skip_segment(&seg, 20.0, &mut rig.tx));
        rig.app.playback.position_secs = 90.0;
        rig.esc();
        assert_ne!(rig.app.route, Route::Player);
        assert_eq!(rig.app.seek_cmds, vec![90.0], "Escape never undoes");

        let mut rig = Rig::in_player();
        rig.app.last_skip_undo = Some(crate::state::SkipUndo {
            item_id: "kfh".into(),
            segment_id: "intro-1".into(),
            kind: "Intro".into(),
            from_secs: 20.0,
            at: std::time::Instant::now() - std::time::Duration::from_secs(16),
        });
        assert!(rig.press(key(Key::Backspace)));
        assert_ne!(rig.app.route, Route::Player, "expired undo steps back");
        assert!(rig.app.seek_cmds.is_empty());
        assert!(!rig.app.suppressed_segments.contains("intro-1"));

        let mut rig = Rig::in_player();
        rig.app.last_skip_undo = Some(crate::state::SkipUndo {
            item_id: "another-title".into(),
            segment_id: "intro-1".into(),
            kind: "Intro".into(),
            from_secs: 20.0,
            at: std::time::Instant::now(),
        });
        assert!(!rig.app.undo_last_skip(&mut rig.tx));
        assert!(rig.app.seek_cmds.is_empty());
        assert!(rig.app.suppressed_segments.is_empty());
    }

    #[test]
    fn backspace_closes_an_open_panel_before_undoing_a_skip() {
        let mut rig = Rig::in_player();
        rig.app.last_skip_undo = Some(crate::state::SkipUndo {
            item_id: "kfh".into(),
            segment_id: "intro-1".into(),
            kind: "Intro".into(),
            from_secs: 20.0,
            at: std::time::Instant::now(),
        });
        rig.app.player_popover = PlayerPopover::Tracks;
        assert!(rig.press(key(Key::Backspace)));
        assert_eq!(rig.app.player_popover, PlayerPopover::None);
        assert!(rig.app.last_skip_undo.is_some());
        assert!(rig.app.seek_cmds.is_empty());

        assert!(rig.press(key(Key::Backspace)));
        assert_eq!(rig.app.seek_cmds, vec![20.0]);
        assert!(rig.app.last_skip_undo.is_none());
        assert!(rig.app.suppressed_segments.contains("intro-1"));
    }

    // ---- Global ----

    #[test]
    fn every_chord_suffix_reaches_its_route() {
        for (suffix, route) in [
            ("r", Route::Discover),
            ("m", Route::Library("lib-movies".into())),
            ("s", Route::Library("lib-shows".into())),
            ("q", Route::Queue),
            ("d", Route::Downloads),
            ("p", Route::SyncPlay),
            ("a", Route::Admin(AdminTab::DailyOps)),
            (",", Route::Settings),
        ] {
            let mut rig = Rig::new();
            rig.keys("g").keys(suffix);
            assert_eq!(rig.app.route, route);
            assert!(!rig.app.chord.active);
            rig.keys("gh");
            assert_eq!(rig.app.route, Route::Home);
        }
    }

    #[test]
    fn chord_cancels_without_leaking_its_suffix() {
        let mut rig = Rig::new();
        rig.keys("g").esc();
        assert!(!rig.app.chord.active);
        let dark = rig.app.dark;
        rig.keys("gt");
        assert_eq!(
            rig.app.dark, dark,
            "unknown suffix must not run its own action"
        );
        rig.keys("g");
        assert!(rig.press(key(Key::Down)));
        assert_eq!(rig.app.home_shelf, 1, "an arrow drops the chord and moves");
        rig.keys("g");
        rig.press(cmd_key('k'));
        rig.press(cmd_key('k'));
        assert!(!rig.app.chord.active);
    }

    #[test]
    fn command_palette_toggles_but_never_stacks_on_a_sheet() {
        let mut rig = Rig::new();
        assert!(rig.press(cmd_key('k')));
        assert!(rig.app.palette.is_open());
        assert!(rig.press(cmd_key('k')));
        assert!(!rig.app.palette.is_open());
        rig.keys("?");
        assert_eq!(rig.app.dialog, Some(Dialog::Shortcuts));
        assert!(rig.press(cmd_key('k')));
        assert!(!rig.app.palette.is_open());
        assert!(!rig.press(key(Key::Escape)), "the sheet closes itself");
    }

    #[test]
    fn caps_lock_works_and_shift_does_not() {
        let mut rig = Rig::new();
        assert!(rig.press(key(Key::Text("J".into()))));
        assert_eq!(rig.app.home_shelf, 1);
        let mut ev = key(Key::Text("J".into()));
        ev.mods.shift = true;
        assert!(!rig.press(ev));
        let mut ev = key(Key::Text("j".into()));
        ev.mods.alt = true;
        assert!(!rig.press(ev));
        assert_eq!(rig.app.home_shelf, 1);
    }

    #[test]
    fn admin_brackets_wrap_without_growing_history() {
        let mut rig = Rig::new();
        rig.keys("ga[");
        assert_eq!(rig.app.route, Route::Admin(AdminTab::Logs));
        rig.keys("]]");
        assert_eq!(rig.app.route, Route::Admin(AdminTab::Users));
        rig.esc();
        assert_eq!(rig.app.route, Route::Home);
    }

    // ---- Cinema ----

    #[test]
    fn popovers_toggle_replace_and_close_before_pip() {
        let mut rig = Rig::in_player();
        for (k, popover) in [
            ("u", PlayerPopover::Tracks),
            ("o", PlayerPopover::AudioOutput),
            ("r", PlayerPopover::Speed),
            ("v", PlayerPopover::Video),
            ("c", PlayerPopover::Chapters),
        ] {
            rig.keys(k);
            assert_eq!(rig.app.player_popover, popover);
        }
        rig.keys("c");
        assert_eq!(rig.app.player_popover, PlayerPopover::None);
        rig.keys("u").esc();
        assert_eq!(rig.app.player_popover, PlayerPopover::None);
        assert_eq!(rig.app.route, Route::Player);
        // Default: leaving player via Esc stops playback instead of popping up PiP.
        rig.esc();
        assert_eq!(rig.app.route, Route::Home);
        assert!(!rig.app.pip_mode);
        assert!(!rig.app.playback.active);

        // With `pip_on_leave` enabled, Esc docks into corner PiP.
        let mut rig_pip = Rig::in_player();
        rig_pip.app.config.playback.pip_on_leave = true;
        rig_pip.esc();
        assert_eq!(rig_pip.app.route, Route::Home);
        assert!(rig_pip.app.pip_mode);
        assert!(rig_pip.app.playback.active);
    }

    #[test]
    fn p_goes_to_pip_and_back() {
        let mut rig = Rig::in_player();
        assert!(!rig.app.config.playback.pip_on_leave);
        rig.keys("p");
        assert_eq!(rig.app.route, Route::Home);
        assert!(rig.app.pip_mode);
        assert!(rig.app.playback.active);
        rig.keys("p");
        assert_eq!(rig.app.route, Route::Player);
        assert!(!rig.app.pip_mode);
    }

    #[test]
    fn volume_steps_by_five_and_clamps() {
        let mut rig = Rig::in_player();
        rig.app.playback.volume = 145.0;
        assert!(rig.press(key(Key::Up)));
        assert!(rig.press(key(Key::Up)));
        assert_eq!(rig.app.playback.volume, 150.0);
        rig.app.playback.volume = 3.0;
        assert!(rig.press(key(Key::Down)));
        assert_eq!(rig.app.playback.volume, 0.0);
    }

    #[test]
    fn arrows_inside_a_popover_leave_volume_alone() {
        let mut rig = Rig::in_player();
        rig.keys("u");
        let before = rig.app.playback.volume;
        assert!(rig.press(key(Key::Down)));
        assert_eq!(rig.app.playback.volume, before);
    }

    #[test]
    fn subtitle_delay_steps_round_and_save_once() {
        let mut rig = Rig::in_player();
        rig.keys("xxx");
        assert_eq!(rig.app.playback.sub_delay_secs, 0.3);
        assert_eq!(rig.requests().len(), 3);
        rig.keys("z");
        assert!(matches!(
            &rig.requests()[..],
            [DaemonReq::SaveSubDelay { delay_secs, .. }] if *delay_secs == 0.2
        ));
    }

    #[test]
    fn clip_needs_a_start_and_a_later_end() {
        let mut rig = Rig::in_player();
        let clips = |rig: &Rig| {
            rig.requests()
                .into_iter()
                .filter_map(|r| match r {
                    DaemonReq::ExportClip(c) => Some((c.start_secs, c.end_secs, c.upload_zipline)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        rig.keys("]");
        assert!(clips(&rig).is_empty());
        rig.app.playback.position_secs = 10.0;
        rig.keys("[]");
        assert!(clips(&rig).is_empty());
        rig.app.playback.position_secs = 14.0;
        rig.keys("]");
        assert_eq!(clips(&rig), [(10.0, 14.0, true)]);
    }

    #[test]
    fn i_toggles_stats_and_browse_keys_stay_out_of_the_cinema() {
        let mut rig = Rig::in_player();
        rig.keys("i");
        assert!(rig.app.stats_for_nerds);
        for k in ["d", "q", "g"] {
            assert!(!rig.press(key(Key::Text(k.into()))), "{k} leaked");
        }
        rig.keys(",");
        assert_eq!(rig.app.route, Route::Player, "comma steps a frame here");
        assert!(rig.requests().is_empty());
    }

    #[test]
    fn v_opens_the_video_popover_only_in_the_cinema() {
        let mut rig = Rig::in_player();
        rig.keys("v");
        assert_eq!(rig.app.player_popover, PlayerPopover::Video);
        rig.keys("v");
        assert_eq!(rig.app.player_popover, PlayerPopover::None);
        let mut rig = Rig::in_library(4);
        let was = rig.app.peek_open;
        rig.keys("v");
        assert_eq!(rig.app.peek_open, !was);
        assert_eq!(rig.app.player_popover, PlayerPopover::None);
    }

    #[test]
    fn player_f_stays_fullscreen_and_never_favorites() {
        let mut rig = Rig::in_player();
        assert!(rig.press(key(Key::Text("f".into()))));
        assert_eq!(rig.app.route, Route::Player);
        assert_eq!(rig.app.player_popover, PlayerPopover::None);
        assert!(
            !rig.requests()
                .iter()
                .any(|r| matches!(r, DaemonReq::SetFavorite { .. }))
        );
    }

    #[test]
    fn line_rewind_does_not_show_the_line_being_left() {
        let mut rig = Rig::in_player();
        rig.app.playback.active_sub_text = "the line being left".into();
        rig.keys("a");
        let (shown, _) = rig.app.rewind_cue_banner.clone().expect("banner");
        assert_ne!(shown, "the line being left");
    }

    // ---- Through Rune: focus, blur and rendering ----

    type Rt = rune::Runtime<App>;

    fn window(app: App) -> Rt {
        window_at(app, (1360.0, 860.0))
    }

    fn window_at(app: App, size: (f32, f32)) -> Rt {
        let mut app = Some(app);
        let cell = std::cell::RefCell::new(app.take());
        let spec = AppSpec {
            fonts: fonts::FONTS,
            families: fonts::FAMILIES,
            on_key: Some(on_key),
            ..AppSpec::new("runefin-test", size, App::new, view)
        };
        let mut rt = rune::App::new(spec).headless_runtime(size, rune::Env::new(true, 1.0));
        rt.state = cell.borrow_mut().take().unwrap();
        rt.update(|_, _| {});
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut Rt) {
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn tap(rt: &mut Rt, k: Key) {
        rt.key(key(k));
        settle(rt);
    }

    /// `[x, y, w, h]` of the element keyed `key`.
    fn rect(rt: &Rt, key: &str) -> [f32; 4] {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("{key} not mounted"))
            .rect
    }

    #[test]
    fn rendered_escape_returns_to_create_key_after_click() {
        let mut rig = Rig::new();
        rig.app.route = Route::Admin(AdminTab::KeysPlugins);
        rig.app.admin = Some(runefin_core::models::AdminOverview {
            server: Default::default(),
            sessions: vec![],
            transcoding_count: 0,
            libraries: vec![],
            users: vec![],
            tasks: vec![],
            plugins: vec![],
            api_keys: vec![],
            logs: vec![],
        });
        let mut rt = window(rig.app);
        rt.click("admin-new-key");
        settle(&mut rt);
        assert_eq!(rt.state.dialog, Some(Dialog::CreateApiKey));
        tap(&mut rt, Key::Escape);
        assert!(rt.state.dialog.is_none());
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.focused && e.key.as_deref() == Some("admin-new-key"))
        );
    }

    #[test]
    fn rendered_minimum_window_keeps_admin_commands_and_settings_in_reach() {
        for size in [(760.0, 520.0), (839.0, 600.0)] {
            let mut app = Rig::new().app;
            let mut youtube = library("yt", "YouTube", "videos");
            youtube.is_youtube = true;
            app.home.as_mut().unwrap().libraries.push(youtube);
            let mut rt = window_at(app, size);
            let [px, _, pw, _] = rect(&rt, "nav-places");
            let mut left = px + pw;
            for key in [
                "nav-downloads",
                "nav-syncplay",
                "nav-admin",
                "nav-cmd",
                "nav-settings",
            ] {
                let [x, y, w, h] = rect(&rt, key);
                assert!(x >= left && w > 0.0, "{key} overlaps at {size:?}");
                assert!(x + w <= size.0 && y >= 0.0 && y + h < 60.0, "{key} cut off");
                left = x + w;
            }
            settle(&mut rt);
        }
    }

    #[test]
    fn rendered_sheet_starts_where_the_sidebar_tier_says() {
        for (win_w, left) in [(1360.0, 232.0), (1100.0, 210.0), (960.0, 188.0)] {
            let mut rt = window_at(Rig::new().app, (win_w, 700.0));
            for _ in 0..60 {
                rt.frame(1.0 / 60.0);
            }
            assert_eq!(rect(&rt, "sheet")[0], left, "at {win_w}");
            assert_eq!(rect(&rt, "sheet"), rect(&rt, "sheet-rim"));
        }
    }

    #[test]
    fn rendered_toast_stays_clear_of_the_player_controls() {
        for size in [(1360.0, 860.0), (760.0, 520.0)] {
            let mut rt = window_at(Rig::in_player().app, size);
            rt.update(|s, tx| s.toast("subtitle delay +0.1s", None, tx));
            settle(&mut rt);
            let [x, y, w, h] = rect(&rt, "toast-region");
            let hud = rect(&rt, "hud-bottom");
            assert!(
                y >= 60.0 && y + h <= hud[1],
                "over the transport at {size:?}"
            );
            assert!(x >= 0.0 && x + w <= size.0);
        }
    }

    #[test]
    fn rendered_home_l_enter_opens_details() {
        let mut rt = window(Rig::new().app);
        tap(&mut rt, Key::Text("l".into()));
        tap(&mut rt, Key::Enter);
        assert_eq!(rt.state.route, Route::Detail("kfh".into()));
    }

    #[test]
    fn rendered_cursor_beats_a_control_left_focused() {
        let mut rt = window(Rig::new().app);
        rt.update(|_, tx| tx.focus("nav-queue", true));
        settle(&mut rt);
        assert!(rt.has_focus());
        tap(&mut rt, Key::Text("l".into()));
        assert!(!rt.has_focus());
        tap(&mut rt, Key::Enter);
        assert_eq!(rt.state.route, Route::Detail("kfh".into()));
    }

    #[test]
    fn rendered_library_filter_keeps_typing_and_escape_leaves_it() {
        let rig = Rig::in_library(12);
        let mut rt = window(rig.app);
        tap(&mut rt, Key::Text("/".into()));
        for c in ["g", "t", "q", " ", "j", "f", "v"] {
            tap(&mut rt, Key::Text(c.into()));
        }
        assert_eq!(rt.state.search_bar.edit.text, "gtq jfv");
        assert_eq!(rt.state.lib_selected, 0);
        assert!(!rt.state.chord.active);
        tap(&mut rt, Key::Enter);
        assert_eq!(rt.state.search_bar.query(), "gtq jfv");
        tap(&mut rt, Key::Text("l".into()));
        assert_eq!(rt.state.lib_selected, 1, "keys work with a filter applied");
        tap(&mut rt, Key::Escape);
        assert!(!rt.state.search_bar.is_active());
    }

    #[test]
    fn rendered_compact_palette_wrap_keeps_shortcuts_and_footer_visible() {
        let mut rt = window_at(Rig::new().app, (760.0, 520.0));
        rt.key(cmd_key('k'));
        settle(&mut rt);
        tap(&mut rt, Key::Up);
        let items = commands::items(&rt.state);
        let hits = rt.state.palette.hits(&items);
        let selected = rt.state.palette.selected(hits.len()).unwrap();
        assert_eq!(items[hits[selected].item].id, "act:shortcuts");
        let [_, top, _, height] = rect(&rt, "palette-scroll");
        let [_, y, _, h] = rect(&rt, "palette-row-act:shortcuts");
        let [_, foot, _, fh] = rect(&rt, "palette-foot");
        assert_eq!(h, rune_ui::palette::ROW_H);
        assert_eq!(fh, 38.0);
        assert!(
            top >= 0.0 && y >= top && y + h <= top + height,
            "{top} {height} {y} {h}"
        );
        assert!(foot >= top + height && foot + fh <= 496.0, "{foot} {fh}");
    }

    #[test]
    fn rendered_palette_series_reentry_starts_on_resume() {
        let mut rig = Rig::on_series();
        rig.keys("jj");
        assert!(!rig.app.detail_actions_focus);
        rig.app.navigate(Route::Home);
        rig.app.search_local = vec![item("show", "Frieren", "Series")];
        let mut rt = window(rig.app);
        rt.key(cmd_key('k'));
        settle(&mut rt);
        rt.key(key(Key::Text("frieren".into())));
        tap(&mut rt, Key::Enter);
        assert_eq!(rt.state.route, Route::Detail("show".into()));
        assert!(rt.state.detail_actions_focus);
        assert_eq!(rt.state.detail_action_btn, 0);
        assert_eq!(rt.state.detail_ep_selected, 1);
        let [x, y, w, h] = rect(&rt, "det-play");
        let [left, top, width, height] = rect(&rt, "det-action-focus");
        assert!(left <= x && top <= y && left + width >= x + w && top + height >= y + h);
    }

    #[test]
    fn rendered_palette_escape_does_not_leave_space_on_a_button() {
        let rig = Rig::new();
        let mut rt = window(rig.app);
        rt.key(cmd_key('k'));
        settle(&mut rt);
        assert!(rt.state.palette.is_open());
        tap(&mut rt, Key::Escape);
        assert!(!rt.state.palette.is_open());
        tap(&mut rt, Key::Text(" ".into()));
        assert!(!rt.state.palette.is_open());
        assert!(
            rig.sent.try_iter().any(
                |r| matches!(r, DaemonReq::DecideTracksAndPlay { item_id, .. } if item_id == "kfh")
            ),
            "Space plays the hero"
        );
    }

    #[test]
    fn rendered_settings_j_walks_controls() {
        let mut rig = Rig::new();
        rig.app.navigate(Route::Settings);
        let mut rt = window(rig.app);
        tap(&mut rt, Key::Text("j".into()));
        assert!(rt.has_focus());
        assert_eq!(rt.state.route, Route::Settings);
    }

    #[test]
    fn rendered_player_space_ignores_the_focused_stop_button() {
        let rig = Rig::in_player();
        let mut rt = window(rig.app);
        rt.update(|_, tx| tx.focus("hud-stop", true));
        settle(&mut rt);
        assert!(rt.has_focus());
        tap(&mut rt, Key::Text(" ".into()));
        assert_eq!(rt.state.route, Route::Player);
        assert!(rt.state.active_item.is_some());
    }

    #[test]
    fn rendered_filmography_walks_plays_and_opens() {
        let mut rig = Rig::new();
        rig.app.navigate(Route::Person("Stephen Chow".into()));
        rig.app.person = Some(PersonPayload {
            name: "Stephen Chow".into(),
            items: movies(12),
        });
        let cols = rig.app.compute_lib_cols(false);
        rig.requests();
        let Rig { app, sent, .. } = rig;
        let mut rt = window(app);
        for k in ["j", "l", "j"] {
            tap(&mut rt, Key::Text(k.into()));
        }
        let at = format!("m{}", cols + 1);
        tap(&mut rt, Key::Text(" ".into()));
        assert!(
            sent.try_iter().any(
                |r| matches!(r, DaemonReq::DecideTracksAndPlay { item_id, .. } if item_id == at)
            ),
            "Space plays the focused card"
        );
        assert!(matches!(rt.state.route, Route::Person(_)));
        tap(&mut rt, Key::Enter);
        assert_eq!(rt.state.route, Route::Detail(at));
    }

    #[test]
    fn rendered_popover_arrows_focus_a_row() {
        let mut rt = window(Rig::in_player().app);
        tap(&mut rt, Key::Text("r".into()));
        assert_eq!(rt.state.player_popover, PlayerPopover::Speed);
        tap(&mut rt, Key::Down);
        assert!(rt.has_focus(), "a speed row takes the cursor");
        tap(&mut rt, Key::Escape);
        assert_eq!(rt.state.player_popover, PlayerPopover::None);
        assert_eq!(rt.state.route, Route::Player);
        assert!(!rt.has_focus());
    }

    #[test]
    fn grid_steps_stay_in_bounds() {
        for len in [1, 4, 5, 6, 11] {
            for at in 0..len {
                for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                    let next = grid_step(at, len, 5, dx, dy);
                    assert!(next < len);
                    assert!(dx == 0 || next / 5 == at / 5, "spilled to another row");
                }
            }
        }
        assert_eq!(grid_step(4, 7, 5, 0, 1), 6, "short row takes its last card");
    }

    // ---- Palette ----

    #[test]
    fn metadata_hits_survive_the_palette_ranker_in_daemon_order() {
        let mut rig = Rig::new();
        rig.app.palette.open();
        rig.app.palette.set_query("denis villeneuve");
        rig.app.search_local = vec![item("a", "Arrival", "Movie"), item("b", "Sicario", "Movie")];
        let items = commands::items(&rig.app);
        let ids: Vec<_> = rig
            .app
            .palette
            .hits(&items)
            .iter()
            .map(|h| items[h.item].id.clone())
            .collect();
        assert_eq!(ids[..2], ["open:a", "open:b"]);
        assert!(!ids.iter().any(|id| id.starts_with("play:")));
        commands::run(&mut rig.app, &ids[0], &mut rig.tx);
        assert_eq!(rig.app.route, Route::Detail("a".into()));
    }

    // ---- Discover ----

    #[test]
    fn chord_r_opens_discover_and_keeps_the_tab_switch_off_history() {
        let mut rig = Rig::new();
        rig.keys("gr");
        assert_eq!(rig.app.route, Route::Discover);
        assert_eq!(rig.app.discover.tab, DiscoverTab::Discover);
        let depth = rig.app.route_history.len();
        rig.app.set_discover_tab(DiscoverTab::Requests);
        rig.keys("gr");
        assert_eq!(rig.app.discover.tab, DiscoverTab::Discover);
        assert_eq!(rig.app.route_history.len(), depth);
    }

    #[test]
    fn discover_brackets_choose_a_tab_in_place() {
        let mut rig = Rig::new();
        rig.keys("gr");
        let depth = rig.app.route_history.len();
        rig.keys("]");
        assert_eq!(rig.app.discover.tab, DiscoverTab::Requests);
        assert_eq!(rig.app.route, Route::Discover);
        rig.keys("]");
        assert_eq!(rig.app.discover.tab, DiscoverTab::Requests, "no wrap");
        rig.keys("[");
        assert_eq!(rig.app.discover.tab, DiscoverTab::Discover);
        assert_eq!(rig.app.route_history.len(), depth);
    }

    #[test]
    fn discover_slash_clears_peek_and_focuses_search_from_either_tab() {
        let mut rig = Rig::new();
        rig.keys("gr]");
        rig.app.discover.peek_open = true;
        rig.keys("/");
        assert_eq!(rig.app.discover.tab, DiscoverTab::Discover);
        assert!(!rig.app.discover.peek_open);
        assert!(rig.app.discover.search.open);
        assert!(
            matches!(rig.app.discover.focus, DiscoverFocus::Grid),
            "search focus replaces the grid focus without leaving Peek armed"
        );
    }

    #[test]
    fn rendered_discover_slash_mounts_and_focuses_the_search_field() {
        let rig = Rig::new();
        let mut rt = window(rig.app);
        tap(&mut rt, Key::Text("g".into()));
        tap(&mut rt, Key::Text("r".into()));
        tap(&mut rt, Key::Text("]".into()));
        tap(&mut rt, Key::Text("/".into()));
        assert!(rt.state.discover.search.open);
        let focused = rt
            .elements()
            .iter()
            .find(|e| e.focused)
            .and_then(|e| e.key.clone());
        assert_eq!(focused.as_deref(), Some("disc-search-input"));
        tap(&mut rt, Key::Text("dune".into()));
        tap(&mut rt, Key::Down);
        assert_eq!(rt.state.discover.search_query_sent, "dune");
        assert!(!rt.state.discover.search.open);
        rt.update(|app, _| app.open_seerr_request_sheet("movie", 11));
        settle(&mut rt);
        tap(&mut rt, Key::Escape);
        assert!(rt.state.dialog.is_none());
        assert_eq!(rt.state.discover.search.query(), "dune");
        tap(&mut rt, Key::Escape);
        assert_eq!(rt.state.discover.search.query(), "");
        assert_eq!(rt.state.route, Route::Discover);
    }

    #[test]
    fn discover_escape_peels_peek_then_search_then_back() {
        let mut rig = Rig::new();
        rig.keys("gr");
        rig.app.discover.search.edit = rune::TextEdit::new("dune");
        rig.app.commit_discover_search();
        rig.app.discover.search_results = [11, 12]
            .map(|id| runefin_core::models::SeerrSearchResult {
                id,
                media_type: "movie".into(),
                title: "Dune".into(),
                ..Default::default()
            })
            .into();
        rig.app.discover.grid_selected = 1;
        rig.app.toggle_discover_peek();
        assert!(rig.app.discover.peek_open);
        rig.app.show_discover_peek_subject("movie", 13);
        rig.esc();
        assert_eq!(rig.app.discover.peek_subject, Some(("movie".into(), 12)));
        assert!(rig.app.discover.peek_open);
        rig.esc();
        assert!(!rig.app.discover.peek_open);
        assert_eq!(rig.app.discover.focus, DiscoverFocus::Grid);
        assert_eq!(rig.app.discover.search.query(), "dune");
        assert_eq!(rig.app.discover.grid_selected, 1);
        rig.esc();
        assert_eq!(rig.app.discover.search.query(), "");
        assert_eq!(rig.app.route, Route::Discover);
        rig.esc();
        assert_eq!(rig.app.route, Route::Home);
    }

    #[test]
    fn rendered_discover_peek_returns_to_the_same_search_card_position() {
        use crate::client::DaemonResp;
        for size in [(760., 520.), (1440., 900.)] {
            let mut rig = Rig::new();
            let (reply, rx) = mpsc::channel();
            rig.app.bridge.as_mut().unwrap().rx = rx;
            let hit = runefin_core::models::SeerrSearchResult {
                id: 149,
                media_type: "movie".into(),
                title: "Akira".into(),
                ..Default::default()
            };
            let card = state::discover_result_card_key(&hit, "card");
            let mut rt = window_at(rig.app, size);
            rt.poll = Some(poll);
            for text in ["g", "r", "/", "akira"] {
                tap(&mut rt, Key::Text(text.into()));
            }
            tap(&mut rt, Key::Enter);
            let generation = rt.state.discover.search_gen;
            reply
                .send(DaemonResp::SeerrLocal {
                    r#gen: generation,
                    local: movies(19),
                })
                .unwrap();
            settle(&mut rt);
            reply
                .send(DaemonResp::SeerrSearch {
                    r#gen: generation,
                    result: Ok(vec![hit]),
                })
                .unwrap();
            for _ in 0..90 {
                rt.frame(1. / 60.);
            }
            assert_eq!(rt.state.discover.grid_selected, 19);
            let before = rect(&rt, &card);
            assert!(before[1] < size.1, "{before:?} at {size:?}");
            let hints = footer_actions(&rt.state);
            assert!(hints.contains(&("H J K L", "move")));
            assert!(hints.contains(&("Esc", "back")));
            assert!(hints.contains(&("Enter", "review request")));
            tap(&mut rt, Key::Text("v".into()));
            assert!(rt.state.discover.peek_open);
            tap(&mut rt, Key::Escape);
            for _ in 0..90 {
                rt.frame(1. / 60.);
            }
            assert_eq!(rect(&rt, &card), before, "{size:?}");
            tap(&mut rt, Key::Enter);
            assert!(matches!(
                rt.state.dialog,
                Some(Dialog::SeerrRequest { tmdb_id: 149, .. })
            ));
        }
    }

    #[test]
    fn discover_v_requires_a_resolvable_subject_for_local_credit_hits() {
        let mut rig = Rig::new();
        rig.keys("gr");
        rig.keys("v");
        assert!(!rig.app.discover.peek_open);
        rig.app.discover.search.edit = rune::TextEdit::new("akira");
        rig.app.commit_discover_search();
        rig.app.discover.search_local = vec![item("ran", "Ran", "Movie")];
        rig.keys("v");
        assert!(!rig.app.discover.peek_open);
        assert_eq!(rig.app.discover.focus, DiscoverFocus::Grid);
        assert!(!rig.app.discover_can_peek());
        rig.app.discover.search_local[0]
            .provider_ids
            .insert("Tmdb".into(), "11645".into());
        rig.keys("v");
        assert!(rig.app.discover.peek_open);
        assert_eq!(rig.app.discover.peek_subject, Some(("movie".into(), 11645)));
        rig.keys("v");
        assert!(!rig.app.discover.peek_open);
    }

    #[test]
    fn discover_footer_names_the_live_tab_actions() {
        let mut rig = Rig::new();
        rig.keys("gr");
        let hints = footer_actions(&rig.app);
        assert!(hints.iter().any(|h| h.0 == "/"), "{hints:?}");
        assert!(!hints.iter().any(|h| h.0 == "V"), "{hints:?}");
        assert!(hints.iter().any(|h| h.0 == "[ ]"), "{hints:?}");
        rig.keys("]");
        assert!(!footer_actions(&rig.app).iter().any(|h| h.0 == "Space"));
        rig.app
            .discover
            .requests
            .push(runefin_core::models::SeerrRequestItem {
                id: 3,
                media_type: "movie".into(),
                tmdb_id: 11,
                ..Default::default()
            });
        let hints = footer_actions(&rig.app);
        assert!(hints.contains(&("Enter", "inspect")), "{hints:?}");
        assert!(!hints.iter().any(|h| h.0 == "/"), "{hints:?}");
        assert!(hints.contains(&("V", "peek")));
        assert!(hints.iter().any(|h| h.0 == "[ ]"), "{hints:?}");
    }

    #[test]
    fn seerr_palette_rows_open_detail_or_the_request_sheet_not_a_post() {
        use runefin_core::models::SeerrSearchResult;
        let mut rig = Rig::new();
        rig.app.palette.open();
        rig.app.palette.set_query("dune");
        rig.app.search_seerr = vec![
            SeerrSearchResult {
                id: 11,
                media_type: "movie".into(),
                title: "Dune".into(),
                jellyfin_media_id: Some("jf-11".into()),
                is_in_library: true,
                ..Default::default()
            },
            SeerrSearchResult {
                id: 12,
                media_type: "tv".into(),
                title: "Dune Show".into(),
                ..Default::default()
            },
            SeerrSearchResult {
                id: 13,
                media_type: "movie".into(),
                title: "Dune Held".into(),
                request_status_code: Some(1),
                ..Default::default()
            },
        ];
        let items = commands::items(&rig.app);
        let hits = rig.app.palette.hits(&items);
        let ids: Vec<_> = hits.iter().map(|h| items[h.item].id.clone()).collect();
        assert!(ids.contains(&"seerr-open:movie:11".to_string()), "{ids:?}");
        assert!(ids.contains(&"seerr:tv:12".to_string()), "{ids:?}");
        assert!(
            ids.contains(&"seerr-status:movie:13".to_string()),
            "{ids:?}"
        );

        commands::run(&mut rig.app, "seerr-open:movie:11", &mut rig.tx);
        assert_eq!(rig.app.route, Route::Detail("jf-11".into()));

        commands::run(&mut rig.app, "seerr:tv:12", &mut rig.tx);
        match &rig.app.dialog {
            Some(Dialog::SeerrRequest {
                media_type,
                tmdb_id,
            }) => {
                assert_eq!(media_type.as_str(), "tv");
                assert_eq!(*tmdb_id, 12);
            }
            other => panic!("expected SeerrRequest sheet, got {other:?}"),
        }
        assert!(
            !rig.requests()
                .iter()
                .any(|r| matches!(r, DaemonReq::SeerrSubmitRequest { .. }))
        );

        // Revalidate on activation: now the same row has a verified local match, so the stale
        // requestable key opens Detail instead of the sheet.
        rig.app.dialog = None;
        rig.app.search_seerr[1].jellyfin_media_id = Some("jf-12".into());
        commands::run(&mut rig.app, "seerr:tv:12", &mut rig.tx);
        assert_eq!(rig.app.route, Route::Detail("jf-12".into()));

        rig.app.dialog = None;
        commands::run(&mut rig.app, "seerr-status:movie:13", &mut rig.tx);
        assert!(rig.app.dialog.is_none());
    }
}
