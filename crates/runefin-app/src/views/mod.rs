pub mod admin;
pub mod detail;
pub mod home;
pub mod library;
pub mod player;
pub mod queue_downloads;
pub mod settings;
pub mod syncplay;

use std::f32::consts::PI;
use std::time::Duration;

use crate::theme::{
    ambient_glow_layer, clean_display_title, clean_episode_title, clipped_content, glass_cta,
    hero_vignette_left, hero_vignette_vertical, num, sans, serif, shadow_carrier, specular_rim,
};
use rune::tok::motion;
use rune::{
    Align, Color, Cursor, El, Icon, Shadow, Spring, SurfaceFit, Tx, col, el, icon, row, spacer,
    text,
};
use rune_ui::{Paint, icons};

use runefin_core::models::{MediaItem, MediaStream, format_duration, format_runtime_short};

use crate::client::DaemonReq;
use crate::state::{App, Route};

const PLATE_RADIUS: f32 = 8.;
const PROGRESS_H: f32 = 3.;
/// Lettering on dark glass over artwork, in either theme.
const IVORY: u32 = 0xf4f0e8;
/// How long the pointer rests on a card before its stream is prewarmed.
const PREWARM_DWELL: Duration = Duration::from_millis(180);

static PLAY: Icon = Icon {
    name: "runefin-play",
    view: 24.,
    body: r#"<path d="M8 5.2v13.6L18.8 12 8 5.2Z" fill="currentColor"/>"#,
};

/// Shared `(item_id, kind, width)` for prefetch and painting.
pub fn card_art_spec(item: &MediaItem, wide: bool) -> (&str, &'static str, u32) {
    const STILL: u32 = 640;
    const POSTER: u32 = 320;
    if wide || item.is_youtube {
        if item.item_type == "Episode" || item.is_youtube {
            // Jellyfin stores 16:9 episode stills & Pinchflat thumbnails as `Primary` on the episode itself.
            if item.primary_image_tag.is_some() {
                (item.id.as_str(), "Primary", STILL)
            } else if let Some(ref sid) = item.series_id {
                (sid.as_str(), "Backdrop", STILL)
            } else {
                (item.id.as_str(), "Primary", STILL)
            }
        } else if item.backdrop_image_tag.is_some() {
            (item.poster_item_id(), "Backdrop", STILL)
        } else if item.thumb_image_tag.is_some() {
            (item.poster_item_id(), "Thumb", STILL)
        } else {
            (item.poster_item_id(), "Primary", STILL)
        }
    } else if item.item_type == "Episode"
        && item.series_primary_image_tag.is_some()
        && let Some(ref sid) = item.series_id
    {
        // An episode's own `Primary` is a 16:9 still, which a 2:3 slot would crop to a sliver.
        (sid.as_str(), "Primary", POSTER)
    } else {
        (item.poster_item_id(), "Primary", POSTER)
    }
}

/// Artwork band behind a hero, Detail or Peek heading, with the artwork's own light spilled over
/// it. Hero bands fade to the panel at the left and bottom; Peek feathers out over bare stock.
fn backdrop(s: &App, p: Paint, item: &MediaItem, height: f32, peek: bool) -> El {
    let id = item.poster_item_id();
    let (fallback, kind, w) = card_art_spec(item, true);
    let art = s
        .get_artwork(id, "Backdrop", if peek { 800 } else { 1280 })
        .or_else(|| s.get_artwork(id, "Backdrop", 1280))
        .or_else(|| s.get_artwork(fallback, kind, w))
        .map(|img| {
            // Crop from the bottom: faces sit high in the frame.
            el().absolute(0., 0.)
                .w_full()
                .h_full()
                .pixels_fit(img.pixels(), SurfaceFit::Fill)
                .surface_anchor(Align::Center, Align::Start)
        });
    let tint = s
        .ambient_tint(id)
        .or_else(|| s.ambient_tint(fallback))
        .unwrap_or(p.spec.bg_panel.alpha(0.));
    let mut glow = ambient_glow_layer(tint, p.dark()).key("ambient-glow");
    if p.reduced_motion {
        glow = glow.motion(Spring::NONE);
    }
    let band = el().w_full().h(height);
    if peek {
        // One mask over both, so neither the picture nor its light ends in a seam.
        let mut feathered = el().absolute(0., 0.).w_full().h_full().mask_linear(
            PI,
            [
                (0., 0.94),
                (0.28, 0.86),
                (0.52, 0.58),
                (0.74, 0.24),
                (0.90, 0.05),
                (1., 0.),
            ],
        );
        if let Some(art) = art {
            feathered = feathered.child(art);
        }
        return band.child(feathered.child(glow));
    }
    let mut band = band.fill(p.spec.bg_card);
    if let Some(art) = art {
        band = band.child(art);
    }
    band.child(glow)
        .child(hero_vignette_vertical(p.spec.bg_panel))
        .child(hero_vignette_left(p.spec.bg_panel))
}

