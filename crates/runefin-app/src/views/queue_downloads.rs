use rune::{El, ScrollSpec, col, row, spacer, text};
use rune_ui::{Button, ButtonSize, ButtonTone, EmptyState, ListRow, Paint, Tone, icons};

use runefin_core::models::format_runtime_short;

use crate::client::DaemonReq;
use crate::state::App;

pub fn view_queue(s: &App, p: Paint) -> El {
    let header = row()
        .w_full()
        .px(28.0)
        .py(16.0)
        .gap(12.0)
        .center_y()
        .child(text("tonight's queue").font(p.headline()).color(p.text()))
        .child(
            text(format!("{} items", s.queue.len()))
                .font(p.tabular(p.meta()))
                .color(p.faint()),
        )
        .child(spacer())
        .child(
            Button::new("Play next")
                .key("q-play-next")
                .tone(ButtonTone::Primary)
                .size(ButtonSize::Small)
                .on_press(|app: &mut App| app.send(DaemonReq::QueuePopAndPlay))
                .build(p),
        )
        .child(
            Button::new("Clear queue")
                .key("q-clear")
                .size(ButtonSize::Small)
                .on_press(|app: &mut App| app.send(DaemonReq::QueueClear))
                .build(p),
        );

    let list = if s.queue.is_empty() {
        col().padding(32.0).child(
            EmptyState::new("queue-empty", &icons::INBOX, "Queue is empty")
                .description("Mix movies, anime episodes, and YouTube videos into one stack. Press Queue on any card or run `runefin queue add <id>`.")
                .build(p),
        )
    } else {
        let mut c = col().w_full().px(28.0).py(12.0).gap(4.0);
        for (idx, entry) in s.queue.iter().enumerate() {
            let play_id = entry.item_id.clone();
            let rm_id = entry.id;
            let row_el = ListRow::new(
                format!("q-row-{}", entry.id),
                format!("{}.  {}", idx + 1, entry.title),
            )
            .secondary(entry.subtitle.clone())
            .trailing(if entry.runtime_secs > 60.0 {
                format_runtime_short(entry.runtime_secs)
            } else {
                String::new()
            })
            .build(p);
            c = c.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        rune::el()
                            .grow(1.0)
                            .min_w(0.0)
                            .on_press(move |app: &mut App| app.play_item(play_id.clone(), None))
                            .child(row_el),
                    )
                    .child(
                        Button::new("Remove")
                            .key(format!("q-rm-{}", entry.id))
                            .size(ButtonSize::Small)
                            .on_press(move |app: &mut App| app.send(DaemonReq::QueueRemove(rm_id)))
                            .build(p),
                    ),
            );
        }
        c
    };

    col()
        .w_full()
        .h_full()
        .child(header)
        .child(p.divider())
        .child(
            col()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

pub fn view_downloads(s: &App, p: Paint) -> El {
    let total_mib: u64 = s
        .downloads
        .iter()
        .map(|d| d.bytes_downloaded / (1024 * 1024))
        .sum();

    let header = row()
        .w_full()
        .px(28.0)
        .py(16.0)
        .gap(12.0)
        .center_y()
        .child(text("offline downloads").font(p.headline()).color(p.text()))
        .child(
            text(format!(
                "{} files · {} MiB on disk",
                s.downloads.len(),
                total_mib
            ))
            .font(p.tabular(p.meta()))
            .color(p.faint()),
        )
        .child(spacer())
        .child(
            Button::new("Refresh")
                .key("dl-refresh")
                .size(ButtonSize::Small)
                .on_press(|app: &mut App| app.send(DaemonReq::FetchDownloads))
                .build(p),
        );

    let list = if s.downloads.is_empty() {
        col().padding(32.0).child(
            EmptyState::new("dl-empty", &icons::DOWNLOAD, "No offline downloads yet")
                .description("Click Download on any movie or episode to cache the raw original file locally. Plays transparently offline and syncs progress back to tetrapod.")
                .build(p),
        )
    } else {
        let mut c = col().w_full().px(28.0).py(12.0).gap(6.0);
        for d in &s.downloads {
            let play_id = d.item_id.clone();
            let rm_id = d.item_id.clone();
            let got = d.bytes_downloaded / (1024 * 1024);
            let tot = d.total_bytes / (1024 * 1024);
            let size_label = if tot > 0 {
                format!("{got} / {tot} MiB")
            } else {
                format!("{got} MiB")
            };
            let tone = match d.status.as_str() {
                "completed" => Tone::Success,
                "downloading" => Tone::Accent,
                "failed" => Tone::Danger,
                _ => Tone::Muted,
            };
            let row_el = ListRow::new(format!("dl-row-{}", d.item_id), d.title.clone())
                .secondary(d.subtitle.clone())
                .tag(d.status.clone(), tone)
                .trailing(size_label)
                .build(p);
            c = c.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        rune::el()
                            .grow(1.0)
                            .min_w(0.0)
                            .on_press(move |app: &mut App| app.play_item(play_id.clone(), None))
                            .child(row_el),
                    )
                    .child(
                        Button::new("Delete")
                            .key(format!("dl-rm-{}", d.item_id))
                            .size(ButtonSize::Small)
                            .tone(ButtonTone::Danger)
                            .on_press(move |app: &mut App| {
                                app.send(DaemonReq::DownloadRemove(rm_id.clone()))
                            })
                            .build(p),
                    ),
            );
        }
        c
    };

    col()
        .w_full()
        .h_full()
        .child(header)
        .child(p.divider())
        .child(
            col()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}
