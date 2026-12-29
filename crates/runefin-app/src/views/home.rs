use rune::tok::motion;
use rune::{Color, Cursor, El, ScrollSpec, Tx, col, el, row, spacer, text};
use rune_ui::{EmptyState, Paint, icons};

use runefin_core::models::{HomePayload, MediaItem, QueueEntry, format_runtime_short};

use super::{action_focus, backdrop, catalog_register, facts, media_card, secondary};
use crate::client::DaemonReq;
use crate::state::{App, HOME_FROM_REQUESTS, HOME_QUEUE, Route};
use crate::theme::{
    clean_display_title, clean_episode_title, ends_at_label, ghost_action, keycap, num,
    primary_cta, sans, serif,
};

const GUTTER: f32 = 28.0;
const CARD_GAP: f32 = 16.0;
/// Width `media_card` gives a 16:9 card.
const WIDE_CARD: f32 = 264.0;
const WIDE_STILL: f32 = WIDE_CARD * 9.0 / 16.0;
/// `App` moves the keyboard through this many queue entries.
const QUEUE_PREVIEW: usize = 6;
const QUEUE_SCROLL: &str = "shelf-scroll-queue";
/// Between the register and the first shelf, and between shelves.
const SECTION_GAP: f32 = 16.0;
const SHELF_HEAD: f32 = 30.0;
/// Room above a shelf's cards for the selected card's halo.
const SHELF_TOP: f32 = 16.0;
/// With `SECTION_GAP` this fills the 30 px `App` leaves above a revealed shelf, bar the empty foot
/// of the caption's last line.
const SHELF_FOOT: f32 = 12.0;

/// The sheet's insets and the footer with its rule.
const SHELL_H: f32 = 49.0;
/// Inset under a narrow window's navigation rail.
const RAIL_INSET: f32 = 8.0;
const REGISTER_CLEARANCE: f32 = 6.;
/// `catalog_register` with every fact on one line, and what each further line adds.
const REGISTER_H: f32 = 58.0 + REGISTER_CLEARANCE;
const REGISTER_LINE: f32 = 44.0;
/// First-shelf artwork kept above the footer.
const SHELF_ART: f32 = 110.0;
const HERO_MIN: f32 = 232.0;
const HERO_MAX: f32 = 520.0;
/// Where the hero stops taking every spare pixel, so the shelves below it come up too.
const HERO_KNEE: f32 = 380.0;
/// Page height at which the hero reaches `HERO_MAX`: a 1080 px window.
const HERO_FULL_AT: f32 = 1031.0;

