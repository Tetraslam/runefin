use rune::{Cursor, El, ScrollSpec, col, el, row, spacer, text};
use rune_ui::{EmptyState, Paint, StatusPill, Tone, icons};
use runefin_core::models::{DownloadJob, format_duration};

use crate::client::DaemonReq;
use crate::state::App;
use crate::theme::{clean_display_title, ghost_action, num, primary_cta, sans, serif};

fn heading(title: &'static str, summary: String, p: Paint) -> El {
    row()
        .w_full()
        .px(28.)
        .py(18.)
        .gap(12.)
        .center_y()
        .child(text(title).font(serif(29., 600., 36.)).color(p.text()))
        .child(text(summary).font(num(12., 500., 16.)).color(p.muted()))
        .child(spacer())
}

fn page(header: El, list: El, p: Paint) -> El {
    col()
        .w_full()
        .h_full()
        .child(header)
        .child(p.divider())
        .child(
            col()
                .w_full()
                .grow(1.)
                .min_h(0.)
                .scroll(ScrollSpec::default())
                .child(list.px(24.).py(16.)),
        )
}

fn entry(key: String, selected: bool, p: Paint) -> El {
    let mut line = row()
        .key(key.clone())
        .w_full()
        .gap(12.)
        .center_y()
        .py(11.)
        .pr(10.)
        .radius(p.m.radii.md)
        .hover_fill(p.spec.ink.alpha(0.055));
    let mut mark = el().w(3.).h(32.).radius(1.5);
    if selected {
        line = line.fill(p.spec.accent.alpha(0.09));
        mark = mark
            .key(format!("active-{key}"))
            .fill(p.spec.accent)
            .on_mount(move |_: &mut App, tx| tx.scroll_into_view(key.clone()));
    }
    line.child(mark)
}

fn label(title: &str, subtitle: &str, p: Paint) -> El {
    let mut block = col().grow(1.).min_w(0.).gap(3.).child(
        text(clean_display_title(title))
            .font(sans(14., 550., 19.))
            .color(p.text())
            .truncate(),
    );
    if !subtitle.is_empty() {
        block = block.child(
            text(subtitle.to_owned())
                .font(p.meta())
                .color(p.muted())
                .truncate(),
        );
    }
    block
}

pub fn view_queue(s: &App, p: Paint) -> El {
    let n = s.queue.len();
    let header = heading(
        "tonight’s queue",
        format!("{n} {}", if n == 1 { "title" } else { "titles" }),
        p,
    );
    if n == 0 {
        return page(
            header,
            EmptyState::new("queue-empty", &icons::INBOX, "Nothing queued for tonight")
                .description("Press Q on a movie, episode or video to add it here.")
                .action(
                    primary_cta("queue-browse", "Search library", None, p)
                        .on_press(|app: &mut App| app.palette.open()),
                )
                .build(p),
            p,
        );
    }
    let header = header
        .child(
            ghost_action("q-clear", "Clear queue", None, p).on_press(|app: &mut App| {
                app.queue_selected = 0;
                app.send(DaemonReq::QueueClear)
            }),
        )
        .child(
            primary_cta("q-play-next", "Play next", None, p).on_press(|app: &mut App| {
                app.queue_selected = 0;
                app.send(DaemonReq::QueuePopAndPlay)
            }),
        );
    let mut list = col().w_full().gap(4.);
    for (idx, q) in s.queue.iter().enumerate() {
        let selected = idx == s.queue_selected;
        let id = q.id;
        let play_id = q.item_id.clone();
        let duration = if q.runtime_secs > 0. {
            format_duration(q.runtime_secs)
        } else {
            String::new()
        };
        list = list.child(
            entry(format!("q-row-{id}"), selected, p)
                .child(
                    row()
                        .grow(1.)
                        .min_w(0.)
                        .gap(14.)
                        .center_y()
                        .cursor(Cursor::Pointer)
                        .on_press(move |app: &mut App| {
                            app.queue_selected = idx;
                            app.play_item(play_id.clone(), None)
                        })
                        .child(
                            text(format!("{:02}", idx + 1))
                                .w(32.)
                                .font(num(14., 550., 20.))
                                .color(if selected { p.spec.accent } else { p.muted() }),
                        )
                        .child(label(&q.title, &q.subtitle, p))
                        .child(text(duration).font(num(13., 500., 18.)).color(p.muted())),
                )
                .child(
                    ghost_action(format!("q-rm-{id}"), "Remove", None, p).on_press(
                        move |app: &mut App| {
                            if idx < app.queue_selected || app.queue_selected + 1 == app.queue.len()
                            {
                                app.queue_selected = app.queue_selected.saturating_sub(1);
                            }
                            app.send(DaemonReq::QueueRemove(id))
                        },
                    ),
                ),
        );
    }
    page(header, list, p)
}