// The glass helper has ivory lettering. Use a dark glass backing over paper themes.
fn secondary(key: &str, label: &str, hint: Option<&str>, p: Paint) -> El {
    let button = glass_cta(key, label, hint);
    if p.dark() {
        button
    } else {
        button
            .fill(Color::BLACK.alpha(0.76))
            .hover_fill(Color::BLACK.alpha(0.86))
    }
}

/// Tungsten ring with a soft halo, drawn just outside its parent's edges. The gap between them
/// keeps it legible against bright artwork and bright buttons.
fn luminous_ring(p: Paint, radius: f32) -> El {
    const REACH: f32 = -4.;
    let halo = if p.dark() { 0.42 } else { 0.26 };
    el().pin(Some(REACH), Some(REACH), Some(REACH), Some(REACH))
        .radius(radius - REACH)
        .border(2., p.spec.accent)
        .shadow(0., 6., p.spec.accent.alpha(halo * 0.7))
        .shadow(0., 20., p.spec.accent.alpha(halo))
        .shadow_outside()
        .inert()
        .a11y_hidden()
}

/// Marks the active button of a keyboard-driven row. Buttons that share `key` share one ring,
/// which springs from the old button to the new one, or cuts under reduced motion.
pub fn action_focus(button: El, p: Paint, active: bool, key: &'static str) -> El {
    let button = button.focusable(true).focus_ring(
        2.,
        2.,
        if active {
            Color::TRANSPARENT
        } else {
            p.spec.accent
        },
    );
    if !active {
        return button;
    }
    let ring = luminous_ring(p, PLATE_RADIUS).key(key);
    button.child(if p.reduced_motion {
        ring
    } else {
        ring.matched(key)
            .matched_in_place()
            .matched_motion(motion::SNAPPY)
    })
}

/// The unclipped box that carries a print's shadows, and its selection ring. It lifts with the
/// nearest hover group. Put artwork inside it through `clipped_content`.
fn plate(p: Paint, w: f32, h: f32, selected: bool) -> El {
    let mut plate = shadow_carrier(p)
        .w(w)
        .h(h)
        .radius(PLATE_RADIUS)
        .fill(p.spec.bg_card);
    if !p.reduced_motion {
        let lift = Shadow {
            y: if p.dark() { 18. } else { 16. },
            blur: if p.dark() { 36. } else { 32. },
            spread: -8.,
            color: Color::BLACK.alpha(if p.dark() { 0.62 } else { 0.28 }),
            ..Shadow::default()
        };
        plate = plate.group_scale(1.028).child(
            el().absolute(0., 0.)
                .w_full()
                .h_full()
                .radius(PLATE_RADIUS)
                .box_shadow(lift)
                .shadow_outside()
                .group_opacity(0., 1.)
                .a11y_hidden(),
        );
    }
    if selected {
        plate = plate.child(luminous_ring(p, PLATE_RADIUS));
    }
    plate
}

fn is_uhd(video: &MediaStream) -> bool {
    // Scope films are 3840 wide but only about 1600 tall.
    video.width.is_some_and(|w| w >= 3840) || video.height.is_some_and(|h| h >= 2160)
}

fn video_stream(item: &MediaItem) -> Option<&MediaStream> {
    item.streams.iter().find(|s| s.stream_type == "Video")
}

