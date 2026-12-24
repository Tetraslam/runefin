use super::{
    action_focus, backdrop, catalog_register, credits, facts, master_label, media_card, secondary,
    still, time_label,
};
use crate::theme::{
    clean_display_title, clean_episode_title, clipped_content, ghost_action, hint_pair, num,
    primary_cta, sans, serif, shadow_carrier, specular_rim,
};
use rune::tok::motion;
use rune::{Color, Cursor, El, ScrollSpec, SurfaceFit, Transition, Tx, col, el, row, spacer, text};
use rune_ui::{EmptyState, Paint, TabBar, TabItem, icons};
use runefin_core::models::{ItemDetailPayload, MediaItem, format_duration, format_runtime_short};

use crate::client::DaemonReq;
use crate::state::{App, Route};

const GUTTER: f32 = 28.;
const POSTER_RADIUS: f32 = 10.;

/// Room for the large poster, the in-hero action rail and full episode rows.
fn roomy(s: &App) -> bool {
    s.win_w >= 1120.
}

pub fn view(s: &App, p: Paint) -> El {
    let Some(det) = s
        .detail
        .as_ref()
        .filter(|d| matches!(&s.route, Route::Detail(id) if id == &d.item.id))
    else {
        return col()
            .w_full()
            .h_full()
            .padding(32.0)
            .child(EmptyState::new("det-loading", &icons::REFRESH, "Loading title…").build(p));
    };

    let item = &det.item;
    // What Play starts, and what the technical facts describe.
    let target = det
        .next_episode
        .as_ref()
        .filter(|_| item.item_type == "Series")
        .unwrap_or(item);

    let mut body = col().w_full().gap(20.).pb(48.).child(hero(s, p, det));
    if !roomy(s) {
        body = body.child(col().w_full().px(GUTTER).child(action_rail(s, p, det)));
    }

    let mut about = col().w_full().px(GUTTER).gap(8.);
    let mut fields = facts(item, true);
    if item.item_type == "Series"
        && let Some(master) = master_label(target)
    {
        fields.push(("master", master));
    }
    if !fields.is_empty() {
        about = about.child(catalog_register(p, &fields));
    }
    if let Some(line) = track_line(p, det, target) {
        about = about.child(line);
    }
    body = body.child(about);

    if let Some(chips) = credits(p, item, false) {
        body = body.child(
            col()
                .w_full()
                .px(GUTTER)
                .gap(8.)
                .child(p.section_label("credits & studios"))
                .child(chips),
        );
    }
    if !det.episodes.is_empty() {
        body = body.child(seasons(s, p, det));
    }
    if !det.similar.is_empty() {
        let mut strip = row().gap(16.).px(GUTTER).py(10.);
        for sim in det.similar.iter().take(8) {
            strip = strip.child(media_card(s, p, sim, "similar", false, false));
        }
        body = body.child(
            col()
                .w_full()
                .child(
                    row()
                        .px(GUTTER)
                        .child(p.section_label("related in your archive")),
                )
                .child(
                    el().key("similar-scroll")
                        .w_full()
                        .scroll_x()
                        .scroll_x_wheel(true)
                        .scroll_edge_fade(20.)
                        .scroll_margin(GUTTER)
                        .child(strip),
                ),
        );
    }

    col()
        .key("detail-scroll")
        .w_full()
        .h_full()
        .scroll(ScrollSpec::default())
        .child(body)
}

