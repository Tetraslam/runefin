use rune::{Cursor, El, ScrollSpec, col, el, row, spacer, text};
use rune_ui::{EmptyState, Paint, StatusPill, Tone, icons};
use runefin_core::models::{DownloadJob, format_duration};

use crate::client::DaemonReq;
use crate::state::{App, Route};
use crate::theme::{clean_display_title, ghost_action, num, primary_cta, sans, serif};

fn heading(title: &'static str, summary: String, p: Paint) -> El {
    row()
        .w_full()
        .px(28.)
        .py(18.)
        .gap(12.)
        .flex_wrap()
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

/// A page with nothing in it: the message sits mid-pane.
fn empty_page(header: El, empty: El, p: Paint) -> El {
    col()
        .w_full()
        .h_full()
        .child(header)
        .child(p.divider())
        .child(col().w_full().grow(1.).min_h(0.).center().child(empty))
}

/// The first film or TV library, or Home before the libraries have loaded.
fn browse_route(s: &App) -> Route {
    let libraries = s
        .home
        .as_ref()
        .map(|h| h.libraries.as_slice())
        .unwrap_or(&[]);
    libraries
        .iter()
        .find(|l| !l.is_youtube)
        .or(libraries.first())
        .map_or(Route::Home, |l| Route::Library(l.id.clone()))
}

fn browse_cta(key: &'static str, p: Paint) -> El {
    primary_cta(key, "Browse library", None, p)
        .role("button")
        .focusable(true)
        .focus_ring(2., 2., p.spec.accent)
        .on_press(|app: &mut App| {
            let next = browse_route(app);
            app.navigate(next);
        })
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
        return empty_page(
            header,
            EmptyState::new("queue-empty", &icons::INBOX, "Nothing queued for tonight")
                .description("Press Q on a movie, episode or video to add it here.")
                .action(browse_cta("queue-browse", p))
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

fn size_label(bytes: u64) -> String {
    let mib = bytes as f64 / MIB;
    if mib >= 1024. {
        format!("{:.2} GiB", mib / 1024.)
    } else {
        format!("{mib:.1} MiB")
    }
}

/// Share of the file fetched so far, or 0 while its size is unknown.
fn fraction(d: &DownloadJob) -> f32 {
    match d.status.as_str() {
        "completed" => 1.,
        _ if d.total_bytes == 0 => 0.,
        _ => (d.bytes_downloaded as f64 / d.total_bytes as f64).min(1.) as f32,
    }
}

/// Bytes across all downloads. Failed ones are left out: the daemon deletes their files.
#[derive(Debug, Default, PartialEq)]
struct Storage {
    completed: u64,
    partial: u64,
    /// Still to fetch, for downloads whose size is known.
    remaining: u64,
}

impl Storage {
    fn of(jobs: &[DownloadJob]) -> Self {
        let mut sum = Self::default();
        for d in jobs {
            match d.status.as_str() {
                "completed" => sum.completed += d.bytes_downloaded,
                "failed" => {}
                _ => {
                    sum.partial += d.bytes_downloaded;
                    sum.remaining += d.total_bytes.saturating_sub(d.bytes_downloaded);
                }
            }
        }
        sum
    }
}

/// What downloads use and will use. Disk capacity is not reported, so none is implied.
fn storage_meter(sum: &Storage, p: Paint) -> El {
    let expected = (sum.completed + sum.partial + sum.remaining).max(1) as f64;
    let share = |bytes: u64| (bytes as f64 / expected) as f32;
    let mut legend = row().w_full().gap(12.).center_y().flex_wrap();
    for (bytes, what, ink) in [
        (sum.completed, "ready offline", p.success()),
        (sum.partial, "downloading", p.accent()),
        (sum.remaining, "left to fetch", p.muted()),
    ] {
        if bytes > 0 {
            legend = legend.child(
                text(format!("{} {what}", size_label(bytes)))
                    .font(num(12., 500., 16.))
                    .color(ink),
            );
        }
    }
    col()
        .key("dl-storage")
        .w_full()
        .px(15.)
        .pb(14.)
        .gap(9.)
        .child(legend)
        .child(
            row()
                .w_full()
                .h(6.)
                .clip_rounded(3.)
                .fill(p.spec.ink.alpha(0.1))
                .child(el().w_frac(share(sum.completed)).h_full().fill(p.success()))
                .child(el().w_frac(share(sum.partial)).h_full().fill(p.spec.accent)),
        )
}

fn file_info(d: &DownloadJob, p: Paint) -> El {
    let size = match d.status.as_str() {
        "completed" => size_label(d.bytes_downloaded),
        "failed" => String::new(),
        _ if d.total_bytes == 0 => "Size pending".into(),
        _ => format!(
            "{} / {} · {:.0}%",
            size_label(d.bytes_downloaded),
            size_label(d.total_bytes),
            (fraction(d) * 100.).floor()
        ),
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
    if d.status == "failed" {
        // Older daemon errors can contain a signed URL. Never put one in the UI tree.
        info = info.child(
            text("Download failed. Try downloading this title again.")
                .font(p.meta())
                .color(ink)
                .wrap(),
        );
    }
    info.child(
        el().w_full()
            .h(4.)
            .radius(2.)
            .fill(p.spec.ink.alpha(0.1))
            .child(el().w_frac(fraction(d)).h_full().radius(2.).fill(ink)),
    )
}

pub fn view_downloads(s: &App, p: Paint) -> El {
    let storage = Storage::of(&s.downloads);
    let n = s.downloads.len();
    let mut summary = format!("{n} {}", if n == 1 { "file" } else { "files" });
    let on_disk = storage.completed + storage.partial;
    if on_disk > 0 {
        summary.push_str(&format!(" · {} on disk", size_label(on_disk)));
    }
    let header = heading("offline downloads", summary, p).child(
        ghost_action("dl-refresh", "Refresh", None, p)
            .on_press(|app: &mut App| app.send(DaemonReq::FetchDownloads)),
    );
    if n == 0 {
        let empty = EmptyState::new("dl-empty", &icons::DOWNLOAD, "No offline copies yet")
            .description("Press D on a title to save it. Watch progress syncs when you reconnect.")
            .action(browse_cta("dl-browse", p))
            .build(p);
        return empty_page(header, empty, p);
    }
    let mut list = col().w_full().gap(4.);
    if storage != Storage::default() {
        list = list.child(storage_meter(&storage, p));
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_messages_sit_at_pane_center() {
        for (route, key) in [
            (Route::Queue, "queue-empty"),
            (Route::Downloads, "dl-empty"),
        ] {
            let mut app = App::new();
            app.route = route;
            let mut rt =
                rune::Runtime::new(app, crate::view, (1440., 900.), rune::Env::new(true, 1.));
            rt.update(|_, _| {});
            rt.frame(1. / 60.);
            let [_, y, _, h] = rt
                .elements()
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
                .target;
            assert!((y + h / 2. - 470.).abs() < 20., "{key}: y={y}, h={h}");
        }
    }

    fn job(status: &str, bytes_downloaded: u64, total_bytes: u64) -> DownloadJob {
        DownloadJob {
            item_id: "m1".into(),
            title: String::new(),
            subtitle: String::new(),
            status: status.into(),
            bytes_downloaded,
            total_bytes,
            local_path: None,
            error: None,
            updated_at: String::new(),
        }
    }

    #[test]
    fn storage_counts_only_files_on_disk() {
        let jobs = [
            job("completed", 100, 100),
            job("downloading", 30, 80),
            job("queued", 0, 0),
            job("failed", 60, 90),
        ];
        let want = Storage {
            completed: 100,
            partial: 30,
            remaining: 50,
        };
        assert_eq!(Storage::of(&jobs), want);
        assert_eq!(fraction(&jobs[2]), 0.);
        assert_eq!(fraction(&job("downloading", 9, 8)), 1.);
    }
}