/// `4K`, then the best dynamic range. Ordinary HD and SDR say nothing.
fn picture_marks(item: &MediaItem) -> Vec<&'static str> {
    let Some(video) = video_stream(item) else {
        return Vec::new();
    };
    let mut marks = Vec::new();
    if is_uhd(video) {
        marks.push("4K");
    }
    let range = [&video.video_range_type, &video.video_range]
        .into_iter()
        .flatten()
        .map(|r| r.to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join(" ");
    if range.contains("DOVI") {
        marks.push("DV");
    } else if range.contains("HDR") {
        marks.push("HDR");
    } else if range.contains("HLG") {
        marks.push("HLG");
    }
    marks
}

/// Whether a finished local copy exists. A live download job outranks the cached status.
fn is_offline(s: &App, item: &MediaItem) -> bool {
    let job = s.downloads.iter().find(|job| job.item_id == item.id);
    job.map(|job| job.status.as_str())
        .or(item.offline_status.as_deref())
        == Some("completed")
}

/// Small dark-glass label over artwork.
fn art_chip(label: String) -> El {
    row()
        .h(18.)
        .px(6.)
        .radius(5.)
        .center_y()
        .fill(Color::srgb(0x0e0e11).alpha(0.78))
        .child(
            text(label)
                .font(num(10.5, 600., 14.))
                .color(Color::srgb(IVORY)),
        )
}

fn still(
    s: &App,
    p: Paint,
    item: &MediaItem,
    key: String,
    size: (f32, f32),
    wide: bool,
    selected: bool,
) -> El {
    let (w, h) = size;
    let (id, kind, width) = card_art_spec(item, wide);
    let mut frame = col().key(key).w(w).min_w(w).h(h);
    let mut art = el().w(w).h(h);
    if let Some(img) = s.get_artwork(id, kind, width) {
        art = art.child(
            el().w_full()
                .h_full()
                .pixels_fit(img.pixels(), SurfaceFit::Fill),
        );
    } else {
        let id = id.to_owned();
        frame = frame.on_visible(move |app: &mut App, visible, _| {
            if visible {
                app.request_artwork(&id, kind, width)
            }
        });
        art = art.fill(p.spec.bg_card).child(
            col().w_full().h_full().padding(10.).child(spacer()).child(
                text(clean_display_title(&item.name))
                    .font(serif(15., 550., 19.))
                    .color(p.muted())
                    .wrap()
                    .max_lines(if h < 80. { 2 } else { 3 }),
            ),
        );
    }
    let progress = item.progress_fraction();
    if progress > 0. && !item.played {
        art = art.child(
            el().absolute(0., h - PROGRESS_H)
                .w(w)
                .h(PROGRESS_H)
                .fill(Color::BLACK.alpha(0.65))
                .child(
                    el().w((w * progress).max(PROGRESS_H))
                        .h(PROGRESS_H)
                        .fill(p.spec.accent),
                ),
        );
    }
    // An episode row spells out its master beside the thumbnail, so only cards repeat it here.
    let mut marks = if w >= 140. {
        picture_marks(item)
    } else {
        Vec::new()
    };
    if is_offline(s, item) {
        marks.push("Offline");
    }
    if !marks.is_empty() {
        art = art.child(art_chip(marks.join(" · ")).pin(None, Some(8.), Some(8.), None));
    }
    if item.is_youtube && item.runtime_secs > 0. && w >= 140. {
        art = art.child(art_chip(format_duration(item.runtime_secs)).pin(
            None,
            None,
            Some(8.),
            Some(PROGRESS_H + 7.),
        ));
    }
    frame = frame
        .child(clipped_content(PLATE_RADIUS, art))
        .child(specular_rim(PLATE_RADIUS, p.hair));
    if selected {
        // A dark inner edge separates the ring outside from pale artwork.
        frame = frame.child(
            el().absolute(0., 0.)
                .w_full()
                .h_full()
                .radius(PLATE_RADIUS)
                .border(1., Color::BLACK.alpha(0.5))
                .a11y_hidden(),
        );
    }
    plate(p, w, h, selected).child(frame)
}