pub fn view(s: &App, p: Paint) -> El {
    let Some(home) = &s.home else {
        return page(waiting(s, p));
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let shelves = [
        &home.continue_watching,
        &home.next_up,
        &home.from_requests,
        &home.recently_added,
    ];
    if home.hero.is_none() && home.queue.is_empty() && shelves.iter().all(|v| v.is_empty()) {
        return page(nothing_here(p, home, now_ms));
    }

    let mut content = col().w_full().gap(SECTION_GAP).pb(48.0);
    content = content.child(match &home.hero {
        Some(hero) => hero_band(s, p, hero, freshness(home, now_ms)),
        None => row()
            .w_full()
            .px(GUTTER)
            .pt(24.0)
            .child(spacer())
            .child(fresh_text(freshness(home, now_ms), p.muted())),
    });
    // The order `App::move_selection` walks: 1, 2, from requests, queue, 3.
    if !home.continue_watching.is_empty() {
        content = content.child(media_shelf(s, p, 1, &home.continue_watching));
    }
    if !home.next_up.is_empty() {
        content = content.child(media_shelf(s, p, 2, &home.next_up));
    }
    if !home.from_requests.is_empty() {
        content = content.child(media_shelf(s, p, HOME_FROM_REQUESTS, &home.from_requests));
    }
    if !home.queue.is_empty() {
        content = content.child(queue_shelf(s, p, home));
    }
    if !home.recently_added.is_empty() {
        content = content.child(media_shelf(s, p, 3, &home.recently_added));
    }
    page(content)
}

fn page(content: El) -> El {
    col()
        .key("home-scroll")
        .w_full()
        .h_full()
        .scroll(ScrollSpec::default())
        .scroll_margin(44.0)
        .child(content)
}

// ---- Freshness ----

/// How long ago the catalog last finished syncing. A refetch of Home never resets it.
fn freshness(home: &HomePayload, now_ms: i64) -> String {
    let age = age_label(home.last_sync_epoch_ms, now_ms);
    if home.offline_mode {
        format!("offline · {age}")
    } else {
        age
    }
}

fn age_label(synced_ms: i64, now_ms: i64) -> String {
    if synced_ms <= 0 {
        return "never synced".to_string();
    }
    match (now_ms - synced_ms).max(0) / 1000 {
        secs @ 0..60 => format!("synced {secs}s ago"),
        secs @ 60..3600 => format!("synced {}m ago", secs / 60),
        secs @ 3600..86_400 => format!("synced {}h ago", secs / 3600),
        secs => format!("synced {}d ago", secs / 86_400),
    }
}

/// When a clock-dependent label on Home next reads differently, in epoch milliseconds. The root
/// view passes it to `Cx::wake_at_unix`, since this view has no `Cx`.
#[allow(dead_code)]
pub fn next_label_change(s: &App, now_ms: i64) -> Option<i64> {
    let home = s.home.as_ref()?;
    // "ends at" rounds to the nearest minute, so it can turn over up to 30 s either side.
    let ends = home.hero.as_ref().and_then(|hero| {
        let left = Progress::of(s, hero).wall_secs_left();
        if !left.is_finite() || left < 1. {
            return None;
        }
        let finish = now_ms
            .checked_add((left * 1000.).round() as i64)?
            .checked_add(30_000)?;
        now_ms.checked_add(60_000 - finish.rem_euclid(60_000))
    });
    let synced = (home.last_sync_epoch_ms > 0).then(|| {
        let age = (now_ms - home.last_sync_epoch_ms).max(0);
        let unit = match age / 1000 {
            0..60 => 1000,
            60..3600 => 60_000,
            3600..86_400 => 3_600_000,
            _ => 86_400_000,
        };
        now_ms + unit - age % unit
    });
    ends.into_iter().chain(synced).min()
}

fn fresh_text(label: String, color: Color) -> El {
    text(label).font(num(11.5, 500.0, 15.0)).color(color)
}

// ---- Hero ----

/// Where an item stands: from the player while it is loaded there, otherwise from the catalog.
struct Progress {
    position: f64,
    duration: f64,
    speed: f64,
    /// `Some(paused)` while this item is in the player.
    playing: Option<bool>,
    resumable: bool,
}

impl Progress {
    fn of(s: &App, item: &MediaItem) -> Self {
        let pb = &s.playback;
        let live = pb.active
            && pb.item_id.as_deref() == Some(item.id.as_str())
            && pb.duration_secs.is_finite()
            && pb.duration_secs > 1.0
            && pb.position_secs.is_finite();
        let (position, duration) = if live {
            (pb.position_secs, pb.duration_secs)
        } else if item.played {
            (0.0, item.runtime_secs)
        } else {
            (item.position_secs, item.runtime_secs)
        };
        let duration = duration.max(0.0);
        let position = position.clamp(0.0, duration);
        Self {
            position,
            duration,
            speed: if live && pb.speed > 0.0 {
                pb.speed
            } else {
                1.0
            },
            playing: live.then_some(pb.paused),
            resumable: position > 10.0 && position < duration,
        }
    }

    fn secs_left(&self) -> f64 {
        if self.resumable || self.playing.is_some() {
            self.duration - self.position
        } else {
            self.duration
        }
    }

    fn wall_secs_left(&self) -> f64 {
        self.secs_left() / self.speed
    }

    fn fraction(&self) -> f32 {
        if self.duration > 0.0 {
            (self.position / self.duration) as f32
        } else {
            0.0
        }
    }
}

/// Height of the page between the window's top inset (or navigation rail) and the footer.
fn page_height(s: &App, p: Paint) -> f32 {
    let rail = if p.layout.compact_nav {
        p.m.row_h_compact + RAIL_INSET
    } else {
        0.0
    };
    (s.win_h - SHELL_H - rail).max(0.0)
}

/// Height of `catalog_register` for `fields` in `width`, from approximate glyph widths.
fn register_height(fields: &[(&str, String)], width: f32) -> f32 {
    if fields.is_empty() {
        return 0.0;
    }
    let (mut lines, mut x) = (1, 0.0);
    for (label, value) in fields {
        let chars = label.chars().count().max(value.chars().count());
        let w = (chars as f32 * 7.2).min(340.0);
        if x > 0.0 && x + w > width {
            lines += 1;
            x = 0.0;
        }
        x += w + 28.0;
    }
    REGISTER_H + (lines - 1) as f32 * REGISTER_LINE
}

/// The hero takes what the register and `SHELF_ART` of the first shelf leave. It never grows
/// faster than the page does, so a taller window never shows less of the shelves.
fn hero_height(page: f32, register: f32) -> f32 {
    let spare = page - register - SECTION_GAP - SHELF_HEAD - SHELF_TOP - SHELF_ART;
    let eased = (HERO_MAX - (HERO_FULL_AT - page) * 0.7).max(HERO_KNEE);
    spare.min(eased).clamp(HERO_MIN, HERO_MAX).round()
}

/// Synopsis that ends on a sentence, or failing that on a word, within `limit` Latin letters.
pub(super) fn synopsis(raw: &str, limit: usize) -> String {
    let copy = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    // CJK glyphs are twice as wide, and may break anywhere.
    let wide = |c: char| c as u32 >= 0x2e80;
    let (mut used, mut sentence, mut word) = (0, 0, 0);
    let mut last_word = 0;
    let mut chars = copy.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        used += if wide(c) { 2 } else { 1 };
        if used > limit {
            let cut = if sentence > 0 {
                return copy[..sentence].to_string();
            } else if word > 0 {
                word
            } else {
                at
            };
            let kept = copy[..cut].trim_end_matches([' ', ',', ';', ':', '-', '–', '—', '.']);
            return format!("{kept}…");
        }
        let end = at + c.len_utf8();
        let next = chars.peek().map(|(_, c)| *c);
        if c == ' ' {
            word = at;
            last_word = end;
        } else if wide(c) {
            word = end;
        }
        // A short word before a full stop may be "Dr." or an initial.
        let stop = match c {
            '.' => {
                at - last_word > 1
                    && !matches!(
                        &copy[last_word..at],
                        "Dr" | "Mr" | "Ms" | "Mrs" | "St" | "Prof"
                    )
            }
            '!' | '?' => true,
            '。' | '！' | '？' => true,
            _ => false,
        };
        if stop && (wide(c) || next == Some(' ')) {
            sentence = end;
        }
    }
    copy
}

