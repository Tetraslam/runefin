use rune::{Color, El, ScrollSpec, SurfaceFit, col, el, row, spacer, text};
use rune_ui::{Button, ButtonSize, ButtonTone, EmptyState, Paint, icons};

use runefin_core::models::{MediaItem, format_runtime_short};

use crate::client::DaemonReq;
use crate::state::{App, Route};
use crate::views::{catalog_register, media_card};

pub fn view(s: &App, p: Paint) -> El {
    let Some(ref home) = s.home else {
        return col()
            .w_full()
            .h_full()
            .padding(32.0)
            .child(
                EmptyState::new("home-connecting", &icons::REFRESH, "Connecting to runefind…")
                    .description("Syncing your local SQLite catalog from tetrapod. Start `runefind` if it isn't running yet.")
                    .action(
                        Button::new("Retry sync")
                            .key("retry-sync")
                            .tone(ButtonTone::Primary)
                            .on_press(|app: &mut App| app.send(DaemonReq::TriggerSync))
                            .build(p),
                    )
                    .build(p),
            );
    };

    let mut content = col().w_full().gap(30.0).pb(48.0);

    if let Some(ref hero) = home.hero {
        content = content.child(hero_band(s, p, hero));
    }

    if !home.continue_watching.is_empty() {
        content = content.child(shelf(
            s,
            p,
            "continue-watching",
            "continue watching",
            &home.continue_watching,
            true,
        ));
    }

    if !home.next_up.is_empty() {
        content = content.child(shelf(s, p, "next-up", "next up", &home.next_up, true));
    }

    if !home.queue.is_empty() {
        let mut q_row = row().gap(10.0).px(28.0);
        for entry in home.queue.iter().take(6) {
            let id = entry.item_id.clone();
            q_row = q_row.child(
                Button::new(format!("{} · {}", entry.title, entry.subtitle))
                    .key(format!("home-q-{}", entry.id))
                    .size(ButtonSize::Small)
                    .on_press(move |app: &mut App| app.play_item(id.clone(), None))
                    .build(p),
            );
        }
        content = content.child(
            col()
                .w_full()
                .gap(10.0)
                .child(row().px(28.0).child(p.section_label("tonight's queue")))
                .child(q_row),
        );
    }

    if !home.recently_added.is_empty() {
        content = content.child(shelf(
            s,
            p,
            "recently-added",
            "recently added",
            &home.recently_added,
            false,
        ));
    }

    col()
        .key("home-scroll")
        .w_full()
        .h_full()
        .scroll(ScrollSpec::default())
        .child(content)
}

