pub mod admin;
pub mod detail;
pub mod home;
pub mod library;
pub mod player;
pub mod queue_downloads;
pub mod settings;
pub mod syncplay;

use rune::{Color, Cursor, El, SurfaceFit, Tx, col, el, row, spacer, text};
use rune_ui::{Paint, SurfaceLevel, surface};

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

/// Reserved-dimension poster (2:3) or YouTube/episode card (16:9) so nothing ever shifts.
pub fn media_card(s: &App, p: Paint, item: &MediaItem, key_prefix: &str, wide: bool) -> El {
    let (w, h) = if wide || item.is_youtube {
        (264.0, 148.0)
    } else {
        (164.0, 246.0)
    };
    let (art_id, art_kind, art_w) = card_art_spec(item, wide);

    let mut plate = p
        .corner(
            el().key(format!("{key_prefix}-plate-{}", item.id))
                .w(w)
                .h(h),
            p.m.radii.md,
        )
        .fill(p.spec.bg_card)
        .border(p.hair.max(1.0), p.spec.border)
        .clip_rounded(p.round(p.m.radii.md));

    if let Some(img) = s.get_artwork(art_id, art_kind, art_w) {
        plate = plate.child(
            el().key(format!("{key_prefix}-img-{}", item.id))
                .w_full()
                .h_full()
                .pixels_fit(img.pixels(), SurfaceFit::Fill),
        );
    } else {
        // Quiet typographic monograph placeholder while artwork decodes.
        plate = plate.child(
            col().w_full().h_full().padding(14.0).child(spacer()).child(
                text(item.name.clone())
                    .font(p.display())
                    .color(p.faint())
                    .wrap()
                    .max_lines(3),
            ),
        );
    }

    // Subtle progress hairline along the bottom edge if partially watched.
    let prog = item.progress_fraction();
    if prog > 0.01 && !item.played {
        plate = plate.child(
            el().key(format!("{key_prefix}-prog-bg-{}", item.id))
                .absolute(0.0, h - 3.0)
                .w(w)
                .h(3.0)
                .fill(Color::srgba_u8(0, 0, 0, 160))
                .child(el().w(w * prog).h(3.0).fill(p.spec.accent)),
        );
    }

    // Subtle offline dot in top-right when cached locally.
    if item.offline_status.as_deref() == Some("completed") {
        plate = plate.child(
            el().absolute(w - 16.0, 8.0)
                .size(8.0, 8.0)
                .radius(4.0)
                .fill(p.k.c.success.fg),
        );
    }

    let title = if item.item_type == "Episode" && !item.is_youtube {
        item.series_name
            .clone()
            .unwrap_or_else(|| item.name.clone())
    } else {
        item.name.clone()
    };

    let sub = if item.item_type == "Episode" && !item.is_youtube {
        let code = item.episode_code().unwrap_or_default();
        if prog > 0.01 {
            format!(
                "{code} · {} left",
                format_runtime_short(item.remaining_secs())
            )
        } else {
            format!("{code} · {}", item.name)
        }
    } else if prog > 0.01 {
        format!("{} left", format_runtime_short(item.remaining_secs()))
    } else if let Some(y) = item.production_year {
        if item.runtime_secs > 60.0 {
            format!("{y} · {}", format_runtime_short(item.runtime_secs))
        } else {
            y.to_string()
        }
    } else if item.runtime_secs > 60.0 {
        format_runtime_short(item.runtime_secs)
    } else {
        item.item_type.to_ascii_lowercase()
    };

    let nav_id = item.id.clone();
    let prewarm_id = item.id.clone();

    col()
        .key(format!("{key_prefix}-card-{}", item.id))
        .w(w)
        .gap(7.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, 2.0, p.k.c.border_focus)
        .on_hover(move |app: &mut App| {
            app.send(DaemonReq::Prewarm(prewarm_id.clone()));
        })
        .on_press(move |app: &mut App, _tx: &mut Tx| {
            app.navigate(Route::Detail(nav_id.clone()));
        })
        .child(plate)
        .child(
            col()
                .w(w)
                .gap(2.0)
                .child(text(title).font(p.strong()).color(p.text()).truncate())
                .child(text(sub).font(p.meta()).color(p.muted()).truncate()),
        )
}

/// Ruled archival catalog register strip (`YEAR | RUNTIME | VIDEO | AUDIO/SUB`).
pub fn catalog_register(p: Paint, fields: &[(&str, String)]) -> El {
    let mut r = row().w_full().gap(0.0);
    for (idx, (label, val)) in fields.iter().enumerate() {
        if idx > 0 {
            r = r.child(el().w(p.hair.max(1.0)).h(38.0).fill(p.spec.border));
        }
        r = r.child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .px(14.0)
                .py(8.0)
                .gap(2.0)
                .child(
                    text(label.to_ascii_uppercase())
                        .font(p.tag())
                        .color(p.faint())
                        .truncate(),
                )
                .child(
                    text(val.clone())
                        .font(p.tabular(p.row_title()))
                        .color(p.text())
                        .truncate(),
                ),
        );
    }
    surface::apply(
        col()
            .w_full()
            .fill(p.spec.bg_card)
            .border(p.hair.max(1.0), p.spec.border)
            .child(r),
        p,
        SurfaceLevel::Card,
        p.m.radii.md,
    )
}