/// Time left when partly watched, else the running time. Videos run to the second.
fn time_label(item: &MediaItem) -> Option<String> {
    let short = |secs| {
        if item.is_youtube {
            format_duration(secs)
        } else {
            format_runtime_short(secs)
        }
    };
    if !item.played && item.progress_fraction() > 0. {
        Some(format!("{} left", short(item.remaining_secs())))
    } else if item.runtime_secs > 0. {
        Some(short(item.runtime_secs))
    } else {
        None
    }
}

/// `Jul 7, 2026`. Reads the calendar date as written, so no time zone can move it a day.
fn upload_date(item: &MediaItem) -> Option<String> {
    let day = item.premiere_date.as_deref()?.get(..10)?;
    let date = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    Some(date.format("%b %-d, %Y").to_string())
}

fn is_container(item: &MediaItem) -> bool {
    matches!(item.item_type.as_str(), "Series" | "Season")
}

struct Caption {
    title: String,
    detail: String,
    /// Kept apart from `detail` so a long episode name can't push it out of view.
    time: Option<String>,
}

fn caption(item: &MediaItem) -> Caption {
    let partial = !item.played && item.progress_fraction() > 0.;
    let mut title = clean_display_title(&item.name);
    let mut detail = Vec::new();
    let mut time = time_label(item);
    if item.is_youtube {
        if is_container(item) {
            detail.push("channel".to_owned());
            time = None;
        } else {
            detail.extend(item.series_name.clone());
            detail.extend(upload_date(item));
            // The length is already on the thumbnail.
            time = time.filter(|_| partial);
        }
    } else if item.item_type == "Episode" {
        let series = item.series_name.as_deref();
        let name = clean_episode_title(&item.name, series, item.episode_number);
        let code = item.episode_code();
        let numbered = name
            .strip_prefix("Episode ")
            .is_some_and(|n| n.parse::<u32>().is_ok());
        let redundant = code.is_some() && numbered;
        detail.extend(code);
        if let Some(series) = series {
            title = clean_display_title(series);
            if !redundant {
                detail.push(name);
            }
        } else {
            title = name;
        }
    } else {
        detail.extend(item.production_year.map(|y| y.to_string()));
        if is_container(item) {
            let unwatched = item.unwatched_count.filter(|n| *n > 0);
            detail.extend(unwatched.map(|n| format!("{n} unwatched")));
            time = None;
        }
    }
    Caption {
        title,
        detail: detail.join(" · "),
        time,
    }
}

/// Play, queue and download over the foot of a card, shown on hover or selection. The keyboard
/// has Space, Q and D for these, so the card stays a single Tab stop.
fn quick_actions(s: &App, item: &MediaItem, title: &str, key_prefix: &str, shown: bool) -> El {
    let button = |verb: &str, glyph: &'static Icon, act: fn(&mut App, String)| {
        let id = item.id.clone();
        row()
            .key(format!("{key_prefix}-quick-{verb}-{id}"))
            .size(28., 28.)
            .radius(14.)
            .center_y()
            .justify_center()
            .cursor(Cursor::Pointer)
            .hover_fill(Color::WHITE.alpha(0.18))
            .on_press(move |app: &mut App| act(app, id.clone()))
            .focusable(false)
            .label(format!("{verb} {title}"))
            .child(icon(glyph, 15.).color(Color::srgb(IVORY)).a11y_hidden())
    };
    let mut pill = row()
        .padding(3.)
        .gap(2.)
        .radius(17.)
        .center_y()
        .fill(Color::srgb(0x0e0e11).alpha(0.84))
        .border(1., Color::WHITE.alpha(0.16))
        .child(button("play", &PLAY, |app, id| app.play_item(id, None)));
    // A series or season is not a file: it can start its next episode, but not be queued or saved.
    if !is_container(item) {
        pill = pill.child(button("queue", &icons::PLUS, |app, id| {
            app.send(DaemonReq::QueueAdd(id))
        }));
        if !is_offline(s, item) {
            pill = pill.child(button("download", &icons::DOWNLOAD, |app, id| {
                app.send(DaemonReq::DownloadAdd(id))
            }));
        }
    }
    if shown {
        pill
    } else {
        pill.group_opacity(0., 1.)
    }
}