fn hero_band(s: &App, p: Paint, item: &MediaItem) -> El {
    let hero_h = 340.0;
    let art_id = item.poster_item_id();

    let mut backdrop = el()
        .key(format!("hero-bg-{}", item.id))
        .w_full()
        .h(hero_h)
        .fill(p.spec.bg_card);

    if let Some(img) = s.get_artwork(art_id, "Backdrop", 1280) {
        backdrop = backdrop.child(
            el().w_full()
                .h_full()
                .pixels_fit(img.pixels(), SurfaceFit::Fill),
        );
    }

    let scrim = el()
        .absolute(0.0, 0.0)
        .w_full()
        .h(hero_h)
        .fill(Color::srgba_u8(
            11,
            11,
            12,
            if p.dark() { 168 } else { 145 },
        ));

    let heading = if item.item_type == "Episode" {
        item.series_name
            .clone()
            .unwrap_or_else(|| item.name.clone())
    } else {
        item.name.clone()
    };

    let eyebrow = if item.item_type == "Episode" {
        let code = item.episode_code().unwrap_or_default();
        if item.position_secs > 10.0 {
            format!(
                "continue watching · {code} {} · {} left",
                item.name,
                format_runtime_short(item.remaining_secs())
            )
        } else {
            format!("next up · {code} {}", item.name)
        }
    } else if item.position_secs > 10.0 {
        format!(
            "continue watching · {} left",
            format_runtime_short(item.remaining_secs())
        )
    } else {
        "featured in archive".into()
    };

    let play_id = item.id.clone();
    let detail_id = item.series_id.clone().unwrap_or_else(|| item.id.clone());
    let dl_id = item.id.clone();
    let q_id = item.id.clone();

    let play_label = if item.position_secs > 10.0 {
        "Resume"
    } else {
        "Play"
    };

    let mut reg_fields: Vec<(&str, String)> = Vec::new();
    if let Some(y) = item.production_year {
        reg_fields.push(("year", y.to_string()));
    }
    if item.runtime_secs > 60.0 {
        reg_fields.push(("runtime", format_runtime_short(item.runtime_secs)));
    }
    if let Some(vb) = item.video_badge() {
        reg_fields.push(("master", vb));
    }
    if let Some(st) = item.studios.first() {
        reg_fields.push(("studio", st.clone()));
    }

    let overlay = col()
        .absolute(0.0, 0.0)
        .w_full()
        .h(hero_h)
        .px(32.0)
        .py(26.0)
        .gap(12.0)
        .child(spacer())
        .child(text(eyebrow).font(p.meta()).color(p.spec.accent))
        .child(
            text(heading)
                .font(p.headline())
                .color(Color::srgb(0xf4f0e8))
                .max_lines(2),
        )
        .child(
            item.overview
                .as_deref()
                .filter(|o| !o.is_empty())
                .map(|o| {
                    text(o.to_string())
                        .font(p.description())
                        .color(Color::srgba_u8(232, 227, 218, 220))
                        .max_lines(2)
                        .max_w(680.0)
                })
                .unwrap_or_else(|| el().h(0.0)),
        )
        .child(
            row()
                .gap(10.0)
                .pt(4.0)
                .center_y()
                .child(
                    Button::new(play_label)
                        .key("hero-play")
                        .tone(ButtonTone::Primary)
                        .on_press(move |app: &mut App| app.play_item(play_id.clone(), None))
                        .build(p),
                )
                .child(
                    Button::new("Details")
                        .key("hero-details")
                        .on_press(move |app: &mut App| {
                            app.navigate(Route::Detail(detail_id.clone()))
                        })
                        .build(p),
                )
                .child(
                    Button::new("Queue")
                        .key("hero-queue")
                        .on_press(move |app: &mut App| app.send(DaemonReq::QueueAdd(q_id.clone())))
                        .build(p),
                )
                .child(
                    Button::new("Download")
                        .key("hero-dl")
                        .on_press(move |app: &mut App| {
                            app.send(DaemonReq::DownloadAdd(dl_id.clone()))
                        })
                        .build(p),
                ),
        );

    let mut wrap = col().w_full().gap(0.0).child(
        el().w_full()
            .h(hero_h)
            .child(backdrop)
            .child(scrim)
            .child(overlay),
    );

    if !reg_fields.is_empty() {
        wrap = wrap.child(
            col()
                .px(28.0)
                .pt(14.0)
                .child(catalog_register(p, &reg_fields)),
        );
    }
    wrap
}

fn shelf(s: &App, p: Paint, key: &str, title: &str, items: &[MediaItem], wide: bool) -> El {
    let mut strip = row().gap(16.0).px(28.0).pb(6.0);
    for it in items.iter().take(16) {
        strip = strip.child(media_card(s, p, it, key, wide));
    }

    col()
        .key(format!("shelf-{key}"))
        .w_full()
        .gap(12.0)
        .child(
            row()
                .w_full()
                .px(28.0)
                .center_y()
                .child(p.section_label(title))
                .child(spacer())
                .child(
                    text(format!("{} items", items.len()))
                        .font(p.meta())
                        .color(p.faint()),
                ),
        )
        .child(el().w_full().scroll_x().scroll_x_wheel(true).child(strip))
}
