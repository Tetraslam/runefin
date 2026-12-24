pub mod admin;
pub mod detail;
pub mod home;
pub mod library;
pub mod player;
pub mod queue_downloads;
pub mod settings;
pub mod syncplay;

use crate::theme::{
    clean_display_title, ghost_action, glass_cta, hero_vignette_left, hero_vignette_vertical, num,
    sans, serif,
};
use rune::tok::{TextStyle, motion};
use rune::{Color, Cursor, El, SurfaceFit, Tx, col, el, row, spacer, text};
use rune_ui::Paint;

use runefin_core::models::{MediaItem, format_runtime_short};

use crate::client::DaemonReq;
use crate::state::{App, Route};

/// Single source of truth for card artwork `(item_id, kind, width)` so prefetch and render keys always match 100%.
pub fn card_art_spec(item: &MediaItem, wide: bool) -> (&str, &'static str, u32) {
    if wide || item.is_youtube {
        if item.item_type == "Episode" || item.is_youtube {
            // Jellyfin stores 16:9 episode stills & Pinchflat thumbnails as `Primary` on the episode itself.
            if item.primary_image_tag.is_some() {
                (item.id.as_str(), "Primary", 480)
            } else if let Some(ref sid) = item.series_id {
                (sid.as_str(), "Backdrop", 480)
            } else {
                (item.id.as_str(), "Primary", 480)
            }
        } else if item.backdrop_image_tag.is_some() {
            (item.poster_item_id(), "Backdrop", 480)
        } else if item.thumb_image_tag.is_some() {
            (item.poster_item_id(), "Thumb", 480)
        } else {
            (item.poster_item_id(), "Primary", 480)
        }
    } else {
        (item.poster_item_id(), "Primary", 320)
    }
}

fn backdrop(s: &App, p: Paint, item: &MediaItem, height: f32, peek: bool) -> El {
    let id = item.poster_item_id();
    let mut band = el().w_full().h(height).fill(p.spec.bg_card);
    let (fallback, kind, w) = card_art_spec(item, true);
    if let Some(img) = s
        .get_artwork(id, "Backdrop", if peek { 800 } else { 1280 })
        .or_else(|| s.get_artwork(id, "Backdrop", 1280))
        .or_else(|| s.get_artwork(fallback, kind, w))
    {
        band = band.child(
            el().absolute(0., 0.)
                .w_full()
                .h_full()
                .pixels_fit(img.pixels(), SurfaceFit::Fill),
        );
    }
    band = band.child(hero_vignette_vertical(p.spec.bg_panel));
    if peek {
        band
    } else {
        band.child(hero_vignette_left(p.spec.bg_panel))
    }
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

fn plate(p: Paint, w: f32, h: f32, selected: bool) -> El {
    let depth = if p.dark() { 1.0 } else { 0.36 };
    let plate = el()
        .w(w)
        .h(h)
        .radius(8.)
        .fill(p.spec.bg_card)
        .shadow(2.0, 8.0, Color::BLACK.alpha(0.38 * depth))
        .shadow(10.0, 24.0, Color::BLACK.alpha(0.32 * depth));
    if selected {
        plate.shadow(0., 16., p.spec.accent.alpha(0.32))
    } else {
        plate
    }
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
    let mut content = el().key(key).w(w).h(h).clip_rounded(8.);
    if let Some(img) = s.get_artwork(id, kind, width) {
        content = content.child(
            el().w_full()
                .h_full()
                .pixels_fit(img.pixels(), SurfaceFit::Fill),
        );
    } else {
        let id = id.to_owned();
        content = content
            .on_visible(move |app: &mut App, visible, _| {
                if visible {
                    app.request_artwork(&id, kind, width)
                }
            })
            .child(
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
        content = content.child(
            el().absolute(0., h - 3.)
                .w(w)
                .h(3.)
                .fill(Color::BLACK.alpha(0.65))
                .child(el().w(w * progress).h(3.).fill(p.spec.accent)),
        );
    }
    if item.offline_status.as_deref() == Some("completed") {
        content = content.child(
            el().absolute(w - 17., 9.)
                .size(8., 8.)
                .radius(4.)
                .fill(Color::srgb(0x57d7a2))
                .border(1., Color::BLACK.alpha(0.38)),
        );
    }
    let rim = el()
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .radius(8.)
        .border(1., Color::WHITE.alpha(0.16));
    let frame = if selected {
        rim.border(2., p.spec.accent)
    } else {
        rim
    };
    content.child(frame)
}

fn time_label(item: &MediaItem) -> Option<String> {
    if !item.played && item.progress_fraction() > 0. {
        Some(format!(
            "{} left",
            format_runtime_short(item.remaining_secs())
        ))
    } else if item.runtime_secs > 0. {
        Some(format_runtime_short(item.runtime_secs))
    } else {
        None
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
    let episode = item.item_type == "Episode" && !item.is_youtube;
    let title = if episode {
        item.series_name.as_deref().unwrap_or(&item.name)
    } else {
        &item.name
    };
    let marker = if episode {
        item.episode_code()
    } else {
        item.production_year.map(|y| y.to_string())
    };
    let sub = [marker, time_label(item)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let nav_id = item.id.clone();
    let prewarm_id = item.id.clone();
    let mut card = col()
        .key(format!("{key_prefix}-card-{}", item.id))
        .w(w)
        .min_w(w)
        .gap(8.)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2., 2., p.spec.accent)
        .on_hover(move |app: &mut App| app.send(DaemonReq::Prewarm(prewarm_id.clone())));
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
                    app.sync_peek_for_selected_library_item();
                    tx.blur();
                }
            })
            .on_double_press(move |app: &mut App| app.navigate(Route::Detail(nav_id.clone())));
    } else {
        card = card.on_press(move |app: &mut App| app.navigate(Route::Detail(nav_id.clone())));
    }
    if !p.reduced_motion {
        card = card.motion(motion::SNAPPY).hover_scale(1.028);
    }
    card.child(plate(p, w, h, selected).child(still(
        s,
        p,
        item,
        format!("{key_prefix}-plate-{}", item.id),
        (w, h),
        wide,
        selected,
    )))
    .child(
        col()
            .w(w)
            .gap(2.)
            .child(
                text(clean_display_title(title))
                    .font(sans(13., 550., 17.))
                    .color(p.text())
                    .truncate(),
            )
            .child(
                text(sub)
                    .font(num(11.5, 450., 15.))
                    .color(p.muted())
                    .truncate(),
            ),
    )
}