pub fn media_card(
    s: &App,
    p: Paint,
    item: &MediaItem,
    key_prefix: &str,
    wide: bool,
    selected: bool,
) -> El {
    let wide = wide || item.is_youtube;
    let w = if wide { 264. } else { 164. };
    card_at_width(s, p, item, key_prefix, wide, selected, w)
}

fn card_at_width(
    s: &App,
    p: Paint,
    item: &MediaItem,
    key_prefix: &str,
    wide: bool,
    selected: bool,
    w: f32,
) -> El {
    let h = w * if wide { 9. / 16. } else { 1.5 };
    let Caption {
        title,
        detail,
        time,
    } = caption(item);
    let spoken = [
        title.as_str(),
        detail.as_str(),
        time.as_deref().unwrap_or(""),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(", ");
    let nav_id = item.id.clone();
    let mut card = col()
        .key(format!("{key_prefix}-card-{}", item.id))
        .w(w)
        .min_w(w)
        .gap(8.)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .label(spoken)
        .hover_group();
    if !is_container(item) {
        let prewarm_id = item.id.clone();
        card = card
            .hover_delays(PREWARM_DWELL, Duration::ZERO)
            .on_hover_change(move |app: &mut App, inside, _| {
                if inside {
                    app.send(DaemonReq::Prewarm(prewarm_id.clone()));
                }
            });
    }
    if key_prefix == "lib" {
        let select_id = item.id.clone();
        card = card
            .on_press(move |app: &mut App, tx: &mut Tx| {
                if let Route::Library(id) = &app.route
                    && let Some(idx) = app
                        .library_items
                        .get(id)
                        .and_then(|items| items.iter().position(|it| it.id == select_id))
                {
                    app.lib_selected = idx;
                    app.peek_focus = false;
                    app.sync_peek_for_selected_library_item();
                    tx.blur();
                }
            })
            .on_double_press(move |app: &mut App| app.navigate(Route::Detail(nav_id.clone())));
    } else {
        card = card.on_press(move |app: &mut App| app.navigate(Route::Detail(nav_id.clone())));
    }
    if !p.reduced_motion {
        card = card.hover_motion(motion::SNAPPY, motion::SNAPPY);
    }
    // The ring belongs to the print, so it lifts with it and leaves the caption alone.
    let mut print = still(
        s,
        p,
        item,
        format!("{key_prefix}-plate-{}", item.id),
        (w, h),
        wide,
        selected,
    );
    if w >= 140. {
        print = print.child(quick_actions(s, item, &title, key_prefix, selected).pin(
            Some(8.),
            None,
            None,
            Some(PROGRESS_H + 8.),
        ));
    }
    let quiet = |copy: String| text(copy).font(num(11.5, 450., 15.)).color(p.muted());
    // Fixed line heights keep a row of cards level when one has nothing to say.
    let mut second = row().w_full().h(15.).gap(4.).center_y();
    if !detail.is_empty() {
        let separated = time.is_some();
        second = second.child(quiet(detail).truncate().shrink().min_w(0.));
        if separated {
            second = second.child(quiet("·".into()));
        }
    }
    if let Some(time) = time {
        second = second.child(quiet(time));
    }
    card.child(print).child(
        col()
            .w(w)
            .gap(2.)
            .child(
                text(title)
                    .h(17.)
                    .font(sans(13., 550., 17.))
                    .color(p.text())
                    .truncate(),
            )
            .child(second),
    )
}

fn master_label(item: &MediaItem) -> Option<String> {
    let master = item.video_badge().filter(|m| !m.is_empty())?;
    // Height alone classifies a 3840x1600 scope master as 1080p.
    Some(if video_stream(item).is_some_and(is_uhd) {
        master.replacen("1080p", "4K", 1)
    } else {
        master
    })
}

fn facts(item: &MediaItem, include_master: bool) -> Vec<(&'static str, String)> {
    let mut fields = Vec::new();
    if let Some(date) = upload_date(item).filter(|_| item.is_youtube) {
        fields.push(("uploaded", date));
    } else if let Some(year) = item.production_year {
        fields.push(("year", year.to_string()));
    }
    if item.runtime_secs > 0. {
        let runtime = if item.is_youtube {
            format_duration(item.runtime_secs)
        } else {
            format_runtime_short(item.runtime_secs)
        };
        fields.push(("runtime", runtime));
    }
    if let Some(r) = item.community_rating {
        fields.push(("rating", format!("{r:.1}")));
    }
    if include_master && let Some(master) = master_label(item) {
        fields.push(("master", master));
    }
    fields
}

fn sentence_case(label: &str) -> String {
    let mut chars = label.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// Ruled strip of facts. Each takes the width of its content and wraps to a new line whole.
pub fn catalog_register(p: Paint, fields: &[(&str, String)]) -> El {
    let mut strip = row().w_full().flex_wrap().gaps(10., 28.).py(11.);
    for (label, value) in fields {
        strip = strip.child(
            col()
                .shrink()
                .min_w(0.)
                .max_w(340.)
                .gap(2.)
                .child(
                    text(sentence_case(label))
                        .font(sans(11.5, 450., 15.))
                        .color(p.muted())
                        .truncate(),
                )
                .child(
                    text(value.clone())
                        .font(num(13., 500., 17.))
                        .color(p.text())
                        .wrap()
                        .max_lines(2),
                ),
        );
    }
    col()
        .w_full()
        .child(p.divider())
        .child(strip)
        .child(p.divider())
}

/// `(role, how many when compact, how many in full)`, in reading order.
const CREDIT_ROLES: [(&str, usize, usize); 6] = [
    ("director", 2, 4),
    ("studio", 2, 4),
    ("cast", 6, 12),
    ("writer", 0, 4),
    ("composer", 0, 2),
    ("producer", 0, 2),
];

fn credit_role(kind: &str) -> &'static str {
    ["director", "writer", "composer", "producer"]
        .into_iter()
        .find(|role| kind.eq_ignore_ascii_case(role))
        .unwrap_or("cast")
}

/// People and studios by role, each name a link to its page.
fn credits(p: Paint, item: &MediaItem, compact: bool) -> Option<El> {
    let link = |role: &str, name: &str| {
        let route = if role == "studio" {
            Route::Studio(name.to_owned())
        } else {
            Route::Person(name.to_owned())
        };
        row()
            .key(format!("credit-{role}-{name}"))
            .h(26.)
            .max_w_full()
            .px(8.)
            .radius(6.)
            .center_y()
            .cursor(Cursor::Pointer)
            .fill(p.spec.ink.alpha(0.045))
            .hover_fill(p.spec.ink.alpha(if p.dark() { 0.11 } else { 0.08 }))
            .focusable(true)
            .focus_ring(2., 2., p.spec.accent)
            .label(format!("{name}, {role}"))
            .on_press(move |app: &mut App| app.navigate(route.clone()))
            .child(
                text(name.to_owned())
                    .font(sans(12.5, 500., 16.))
                    .color(p.text())
                    .truncate(),
            )
    };
    let mut groups = Vec::new();
    for (role, few, many) in CREDIT_ROLES {
        let mut names: Vec<&str> = Vec::new();
        let listed: Vec<&str> = if role == "studio" {
            item.studios.iter().map(String::as_str).collect()
        } else {
            let people = item.people.iter().filter(|x| credit_role(&x.kind) == role);
            people.map(|x| x.name.as_str()).collect()
        };
        for name in listed {
            if !name.trim().is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
        names.truncate(if compact { few } else { many });
        if names.is_empty() {
            continue;
        }
        let links = names.into_iter().fold(
            row().grow(1.).min_w(0.).flex_wrap().gap(6.),
            |wrap, name| wrap.child(link(role, name)),
        );
        let label_w = if compact { 58. } else { 80. };
        groups.push(
            row()
                .w_full()
                .gap(8.)
                .child(
                    text(sentence_case(role))
                        .w(label_w)
                        .min_w(label_w)
                        .pt(5.)
                        .font(sans(11.5, 450., 15.))
                        .color(p.muted()),
                )
                .child(links),
        );
    }
    (!groups.is_empty()).then(|| groups.into_iter().fold(col().w_full().gap(8.), El::child))
}