fn hero(s: &App, p: Paint, det: &ItemDetailPayload) -> El {
    let item = &det.item;
    let roomy = roomy(s);
    let episode = item.item_type == "Episode" && !item.is_youtube;
    let kicker = if episode {
        [item.series_name.clone(), item.episode_code()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ")
    } else {
        item.genres[..item.genres.len().min(3)].join(" · ")
    };
    let mut copy = col()
        .grow(1.)
        .min_w(0.)
        .gap(if roomy { 12. } else { 8. })
        .child(
            row()
                .w_full()
                .gap(10.)
                .center_y()
                .child(
                    ghost_action("det-back", "Back", Some("Esc"), p)
                        .on_press(|app: &mut App| app.go_back()),
                )
                .child(
                    text(kicker)
                        .font(sans(12.5, 550., 16.))
                        .color(p.spec.accent)
                        .truncate(),
                ),
        )
        .child(
            text(item_title(item))
                .font(if roomy {
                    serif(38., 600., 44.)
                } else {
                    serif(28., 600., 34.)
                })
                .color(p.text())
                .max_w(760.)
                .wrap()
                .max_lines(2),
        );
    if let Some(overview) = item.overview.as_ref().filter(|o| !o.trim().is_empty()) {
        copy = copy.child(
            text(overview.clone())
                .max_w(680.)
                .font(sans(14., 420., 21.))
                .color(p.text().alpha(0.88))
                .wrap()
                .max_lines(3),
        );
    }
    if roomy {
        copy = copy.child(action_rail(s, p, det));
    }
    let overlay = row()
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .px(GUTTER)
        .gap(if roomy { 32. } else { 22. })
        .center_y()
        .child(poster(s, p, item, if roomy { 176. } else { 120. }))
        .child(copy);
    backdrop(s, p, item, if roomy { 384. } else { 288. }, false)
        .key("det-hero")
        .child(overlay)
}

fn poster(s: &App, p: Paint, item: &MediaItem, w: f32) -> El {
    let h = w * 1.5;
    let art_id = item.poster_item_id();
    let mut art = el().w(w).h(h).fill(p.spec.bg_card);
    if let Some(img) = s
        .get_artwork(art_id, "Primary", 400)
        .or_else(|| s.get_artwork(art_id, "Primary", 320))
    {
        art = art.child(
            el().w_full()
                .h_full()
                .pixels_fit(img.pixels(), SurfaceFit::Fill),
        );
    } else {
        let id = art_id.to_owned();
        art = art
            .on_visible(move |app: &mut App, visible, _| {
                if visible {
                    app.request_artwork(&id, "Primary", 400);
                }
            })
            .child(
                col().w_full().h_full().padding(12.).child(spacer()).child(
                    text(item_title(item))
                        .font(serif(16., 550., 20.))
                        .color(p.muted())
                        .wrap()
                        .max_lines(4),
                ),
            );
    }
    let progress = item.progress_fraction();
    if progress > 0. && !item.played {
        art = art.child(
            el().absolute(0., h - 4.)
                .w(w)
                .h(4.)
                .fill(Color::BLACK.alpha(0.65))
                .child(el().w(w * progress).h(4.).fill(p.spec.accent)),
        );
    }
    shadow_carrier(p)
        .w(w)
        .min_w(w)
        .h(h)
        .radius(POSTER_RADIUS)
        .child(clipped_content(POSTER_RADIUS, art))
        .child(specular_rim(POSTER_RADIUS, p.hair))
}

/// The five buttons, in the order `App::detail_action_btn` counts them.
fn action_rail(s: &App, p: Paint, det: &ItemDetailPayload) -> El {
    let item = &det.item;
    let play = if item.item_type == "Series" {
        let code = det.next_episode.as_ref().and_then(MediaItem::episode_code);
        code.map_or_else(|| "Play".to_owned(), |code| format!("Play {code}"))
    } else if item.position_secs > 10. && !item.played {
        format!(
            "Resume ({} left)",
            format_runtime_short(item.remaining_secs())
        )
    } else {
        "Play".to_owned()
    };
    let watched = if item.played {
        "Mark unwatched"
    } else {
        "Mark watched"
    };
    let buttons = [
        primary_cta("det-play", play, None, p),
        secondary("det-queue", "Queue", None, p),
        secondary("det-dl", "Download", None, p),
        secondary("det-played", watched, None, p),
        secondary("det-identify", "Identify", None, p),
    ];
    let mut rail = row().w_full().flex_wrap().gap(8.).pt(4.);
    for (i, button) in buttons.into_iter().enumerate() {
        // Pointer and Enter share one dispatcher, so they can't drift apart.
        let button = button.on_press(move |app: &mut App| {
            app.detail_actions_focus = true;
            app.detail_action_btn = i;
            app.open_selected();
        });
        let active = s.detail_actions_focus && s.detail_action_btn == i;
        rail = rail.child(action_focus(button, p, active, "det-action-focus"));
    }
    rail
}

/// Why these tracks were picked, beside the way out when none of them fit.
fn track_line(p: Paint, det: &ItemDetailPayload, target: &MediaItem) -> Option<El> {
    let searchable = !target.is_youtube && matches!(target.item_type.as_str(), "Movie" | "Episode");
    let reason = det.track_decision.as_ref().map(|td| td.reason.clone());
    if reason.is_none() && !searchable {
        return None;
    }
    let (label, copy) = match reason {
        Some(reason) => ("track brain", reason),
        None => {
            let subs = target
                .streams
                .iter()
                .filter(|t| t.stream_type == "Subtitle")
                .count();
            let copy = match subs {
                0 if target.streams.is_empty() => "tracks not listed yet".to_owned(),
                0 => "none found in this file".to_owned(),
                1 => "1 track".to_owned(),
                n => format!("{n} tracks"),
            };
            ("subtitles", copy)
        }
    };
    let mut line = row()
        .w_full()
        .gap(12.)
        .center_y()
        .child(text(label).font(sans(12., 600., 16.)).color(p.muted()))
        .child(
            text(copy)
                .grow(1.)
                .min_w(0.)
                .font(sans(13., 450., 18.))
                .color(p.text())
                .wrap()
                .max_lines(2),
        );
    if searchable {
        let id = target.id.clone();
        let label = match target.episode_code() {
            Some(code) if det.item.item_type == "Series" => format!("Bazarr subs · {code}"),
            _ => "Bazarr subs".to_owned(),
        };
        line = line.child(
            ghost_action("det-subs", label, None, p)
                .on_press(move |app: &mut App| app.send(DaemonReq::BazarrSearch(id.clone()))),
        );
    }
    Some(line)
}

fn season_name(number: i32) -> String {
    if number == 0 {
        "Specials".into()
    } else {
        format!("Season {number}")
    }
}

fn seasons(s: &App, p: Paint, det: &ItemDetailPayload) -> El {
    let mut numbers: Vec<i32> = det
        .episodes
        .iter()
        .map(|e| e.season_number.unwrap_or(1))
        .collect();
    numbers.sort_unstable();
    numbers.dedup();
    let active = numbers
        .get(s.detail_season)
        .or(numbers.first())
        .copied()
        .unwrap_or(1);

    let tabs = numbers
        .iter()
        .map(|n| {
            let count = det
                .episodes
                .iter()
                .filter(|e| e.season_number.unwrap_or(1) == *n)
                .count();
            TabItem::new(n.to_string(), season_name(*n)).count(count)
        })
        .collect();
    let several = numbers.len() > 1;
    let tabs = TabBar::new("season-tabs", tabs, active.to_string())
        .on_pick(move |app: &mut App, id: &str| {
            let Some(to) = numbers.iter().position(|n| n.to_string() == id) else {
                return;
            };
            let delta = to as isize - app.detail_season as isize;
            if delta != 0 {
                app.set_season(delta);
            }
        })
        .build(p);

    let mut head = row()
        .w_full()
        .gap(12.)
        .center_y()
        .child(tabs)
        .child(spacer());
    if several {
        head = head.child(hint_pair("[ ]", "season", p));
    }
    if det.item.item_type == "Series" {
        let series_id = det.item.id.clone();
        let label = format!("Download {}", season_name(active).to_lowercase());
        head = head.child(ghost_action("det-dl-season", label, None, p).on_press(
            move |app: &mut App| {
                app.send(DaemonReq::DownloadSeason {
                    series_id: series_id.clone(),
                    season_number: active,
                });
            },
        ));
    }

    let next = det.next_episode.as_ref().map(|e| e.id.as_str());
    let mut rows = col().w_full().gap(4.);
    for (idx, ep) in s.visible_detail_episodes().into_iter().enumerate() {
        rows = rows.child(episode_row(s, p, ep, idx, next == Some(ep.id.as_str())));
    }
    col()
        .w_full()
        .px(GUTTER)
        .gap(10.)
        .child(head)
        .child(p.divider())
        .child(rows)
}

/// Episodes lose the series name and code their page already shows. Everything else, YouTube
/// included, keeps its own title.
fn item_title(item: &MediaItem) -> String {
    if item.item_type == "Episode" && !item.is_youtube {
        clean_episode_title(&item.name, item.series_name.as_deref(), item.episode_number)
    } else {
        clean_display_title(&item.name)
    }
}

fn badge(p: Paint, label: String) -> El {
    text(label)
        .font(num(11., 500., 15.))
        .color(p.muted())
        .px(6.)
        .py(2.)
        .radius(4.)
        .fill(p.spec.ink.alpha(0.055))
        .truncate()
}

fn episode_meta(p: Paint, ep: &MediaItem, up_next: bool) -> El {
    let mut meta = row().w_full().flex_wrap().center_y().gap(8.);
    if up_next {
        meta = meta.child(
            text("up next")
                .font(sans(11.5, 600., 15.))
                .color(p.spec.accent),
        );
    }
    if let Some(time) = time_label(ep) {
        let partial = ep.progress_fraction() > 0. && !ep.played;
        meta = meta.child(text(time).font(num(12., 500., 16.)).color(if partial {
            p.spec.accent
        } else {
            p.muted()
        }));
    }
    if ep.played {
        meta = meta.child(text("watched").font(sans(11.5, 450., 15.)).color(p.muted()));
    }
    if let Some(master) = master_label(ep) {
        meta = meta.child(badge(p, master));
    }
    if ep.chapters.len() > 1 {
        meta = meta.child(badge(p, format!("{} chapters", ep.chapters.len())));
    }
    if let Some(intro) = ep
        .segments
        .iter()
        .find(|seg| seg.kind.eq_ignore_ascii_case("Intro") && seg.end_secs > seg.start_secs)
    {
        let length = format_duration(intro.end_secs - intro.start_secs);
        meta = meta.child(badge(p, format!("intro {length}")));
    }
    meta
}

fn episode_row(s: &App, p: Paint, ep: &MediaItem, idx: usize, up_next: bool) -> El {
    let roomy = roomy(s);
    let selected = !s.detail_actions_focus && s.detail_ep_selected == idx;
    let play_id = ep.id.clone();
    let prewarm = ep.id.clone();
    let number = ep
        .episode_number
        .filter(|_| !ep.is_youtube)
        .map(|n| format!("{n:02}"))
        .unwrap_or_default();

    let mut copy = col()
        .grow(1.)
        .min_w(0.)
        .gap(5.)
        .child(
            text(item_title(ep))
                .font(sans(14.5, 580., 19.))
                .color(p.text())
                .truncate(),
        )
        .child(episode_meta(p, ep, up_next));
    if let Some(overview) = ep.overview.as_ref().filter(|o| !o.trim().is_empty()) {
        copy = copy.child(
            text(overview.clone())
                .max_w(680.)
                .font(sans(12.5, 420., 18.))
                .color(p.muted())
                .wrap()
                .max_lines(if roomy { 2 } else { 1 }),
        );
    }
    let play = row()
        .grow(1.)
        .min_w(0.)
        .gap(16.)
        .center_y()
        .cursor(Cursor::Pointer)
        .on_press(move |app: &mut App, _tx: &mut Tx| {
            app.detail_ep_selected = idx;
            app.detail_actions_focus = false;
            app.play_item(play_id.clone(), None);
        })
        .child(
            text(number)
                .w(26.)
                .font(num(14., 550., 18.))
                .color(if selected { p.spec.accent } else { p.muted() }),
        )
        .child(still(
            s,
            p,
            ep,
            format!("ep-still-{}", ep.id),
            if roomy { (176., 99.) } else { (128., 72.) },
            true,
            false,
        ))
        .child(copy);

    let mut line = row()
        .key(format!("ep-wrap-{}", ep.id))
        .w_full()
        .gap(8.)
        .center_y()
        .padding(10.)
        .radius(10.)
        .hover_group()
        .hover_fill(p.spec.ink.alpha(0.05))
        .on_hover(move |app: &mut App| app.send(DaemonReq::Prewarm(prewarm.clone())));
    if selected {
        // One cursor glides from row to row, under their copy.
        line = line.child(
            el().key("ep-cursor")
                .absolute(0., 0.)
                .w_full()
                .h_full()
                .radius(10.)
                .fill(p.spec.accent.alpha(0.09))
                .border(1., p.spec.accent.alpha(0.54))
                .inert()
                .a11y_hidden()
                .matched("det-ep-cursor")
                .matched_in_place()
                .matched_motion(if p.reduced_motion {
                    rune::Spring::NONE
                } else {
                    motion::SNAPPY
                })
                .transition(Transition::none()),
        );
    }
    line = line.child(play);
    if roomy {
        line = line.child(episode_actions(p, ep, selected));
    }
    line
}

fn episode_actions(p: Paint, ep: &MediaItem, selected: bool) -> El {
    let (q_id, dl_id, sub_id) = (ep.id.clone(), ep.id.clone(), ep.id.clone());
    let mut actions = row()
        .gap(2.)
        .center_y()
        .group_opacity(if selected { 1. } else { 0.6 }, 1.)
        .child(
            ghost_action(format!("ep-q-{}", ep.id), "Queue", None, p)
                .on_press(move |app: &mut App| app.send(DaemonReq::QueueAdd(q_id.clone()))),
        )
        .child(
            ghost_action(format!("ep-dl-{}", ep.id), "Download", None, p)
                .on_press(move |app: &mut App| app.send(DaemonReq::DownloadAdd(dl_id.clone()))),
        );
    if !ep.is_youtube {
        actions = actions.child(
            ghost_action(format!("ep-sub-{}", ep.id), "Subtitles", None, p)
                .on_press(move |app: &mut App| app.send(DaemonReq::BazarrSearch(sub_id.clone()))),
        );
    }
    actions
}