fn facts(item: &MediaItem, include_master: bool) -> Vec<(&'static str, String)> {
    let mut fields = Vec::new();
    if let Some(year) = item.production_year {
        fields.push(("year", year.to_string()));
    }
    if item.runtime_secs > 0. {
        fields.push(("runtime", format_runtime_short(item.runtime_secs)));
    }
    if let Some(r) = item.community_rating {
        fields.push(("rating", format!("{r:.1}")));
    }
    if include_master && let Some(master) = item.video_badge() {
        fields.push(("master", master));
    }
    fields
}

pub fn catalog_register(p: Paint, fields: &[(&str, String)]) -> El {
    let mut strip = row().w_full().center_y().py(11.);
    for (i, (label, value)) in fields.iter().enumerate() {
        if i > 0 {
            strip = strip.child(el().w(p.hair).h(31.).fill(p.spec.border));
        }
        strip = strip.child(
            col()
                .grow(1.)
                .min_w(0.)
                .px(10.)
                .gap(3.)
                .child(
                    text(label.to_ascii_uppercase())
                        .font(TextStyle {
                            tracking: 0.115,
                            ..sans(9.5, 600., 13.)
                        })
                        .color(p.muted())
                        .truncate(),
                )
                .child(
                    text(value.clone())
                        .font(num(13., 520., 17.))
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

fn credits(p: Paint, item: &MediaItem, compact: bool) -> Option<El> {
    let mut chips = Vec::new();
    let mut add = |role: &str, name: &str, route: Route| {
        let chip = ghost_action(
            format!("credit-{}-{name}", chips.len()),
            format!("{role} · {name}"),
            None,
            p,
        )
        .fill(p.spec.ink.alpha(0.045))
        .on_press(move |app: &mut App| app.navigate(route.clone()));
        chips.push(chip);
    };
    let directors =
        |person: &&runefin_core::models::PersonCredit| person.kind.eq_ignore_ascii_case("Director");
    for person in item.people.iter().filter(directors) {
        add("director", &person.name, Route::Person(person.name.clone()));
    }
    for studio in item.studios.iter().take(if compact { 2 } else { 4 }) {
        add("studio", studio, Route::Studio(studio.clone()));
    }
    if !compact {
        for person in item.people.iter().filter(|x| !directors(x)).take(10) {
            add(
                if person.kind.is_empty() {
                    "cast"
                } else {
                    &person.kind
                },
                &person.name,
                Route::Person(person.name.clone()),
            );
        }
    }
    (!chips.is_empty()).then(|| {
        chips
            .into_iter()
            .fold(row().w_full().flex_wrap().gap(6.), El::child)
    })
}