const MIB: f64 = 1_048_576.;

fn file_info(d: &DownloadJob, p: Paint) -> El {
    let got = d.bytes_downloaded as f64 / MIB;
    let size = if d.total_bytes > 0 && d.status != "completed" {
        format!("{got:.1} / {:.1} MiB", d.total_bytes as f64 / MIB)
    } else {
        format!("{got:.1} MiB")
    };
    let (tone, ink) = match d.status.as_str() {
        "completed" => (Tone::Success, p.success()),
        "downloading" => (Tone::Accent, p.spec.accent),
        "failed" => (Tone::Danger, p.danger()),
        _ => (Tone::Muted, p.muted()),
    };
    let mut info = col().grow(1.).min_w(0.).gap(8.).child(
        row()
            .w_full()
            .gap(12.)
            .center_y()
            .child(label(&d.title, &d.subtitle, p))
            .child(StatusPill::new(d.status.clone()).tone(tone).build(p))
            .child(text(size).font(num(12., 500., 16.)).color(p.muted())),
    );
    let fraction = if d.status == "completed" {
        1.
    } else if d.total_bytes > 0 {
        (d.bytes_downloaded as f64 / d.total_bytes as f64).min(1.) as f32
    } else {
        0.
    };
    if d.status == "failed"
        && let Some(err) = &d.error
    {
        info = info.child(text(err.clone()).font(p.meta()).color(ink).truncate());
    }
    info.child(
        el().w_full()
            .h(3.)
            .radius(1.5)
            .fill(p.spec.ink.alpha(0.1))
            .child(el().w_frac(fraction).h_full().radius(1.5).fill(ink)),
    )
}

pub fn view_downloads(s: &App, p: Paint) -> El {
    let total = s
        .downloads
        .iter()
        .map(|d| d.bytes_downloaded as f64)
        .sum::<f64>()
        / MIB;
    let n = s.downloads.len();
    let header = heading(
        "offline downloads",
        format!(
            "{n} {} · {total:.1} MiB on disk",
            if n == 1 { "file" } else { "files" }
        ),
        p,
    )
    .child(
        ghost_action("dl-refresh", "Refresh", None, p)
            .on_press(|app: &mut App| app.send(DaemonReq::FetchDownloads)),
    );
    if n == 0 {
        return page(header,EmptyState::new("dl-empty",&icons::DOWNLOAD,"No offline copies yet")
            .description("Press D on a title to save the original file. Watch progress syncs when you reconnect.").build(p),p);
    }
    let mut list = col().w_full().gap(4.);
    for (idx, d) in s.downloads.iter().enumerate() {
        let play_id = d.item_id.clone();
        let rm_id = d.item_id.clone();
        list = list.child(
            entry(
                format!("dl-row-{}", d.item_id),
                idx == s.downloads_selected,
                p,
            )
            .child(file_info(d, p))
            .child(
                ghost_action(format!("dl-play-{}", d.item_id), "Play", None, p).on_press(
                    move |app: &mut App| {
                        app.downloads_selected = idx;
                        app.play_item(play_id.clone(), None)
                    },
                ),
            )
            .child(
                ghost_action(format!("dl-rm-{}", d.item_id), "Delete", None, p).on_press(
                    move |app: &mut App| {
                        if idx < app.downloads_selected
                            || app.downloads_selected + 1 == app.downloads.len()
                        {
                            app.downloads_selected = app.downloads_selected.saturating_sub(1);
                        }
                        app.send(DaemonReq::DownloadRemove(rm_id.clone()))
                    },
                ),
            ),
        );
    }
    page(header, list, p)
}
