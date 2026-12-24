use rune::{El, ScrollSpec, col, el, row, spacer, text};
use rune_ui::{Button, ButtonSize, ButtonTone, EmptyState, Paint, icons};

use runefin_core::models::{MediaItem, format_runtime_short};

use super::{backdrop, catalog_register, facts, media_card, secondary};
use crate::client::DaemonReq;
use crate::state::{App, Route};
use crate::theme::{clean_display_title, num, primary_cta, sans, serif};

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
                Button::new(format!(
                    "{} · {}",
                    clean_display_title(&entry.title),
                    entry.subtitle
                ))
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
                .child(el().w_full().scroll_x().scroll_x_wheel(true).child(q_row)),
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
    let resume = item.position_secs > 10. && !item.played;
    let episode = item.item_type == "Episode";
    let heading = if episode {
        item.series_name.as_deref().unwrap_or(&item.name)
    } else {
        &item.name
    };
    let mut line = vec![
        if resume {
            "continue watching"
        } else if episode {
            "next up"
        } else {
            "featured in archive"
        }
        .to_string(),
    ];
    if episode {
        if let Some(code) = item.episode_code() {
            line.push(code);
        }
        if item.series_name.is_some() {
            line.push(clean_display_title(&item.name));
        }
    }
    if resume && item.remaining_secs() > 0. {
        line.push(format!(
            "{} left",
            format_runtime_short(item.remaining_secs())
        ));
    }
    let play_id = item.id.clone();
    let q_id = item.id.clone();
    let dl_id = item.id.clone();
    let detail_id = item.series_id.clone().unwrap_or_else(|| item.id.clone());
    let mut play = primary_cta(
        "hero-play",
        if resume { "Resume" } else { "Play" },
        Some("Enter"),
        p,
    )
    .on_press(move |app: &mut App| app.play_item(play_id.clone(), None));
    if s.home_shelf == 0 {
        play = play
            .border(2., p.spec.accent)
            .shadow(0., 18., p.spec.accent.alpha(0.28));
    }
    let actions = row()
        .w_full()
        .wrap()
        .gap(9.)
        .pt(7.)
        .child(play)
        .child(
            secondary("hero-details", "Details", None, p)
                .on_press(move |app: &mut App| app.navigate(Route::Detail(detail_id.clone()))),
        )
        .child(
            secondary("hero-queue", "Queue", Some("Q"), p)
                .on_press(move |app: &mut App| app.send(DaemonReq::QueueAdd(q_id.clone()))),
        )
        .child(
            secondary("hero-dl", "Download", Some("D"), p)
                .on_press(move |app: &mut App| app.send(DaemonReq::DownloadAdd(dl_id.clone()))),
        );
    let mut overlay = col()
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .px(32.)
        .pb(26.)
        .gap(10.)
        .child(spacer())
        .child(
            text(line.join(" · "))
                .font(num(13., 600., 17.))
                .color(p.spec.accent)
                .truncate(),
        )
        .child(
            text(clean_display_title(heading))
                .font(serif(36., 600., 42.))
                .color(p.text())
                .wrap()
                .max_lines(2)
                .max_w(740.),
        );
    if let Some(overview) = item.overview.as_ref().filter(|o| !o.is_empty()) {
        overlay = overlay.child(
            text(overview.clone())
                .font(sans(14., 430., 21.))
                .color(p.text().alpha(0.84))
                .max_w(620.)
                .wrap()
                .max_lines(2),
        );
    }
    let mut band = col().w_full().child(
        backdrop(s, p, item, 400., false)
            .key("hero-band")
            .child(overlay.child(actions)),
    );
    let mut fields = facts(item, true);
    if let Some(studio) = item.studios.first() {
        fields.push(("studio", studio.clone()));
    }
    if !fields.is_empty() {
        band = band.child(col().w_full().px(28.).child(catalog_register(p, &fields)));
    }
    band
}

fn shelf(s: &App, p: Paint, key: &str, title: &str, items: &[MediaItem], wide: bool) -> El {
    let index = match key {
        "continue-watching" => 1,
        "next-up" => 2,
        _ => 3,
    };
    let mut strip = row().gap(16.).px(28.).py(10.);
    for (i, it) in items.iter().enumerate() {
        strip = strip.child(media_card(
            s,
            p,
            it,
            key,
            wide,
            s.home_shelf == index && s.home_col == i,
        ));
    }
    col()
        .key(format!("shelf-{key}"))
        .w_full()
        .child(
            row()
                .w_full()
                .px(28.)
                .gap(12.)
                .center_y()
                .child(text(title).font(sans(16., 600., 22.)).color(p.text()))
                .child(
                    text(items.len().to_string())
                        .font(num(12., 500., 16.))
                        .color(p.muted()),
                ),
        )
        .child(
            el().key(format!("shelf-scroll-{key}"))
                .w_full()
                .scroll_x()
                .scroll_x_wheel(true)
                .child(strip),
        )
}