/// Runs a hero button the way Enter would, unless a refresh put another title there first.
fn press_hero(app: &mut App, hero_id: &str, button: usize) {
    let hero = app.home.as_ref().and_then(|h| h.hero.as_ref());
    if hero.is_none_or(|h| h.id != hero_id) {
        return;
    }
    app.home_shelf = 0;
    app.home_hero_btn = button;
    app.open_selected();
}

/// A secondary hero control: dark glass over film, or paper with ink lettering on a light theme.
fn hero_secondary(key: &str, label: &str, hint: Option<&str>, p: Paint) -> El {
    if p.dark() {
        return secondary(key, label, hint, p);
    }
    row()
        .key(key.to_string())
        .px(14.0)
        .gap(7.0)
        .radius(8.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .motion(motion::SNAPPY)
        .fill(p.spec.bg_card.alpha(0.94))
        .hover_fill(p.spec.bg_control)
        .border(p.hair, p.spec.ink.alpha(0.24))
        .child(
            text(label.to_string())
                .font(sans(13.0, 500.0, 16.0))
                .color(p.text()),
        )
        .children(hint.map(|hint| keycap(hint, p)))
}

fn hero_actions(s: &App, p: Paint, item: &MediaItem, resume: bool) -> El {
    let play = if resume { "Resume" } else { "Play" };
    let buttons = [
        primary_cta("hero-play", play, None, p),
        hero_secondary("hero-details", "Details", None, p),
        hero_secondary("hero-queue", "Queue", Some("Q"), p),
        hero_secondary("hero-dl", "Download", Some("D"), p),
    ];
    let mut rail = row().w_full().flex_wrap().gap(9.0).pt(8.0);
    for (i, button) in buttons.into_iter().enumerate() {
        let id = item.id.clone();
        let button = button
            .h(40.0)
            .focusable(true)
            // Tab moves the one hero cursor, which draws the mark itself.
            .focus_ring(2.0, 2.0, Color::TRANSPARENT)
            .on_focus_change(move |app: &mut App, focused, _: &mut Tx| {
                if focused {
                    app.home_shelf = 0;
                    app.home_hero_btn = i;
                }
            })
            .on_press(move |app: &mut App| press_hero(app, &id, i));
        let active = s.home_shelf == 0 && s.home_hero_btn == i;
        rail = rail.child(action_focus(button, p, active, "hero-action"));
    }
    rail
}

fn hero_progress(p: Paint, progress: &Progress) -> Option<El> {
    if progress.duration <= 1.0 {
        return None;
    }
    let runtime = format_runtime_short(progress.secs_left());
    let underway = progress.resumable || progress.playing.is_some();
    let mut parts = vec![if underway {
        format!("{runtime} left")
    } else {
        runtime
    }];
    let ends = ends_at_label(progress.wall_secs_left());
    if !ends.is_empty() {
        parts.push(ends);
    }
    let mut block = col().w_full().gap(8.0);
    if underway {
        const TRACK: f32 = 320.0;
        // Darker amber on paper keeps the played edge distinct from the ink track.
        let played = if p.dark() {
            p.spec.accent
        } else {
            Color::srgb(0x904215)
        };
        block = block.child(
            el().key("hero-track")
                .w(TRACK)
                .h(3.0)
                .radius(1.5)
                .fill(p.spec.ink.alpha(0.40))
                .child(
                    el().w(TRACK * progress.fraction())
                        .h(3.0)
                        .radius(1.5)
                        .fill(played),
                ),
        );
    }
    Some(
        block.child(
            text(parts.join(" · "))
                .key("hero-time")
                .font(num(13.0, 520.0, 17.0))
                .color(p.text().alpha(0.84))
                .truncate(),
        ),
    )
}

fn hero_band(s: &App, p: Paint, item: &MediaItem, fresh: String) -> El {
    let progress = Progress::of(s, item);
    let episode = item.item_type == "Episode" && !item.is_youtube;
    let heading = match &item.series_name {
        Some(series) if episode => series,
        _ => &item.name,
    };
    let mut line = vec![
        match progress.playing {
            Some(true) => "paused",
            Some(false) => "now playing",
            None if progress.resumable => "continue watching",
            None if episode => "next up",
            None => "from your library",
        }
        .to_string(),
    ];
    if episode {
        line.extend(item.episode_code());
        if let Some(series) = &item.series_name {
            line.push(clean_episode_title(
                &item.name,
                Some(series),
                item.episode_number,
            ));
        }
    } else if item.is_youtube {
        line.extend(item.series_name.clone());
    }

    let mut fields = facts(item, true);
    if let Some(studio) = item.studios.first() {
        fields.push(("studio", studio.clone()));
    }
    let sheet_w = super::sheet_width(s, p);
    let register = register_height(&fields, sheet_w - 2.0 * GUTTER);
    let height = hero_height(page_height(s, p), register);
    let compact = height < 340.0 || s.win_w < 860.0;
    let (title, title_line, title_chars) = if compact {
        (serif(34.0, 600.0, 40.0), 40.0, 40)
    } else {
        (serif(44.0, 600.0, 50.0), 50.0, 31)
    };
    let heading = clean_display_title(heading);
    let meter = hero_progress(p, &progress);
    // Everything but the title and synopsis: padding, freshness, eyebrow, meter, buttons, gaps.
    let (top, bottom, gap) = if height < 260. {
        (12., 16., 7.)
    } else {
        (18., 26., 10.)
    };
    let fixed = top + 24.0 + 17.0 + 28.0 + 48.0 + bottom + 5. * gap;
    let title_lines = if height >= fixed + 2.0 * title_line {
        2
    } else {
        1
    };
    let title_h = if heading.chars().count() > title_chars {
        title_lines as f32 * title_line
    } else {
        title_line
    };
    // Two lines of synopsis, its gap, and a strip of clear picture above the copy.
    let synopsis_fits = height >= fixed + title_h + 42.0 + 10.0 + 24.0;
    let mut overlay = col()
        .key("hero-copy")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .px(GUTTER)
        .pt(top)
        .pb(bottom)
        .gap(gap)
        .child(
            row().key("hero-freshness").w_full().child(spacer()).child(
                row()
                    .h(24.0)
                    .px(9.0)
                    .radius(6.0)
                    .center_y()
                    .fill(Color::BLACK.alpha(0.58))
                    .child(fresh_text(fresh, Color::srgb(0xf4f0e8))),
            ),
        )
        .child(spacer().key("hero-spacer"))
        .child(
            text(line.join(" · "))
                .key("hero-eyebrow")
                .font(num(13.0, 600.0, 17.0))
                .color(p.spec.accent)
                .truncate(),
        )
        .child(
            text(heading)
                .key("hero-heading")
                .font(title)
                .color(p.text())
                .wrap()
                .max_lines(title_lines)
                .max_w(740.0),
        );
    let overview = item.overview.as_ref().filter(|o| !o.trim().is_empty());
    if let Some(overview) = overview.filter(|_| synopsis_fits) {
        overlay = overlay.child(
            text(synopsis(overview, 125))
                .key("hero-synopsis")
                .font(sans(14.0, 430.0, 21.0))
                .color(p.text().alpha(0.84))
                .max_w(480.0)
                .wrap()
                .max_lines(2),
        );
    }
    overlay = overlay
        .children(meter.map(|m| m.key("hero-progress")))
        .child(hero_actions(s, p, item, progress.resumable).key("hero-actions"));

    let mut band = col().w_full().child(
        backdrop(s, p, item, height, false)
            .key("hero-band")
            .child(overlay),
    );
    if !fields.is_empty() {
        band = band.child(
            col()
                .key("hero-register")
                .w_full()
                .px(GUTTER)
                .pb(REGISTER_CLEARANCE)
                .child(catalog_register(p, &fields)),
        );
    }
    band
}

// ---- Shelves ----

fn shelf(p: Paint, name: &str, title: &str, trailing: Option<El>, strip: El) -> El {
    col()
        .key(format!("shelf-{name}"))
        .w_full()
        .child(
            row()
                .w_full()
                .h(SHELF_HEAD)
                .px(GUTTER)
                .gap(12.0)
                .center_y()
                .child(
                    text(title.to_string())
                        .font(serif(20.0, 600.0, 26.0))
                        .color(p.text()),
                )
                .children(trailing),
        )
        .child(
            el().key(format!("shelf-scroll-{name}"))
                .w_full()
                .scroll_x()
                .scroll_x_wheel(true)
                .scroll_edge_fade(36.0)
                .scroll_margin(GUTTER)
                .child(strip.gap(CARD_GAP).px(GUTTER).pt(SHELF_TOP).pb(SHELF_FOOT)),
        )
}

/// A card whose click leaves the keyboard cursor on it and then does what Enter does.
fn shelf_card(s: &App, p: Paint, name: &str, wide: bool, item: &MediaItem, at: [usize; 2]) -> El {
    let [shelf, column] = at;
    let progress = Progress::of(s, item);
    let playing = progress.playing.map(|_| MediaItem {
        position_secs: progress.position,
        runtime_secs: progress.duration,
        played: false,
        ..item.clone()
    });
    let id = item.id.clone();
    let selected = s.home_shelf == shelf && s.home_col == column;
    media_card(s, p, playing.as_ref().unwrap_or(item), name, wide, selected).on_press(
        move |app: &mut App| {
            app.home_shelf = shelf;
            app.home_col = column;
            app.navigate(Route::Detail(id.clone()));
        },
    )
}

fn media_shelf(s: &App, p: Paint, index: usize, items: &[MediaItem]) -> El {
    // Names `App` builds its scroll targets from.
    let (name, title, wide) = match index {
        1 => ("continue-watching", "Continue watching", true),
        2 => ("next-up", "Next up", true),
        HOME_FROM_REQUESTS => ("from-requests", "From your requests", false),
        _ => ("recently-added", "Recently added", false),
    };
    let cards = items
        .iter()
        .enumerate()
        .map(|(i, item)| shelf_card(s, p, name, wide, item, [index, i]));
    let trailing = (index == HOME_FROM_REQUESTS).then(|| {
        text("arrived in your archive")
            .key("from-requests-subtitle")
            .font(num(11.5, 450.0, 15.0))
            .color(p.muted())
            .truncate()
    });
    shelf(p, name, title, trailing, row().children(cards))
}

/// The queued title as a media item: the catalog's when Home already holds it, otherwise what
/// the entry itself says.
fn queue_item(home: &HomePayload, entry: &QueueEntry) -> MediaItem {
    let known = home
        .hero
        .iter()
        .chain(&home.continue_watching)
        .chain(&home.next_up)
        .chain(&home.from_requests)
        .chain(&home.recently_added)
        .find(|item| item.id == entry.item_id);
    if let Some(item) = known {
        return item.clone();
    }
    let episode = entry.item_type == "Episode" && !entry.subtitle.is_empty();
    MediaItem {
        id: entry.item_id.clone(),
        name: entry.title.clone(),
        item_type: entry.item_type.clone(),
        // Cards head an episode with its series, and there is no episode code to put below it.
        series_name: episode.then(|| {
            let title = clean_episode_title(&entry.title, Some(&entry.subtitle), None);
            format!("{} · {title}", clean_display_title(&entry.subtitle))
        }),
        runtime_secs: entry.runtime_secs,
        ..MediaItem::default()
    }
}

fn queue_shelf(s: &App, p: Paint, home: &HomePayload) -> El {
    let total = home.queue.len();
    let mut strip = row();
    for (i, entry) in home.queue.iter().take(QUEUE_PREVIEW).enumerate() {
        let selected = s.home_shelf == HOME_QUEUE && s.home_col == i;
        let item = queue_item(home, entry);
        let prefix = format!("home-queue-{}", entry.id);
        let mut card = shelf_card(s, p, &prefix, true, &item, [HOME_QUEUE, i])
            // `App` scrolls to this key and focuses it, by entry since a title can queue twice.
            .key(format!("home-q-{}", entry.id))
            .focusable(true)
            .child(
                row()
                    .absolute(10.0, 8.0)
                    .h(22.0)
                    .px(7.0)
                    .radius(5.0)
                    .center_y()
                    .fill(Color::BLACK.alpha(0.66))
                    .a11y_hidden()
                    .child(
                        text(format!("{:02}", i + 1))
                            .font(num(12.0, 600.0, 16.0))
                            .color(Color::srgb(0xf4f0e8)),
                    ),
            );
        if selected {
            // The card already draws its own accent frame.
            card = card.focus_ring(2.0, 2.0, Color::TRANSPARENT).child(
                el().key(format!("queue-cursor-{}", entry.id))
                    .absolute(0.0, 0.0)
                    .size(0.0, 0.0)
                    .a11y_hidden()
                    .on_mount(move |_: &mut App, tx: &mut Tx| reveal_queue_card(i, tx)),
            );
        }
        strip = strip.child(card);
    }
    let count = if total > QUEUE_PREVIEW {
        format!("{QUEUE_PREVIEW} of {total}")
    } else {
        total.to_string()
    };
    let trailing = row()
        .grow(1.0)
        .min_w(0.0)
        .center_y()
        .child(text(count).font(num(12.0, 500.0, 16.0)).color(p.muted()))
        .child(spacer())
        .child(
            ghost_action("home-queue-all", "View all", None, p)
                .on_press(|app: &mut App| app.navigate(Route::Queue)),
        );
    shelf(p, "queue", "Tonight’s queue", Some(trailing), strip)
}

/// `App` scrolls the page to the queue. This glides the strip itself.
fn reveal_queue_card(index: usize, tx: &mut Tx) {
    tx.read_scroll_offset(QUEUE_SCROLL, move |_: &mut App, pos, tx| {
        // Not laid out yet, as after Back: the focus `App` asks for reveals it, inside the
        // viewport's scroll margin.
        let Some(pos) = pos else { return };
        let x = queue_offset(index, pos.offset[0], pos.viewport[0], pos.max[0]);
        tx.scroll_to_with(QUEUE_SCROLL, x, 0.0, motion::SNAPPY);
    });
}

/// Least movement from `offset` that leaves a full gutter on both sides of card `index`.
fn queue_offset(index: usize, offset: f32, view: f32, max: f32) -> f32 {
    let hi = index as f32 * (WIDE_CARD + CARD_GAP);
    let lo = hi + WIDE_CARD + 2.0 * GUTTER - view;
    offset.max(lo).min(hi).clamp(0.0, max.max(0.0))
}

// ---- Nothing to show yet ----

/// Before the first reply. Occupies the hero and first shelf so their arrival moves nothing.
fn waiting(s: &App, p: Paint) -> El {
    let plate = p.spec.bg_card;
    let ghosts = (0..5).map(|_| {
        el().w(WIDE_CARD)
            .min_w(WIDE_CARD)
            .h(WIDE_STILL)
            .radius(8.0)
            .fill(plate)
    });
    col()
        .w_full()
        .child(
            col()
                .key("home-connecting")
                .w_full()
                .h(hero_height(page_height(s, p), REGISTER_H))
                .px(GUTTER)
                .pb(26.0)
                .gap(10.0)
                .fill(plate)
                .child(spacer())
                .child(
                    text("Waiting for runefind")
                        .font(serif(34.0, 600.0, 40.0))
                        .color(p.text()),
                )
                .child(
                    text("Your library appears once the daemon answers. Start `runefind` if it isn't running.")
                        .font(sans(14.0, 430.0, 21.0))
                        .color(p.muted())
                        .max_w(620.0)
                        .wrap(),
                )
                .child(
                    row().pt(8.0).child(
                        primary_cta("retry-sync", "Try again", None, p)
                            .focusable(true)
                            .focus_ring(2.0, 2.0, p.spec.accent)
                            .on_press(|app: &mut App| app.send(DaemonReq::FetchHome)),
                    ),
                ),
        )
        .child(
            row()
                .w_full()
                .clip_rounded(0.0)
                .px(GUTTER)
                .pt(REGISTER_H + SECTION_GAP + SHELF_HEAD + SHELF_TOP)
                .gap(CARD_GAP)
                .a11y_hidden()
                .children(ghosts),
        )
}

fn nothing_here(p: Paint, home: &HomePayload, now_ms: i64) -> El {
    let (title, copy) = if home.last_sync_epoch_ms <= 0 {
        (
            "No catalog yet",
            "runefind hasn't finished a sync. Start one now, or check the server in Settings.",
        )
    } else {
        (
            "Nothing here yet",
            "The last sync found nothing to watch. Add something to Jellyfin, then sync again.",
        )
    };
    col()
        .w_full()
        .pt(80.0)
        .items_center()
        .child(
            EmptyState::new("home-empty", &icons::ARCHIVE, title)
                .description(copy)
                .action(
                    primary_cta("home-sync", "Sync now", None, p)
                        .focusable(true)
                        .focus_ring(2.0, 2.0, p.spec.accent)
                        .on_press(|app: &mut App| app.send(DaemonReq::TriggerSync)),
                )
                .build(p),
        )
        .child(fresh_text(freshness(home, now_ms), p.muted()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hero_ring_follows_the_button_without_moving_the_rail() {
        let mut app = App::new();
        app.win_w = 760.;
        app.win_h = 520.;
        app.home = Some(HomePayload {
            hero: Some(MediaItem {
                id: "film".into(),
                name: "A title that wraps over two lines ".repeat(3),
                item_type: "Movie".into(),
                runtime_secs: 5400.,
                position_secs: 1200.,
                ..Default::default()
            }),
            continue_watching: vec![],
            next_up: vec![],
            recently_added: vec![],
            libraries: vec![],
            queue: vec![],
            last_sync_epoch_ms: 0,
            offline_mode: false,
            ..Default::default()
        });
        let mut rt = rune::Runtime::new(app, crate::view, (760., 520.), rune::Env::new(true, 1.));
        let mut initial = None;
        for key in ["hero-play", "hero-details", "hero-queue", "hero-dl"] {
            for _ in 0..60 {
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
            let [x, y, w, h] = rect(key);
            let [left, top, width, height] = rect("hero-action");
            assert!(
                left < x && top < y && left + width > x + w && top + height > y + h,
                "ring misses {key}"
            );
            assert!(
                left >= 0. && left + width <= 760. && top + height <= 520.,
                "{key} outside window"
            );
            assert_eq!(*initial.get_or_insert(rect("hero-play")), rect("hero-play"));
            rt.update(|app, _| {
                app.move_selection(1, 0);
            });
        }
    }

    fn stocked(size: (f32, f32)) -> rune::Runtime<App> {
        let film = |id: &str| MediaItem {
            id: id.into(),
            name: "Kung Fu Hustle".into(),
            item_type: "Movie".into(),
            overview: Some("A wannabe gangster aspires to join the notorious Axe Gang. ".repeat(6)),
            production_year: Some(2004),
            runtime_secs: 5966.,
            position_secs: 1214.,
            community_rating: Some(7.7),
            studios: vec!["Columbia Pictures".into()],
            ..Default::default()
        };
        let mut app = App::new();
        (app.win_w, app.win_h) = size;
        app.home = Some(HomePayload {
            hero: Some(film("hero")),
            continue_watching: vec![film("a"), film("b")],
            next_up: vec![film("c"), film("d")],
            recently_added: vec![],
            libraries: vec![],
            queue: vec![],
            last_sync_epoch_ms: 0,
            offline_mode: false,
            ..Default::default()
        });
        let mut rt = rune::Runtime::new(app, crate::view, size, rune::Env::new(true, 1.));
        for _ in 0..90 {
            rt.frame(1. / 60.);
        }
        rt
    }

    fn rect(rt: &rune::Runtime<App>, key: &str) -> [f32; 4] {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("{key} not mounted"))
            .rect
    }

    /// Pixels of the card's artwork above the footer.
    fn exposed(rt: &rune::Runtime<App>, plate: &str) -> f32 {
        let [_, top, _, page] = rect(rt, "home-scroll");
        let [_, y, _, h] = rect(rt, plate);
        (top + page - y).clamp(0., h)
    }

    #[test]
    fn a_taller_page_never_hides_shelf_art() {
        for register in [0., REGISTER_H, REGISTER_H + REGISTER_LINE] {
            let mut last = (0., f32::MIN);
            for h in 400..1400 {
                let page = h as f32;
                let hero = hero_height(page, register);
                assert!((HERO_MIN..=HERO_MAX).contains(&hero));
                assert!(hero >= last.0 && page - hero >= last.1, "page {h}");
                last = (hero, page - hero);
            }
        }
        assert_eq!(hero_height(HERO_FULL_AT, REGISTER_H), HERO_MAX);
    }

    #[test]
    fn rendered_hero_leaves_the_first_shelf_recognizable() {
        let compact = stocked((760., 520.));
        assert!(exposed(&compact, "continue-watching-plate-a") >= 72.);
        for w in [760., 1024., 1440.] {
            let mut last = 0.;
            for h in [600., 639., 640., 700., 760.] {
                let rt = stocked((w, h));
                let page = rect(&rt, "home-scroll")[3];
                let rail = if w < crate::COMPACT_W {
                    28. + RAIL_INSET
                } else {
                    0.
                };
                let want = h - SHELL_H - rail;
                assert!((page - want).abs() <= 1., "page is {page} at {w}x{h}");
                let art = exposed(&rt, "continue-watching-plate-a");
                assert!(art >= SHELF_ART - 1., "{art} px of art at {w}x{h}");
                assert!(art >= last - 1., "{art} after {last} at {w}x{h}");
                last = art;
            }
        }
        let rt = stocked((1440., 900.));
        let strip = exposed(&rt, "next-up-plate-c");
        assert!(strip >= 60., "{strip} px of Next up at 1440x900");
        assert_eq!(rect(&stocked((1920., 1080.)), "hero-band")[3], HERO_MAX);
    }

    #[test]
    fn synopsis_ends_on_a_sentence_or_a_word() {
        assert_eq!(synopsis("Short  one.", 40), "Short one.");
        assert_eq!(
            synopsis("He ran. The second sentence goes on and on.", 30),
            "He ran."
        );
        assert_eq!(
            synopsis("One whole sentence. Then another that runs on", 30),
            "One whole sentence."
        );
        assert_eq!(
            synopsis("Meeting Dr. Strange, who runs far away", 23),
            "Meeting Dr. Strange…"
        );
        assert_eq!(synopsis("少林寺的功夫高手", 8), "少林寺的…");
    }

    #[test]
    fn sync_age_is_never_invented() {
        let now = 1_000_000_000;
        for (ago_ms, want) in [
            (4_000, "synced 4s ago"),
            (59_999, "synced 59s ago"),
            (60_000, "synced 1m ago"),
            (7_200_000, "synced 2h ago"),
            (172_800_000, "synced 2d ago"),
            (-5_000, "synced 0s ago"),
        ] {
            assert_eq!(age_label(now - ago_ms, now), want);
        }
        assert_eq!(age_label(0, now), "never synced");
    }

    #[test]
    fn from_requests_shelf_keeps_its_order_and_gutter() {
        let film = |id: &str| MediaItem {
            id: id.into(),
            name: "Kung Fu Hustle".into(),
            item_type: "Movie".into(),
            runtime_secs: 5966.,
            is_favorite: id == "f1",
            ..Default::default()
        };
        let mut app = App::new();
        (app.win_w, app.win_h) = (1440., 1400.);
        app.home = Some(HomePayload {
            hero: Some(film("hero")),
            continue_watching: vec![film("c")],
            next_up: vec![film("n")],
            from_requests: vec![film("f1"), film("f2")],
            recently_added: vec![film("f1")],
            queue: vec![QueueEntry {
                id: 1,
                position: 0,
                item_id: "q".into(),
                title: "Q".into(),
                subtitle: String::new(),
                item_type: "Movie".into(),
                runtime_secs: 60.,
                added_at: String::new(),
            }],
            ..Default::default()
        });
        let mut rt = rune::Runtime::new(app, crate::view, (1440., 1400.), rune::Env::new(true, 1.));
        for _ in 0..12 {
            rt.frame(1. / 120.);
        }
        let order = [
            "shelf-continue-watching",
            "shelf-next-up",
            "shelf-from-requests",
            "shelf-queue",
            "shelf-recently-added",
        ];
        let ys: Vec<f32> = order.iter().map(|key| rect(&rt, key)[1]).collect();
        assert!(ys.windows(2).all(|pair| pair[0] < pair[1]), "{ys:?}");
        let gutter =
            rect(&rt, "from-requests-card-f1")[0] - rect(&rt, "shelf-scroll-from-requests")[0];
        assert_eq!(gutter, 28.);
        rect(&rt, "from-requests-subtitle");
        for shelf in ["from-requests", "recently-added"] {
            let [x, y, w, h] = rect(&rt, &format!("{shelf}-card-f1"));
            let [sx, sy, sw, sh] = rect(&rt, &format!("{shelf}-favorite-f1"));
            assert!(sx >= x && sx + sw <= x + w && sy >= y + h - 15. && sy + sh <= y + h);
        }
    }

    #[test]
    fn queue_cards_keep_a_gutter_on_both_sides() {
        let (view, max) = (900.0, 820.0);
        assert_eq!(queue_offset(0, 500.0, view, max), 0.0);
        assert_eq!(queue_offset(1, 0.0, view, max), 0.0);
        assert_eq!(queue_offset(3, 0.0, view, max), 260.0);
        assert_eq!(queue_offset(5, 0.0, view, max), 820.0);
        assert_eq!(queue_offset(1, 820.0, view, max), 280.0);
        assert_eq!(queue_offset(5, 0.0, 4000.0, 0.0), 0.0);
    }

    #[test]
    fn progress_follows_the_player_only_for_its_own_title() {
        let mut app = App::new();
        let item = MediaItem {
            id: "kfh".into(),
            runtime_secs: 5966.0,
            position_secs: 1214.0,
            ..MediaItem::default()
        };
        app.playback.active = true;
        app.playback.item_id = Some("other".into());
        app.playback.position_secs = 3000.0;
        app.playback.duration_secs = 6000.0;
        app.playback.speed = 1.5;
        let idle = Progress::of(&app, &item);
        assert!(idle.resumable && idle.playing.is_none());
        assert_eq!(idle.wall_secs_left(), 4752.0);
        app.playback.item_id = Some("kfh".into());
        assert_eq!(Progress::of(&app, &item).wall_secs_left(), 2000.0);
    }
}
