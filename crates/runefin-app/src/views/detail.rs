use std::collections::BTreeMap;

use super::library::track_summary;
use super::{
    action_focus, backdrop, card_art_spec, catalog_register, cover_art, credits, facts, is_offline,
    master_label, media_card, secondary, time_label,
};
use crate::theme::{
    clean_display_title, clean_episode_title, clipped_content, divider_keyed, ghost_action,
    hint_pair, num, primary_cta, sans, serif, shadow_carrier, specular_rim,
};
use rune::tok::motion;
use rune::{
    Align, Color, Cursor, El, ScrollSpec, SurfaceFit, Transition, Tx, col, el, icon, row, spacer,
    text,
};
use rune_ui::{EmptyState, Paint, TabBar, TabItem, icons};
use runefin_core::models::{
    ItemDetailPayload, MediaItem, format_duration, format_runtime_short, inferred_episode_number,
};

use crate::client::DaemonReq;
use crate::state::{App, Route, series_tmdb_id};

const GUTTER: f32 = 28.;
const POSTER_RADIUS: f32 = 10.;
const STILL_RADIUS: f32 = 8.;
const PROGRESS_H: f32 = 4.;
/// Wider than this, an episode's actions drift too far from its title.
const EPISODES_MAX_W: f32 = 1180.;
/// Keeps the copy off faces on the right of the backdrop.
const PROSE_MAX_W: f32 = 560.;

/// Room for the large poster, the in-hero action rail and full episode rows.
fn roomy(s: &App) -> bool {
    s.win_w >= 1120.
}

/// Leaves for the previous page, as Esc does.
pub(super) fn back_button(p: Paint) -> El {
    ghost_action("det-back", "Back", Some("Esc"), p).on_press(|app: &mut App| app.go_back())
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
    let series = item.item_type == "Series";
    let target = play_target(det);

    let mut body = col().w_full().gap(16.).pb(48.).child(hero(s, p, det));
    if !roomy(s) {
        body = body.child(col().w_full().px(GUTTER).child(action_rail(s, p, det)));
    }
    // A series is here for its episodes. Anything else leads with its own facts.
    let mut about = about(p, det, target);
    if !series {
        body = body.children(about.take());
    }
    if !det.episodes.is_empty() {
        body = body.child(seasons(s, p, det));
    }
    body = body.children(about);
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
    if !det.similar.is_empty() {
        let mut strip = row().gap(16.).px(GUTTER).py(10.);
        for sim in det.similar.iter().take(8) {
            strip = strip.child(media_card(s, p, sim, "similar", false, false));
        }
        body = body.child(
            col()
                .w_full()
                .child(
                    row().w_full().px(GUTTER).child(
                        p.section_label("related in your archive")
                            .grow(1.)
                            .min_w(0.),
                    ),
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

/// What Play starts, and what the technical facts describe.
fn play_target(det: &ItemDetailPayload) -> &MediaItem {
    det.next_episode
        .as_ref()
        .filter(|_| det.item.item_type == "Series")
        .unwrap_or(&det.item)
}

/// `S01E09`, with a number read from the title or file when the server sent none.
fn episode_code(item: &MediaItem) -> Option<String> {
    item.episode_code().or_else(|| {
        let number = inferred_episode_number(item)?;
        Some(match item.season_number {
            Some(season) => format!("S{season:02}E{number:02}"),
            None => format!("E{number:02}"),
        })
    })
}

fn about(p: Paint, det: &ItemDetailPayload, target: &MediaItem) -> Option<El> {
    let mut fields = facts(&det.item, true);
    if det.item.item_type == "Series" {
        // The hero already shows these two.
        fields.retain(|(label, _)| !matches!(*label, "year" | "rating" | "master"));
        fields.extend(master_label(target).map(|master| ("master", master)));
    }
    let register = (!fields.is_empty()).then(|| catalog_register(p, &fields));
    let tracks = track_line(p, det, target);
    (register.is_some() || tracks.is_some()).then(|| {
        col()
            .w_full()
            .px(GUTTER)
            .gap(8.)
            .children(register)
            .children(tracks)
    })
}

fn hero(s: &App, p: Paint, det: &ItemDetailPayload) -> El {
    let item = &det.item;
    let roomy = roomy(s);
    let poster_w = if roomy { 176. } else { 120. };
    let gap = if roomy { 32. } else { 22. };
    let band_w = super::sheet_width(s, p);
    let prose_w = (band_w * 0.64 - GUTTER - poster_w - gap).clamp(220., PROSE_MAX_W);
    let episode = item.item_type == "Episode" && !item.is_youtube;
    let kicker = if episode {
        [item.series_name.clone(), episode_code(item)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ")
    } else if item.item_type == "Series" {
        let year = item.production_year.map(|y| y.to_string());
        let rating = item.community_rating.map(|r| format!("{r:.1}"));
        let genres = item.genres.iter().take(3).cloned();
        let parts = year.into_iter().chain(genres).chain(rating);
        parts.collect::<Vec<_>>().join(" · ")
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
                .max_w(prose_w)
                .gap(10.)
                .center_y()
                .child(back_button(p))
                .child(
                    text(kicker)
                        .font(sans(12.5, 550., 16.))
                        .color(p.spec.accent)
                        .shrink()
                        .min_w(0.)
                        .truncate(),
                ),
        )
        .child(
            text(item_title(item))
                .font(if roomy {
                    serif(36., 600., 42.)
                } else {
                    serif(28., 600., 34.)
                })
                .color(p.text())
                .max_w(prose_w)
                .wrap()
                .max_lines(2),
        );
    if let Some(overview) = item.overview.as_ref().filter(|o| !o.trim().is_empty()) {
        copy = copy.child(
            text(super::home::synopsis(
                overview,
                (3. * (prose_w - 36.) / 8.5) as usize,
            ))
            .max_w(prose_w)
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
        .gap(gap)
        .center_y()
        .child(poster(s, p, item, poster_w))
        .child(copy);
    backdrop(s, p, item, if roomy { 312. } else { 252. }, false)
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
    art = art.children(progress_bar(p, item, w, h));
    shadow_carrier(p)
        .w(w)
        .min_w(w)
        .h(h)
        .radius(POSTER_RADIUS)
        .child(clipped_content(POSTER_RADIUS, art))
        .child(specular_rim(POSTER_RADIUS, p.hair))
}

/// Playback progress along the foot of a `w` by `h` picture.
fn progress_bar(p: Paint, item: &MediaItem, w: f32, h: f32) -> Option<El> {
    let progress = item.progress_fraction();
    (progress > 0. && !item.played).then(|| {
        el().absolute(0., h - PROGRESS_H)
            .w(w)
            .h(PROGRESS_H)
            .fill(super::progress_track(p))
            .child(
                el().w((w * progress).max(PROGRESS_H))
                    .h(PROGRESS_H)
                    .fill(p.spec.accent),
            )
    })
}

/// `Resume S01E02 · 18m left`, `Play S01E02` or `Play`.
fn play_label(det: &ItemDetailPayload) -> String {
    let target = play_target(det);
    let resume = target.position_secs > 10. && !target.played;
    let mut label = if resume { "Resume" } else { "Play" }.to_owned();
    if det.item.item_type == "Series"
        && !target.is_youtube
        && let Some(code) = episode_code(target)
    {
        label = format!("{label} {code}");
    }
    if resume && target.runtime_secs > 0. {
        let left = format_runtime_short(target.remaining_secs());
        label = format!("{label} · {left} left");
    }
    label
}

/// Keep the indexed actions in `App::detail_action_btn` order, including the series bridge.
fn action_rail(s: &App, p: Paint, det: &ItemDetailPayload) -> El {
    let item = &det.item;
    let watched = if item.played {
        "Mark unwatched"
    } else {
        "Mark watched"
    };
    let buttons = [
        primary_cta("det-play", play_label(det), None, p),
        secondary("det-queue", "Queue", None, p),
        secondary("det-dl", "Download", None, p),
        secondary("det-played", watched, None, p),
        ghost_action("det-identify", "Identify", None, p),
    ];
    let request = series_tmdb_id(item).map(|_| {
        secondary("det-request-seasons", "Request more seasons", None, p)
            .role("button")
            .label("Request more seasons")
    });
    let mut rail = row().w_full().flex_wrap().center_y().gap(12.).pt(4.);
    let mut links = row().flex_wrap().center_y().gap(4.);
    for (i, button) in buttons.into_iter().chain(request).enumerate() {
        // Pointer and Enter share one dispatcher, so they can't drift apart.
        let button = button
            .on_focus_change(move |app: &mut App, focused, _| {
                if focused {
                    app.detail_actions_focus = true;
                    app.detail_action_btn = i;
                }
            })
            .on_press(move |app: &mut App| {
                app.detail_actions_focus = true;
                app.detail_action_btn = i;
                app.open_selected();
            });
        let active = s.detail_actions_focus && s.detail_action_btn == i;
        // Tab updates the same index. Don't leave a second native ring behind after H/L.
        let button = action_focus(button, p, active, "det-action-focus").focus_ring(
            0.,
            0.,
            Color::TRANSPARENT,
        );
        if i >= 4 {
            links = links.child(button);
        } else {
            rail = rail.child(button);
        }
    }
    let id = item.id.clone();
    let favorite_label = if item.is_favorite {
        "★ Favorited"
    } else {
        "☆ Favorite"
    };
    let favorite_id = item.id.clone();
    let favorite_now = item.is_favorite;
    let mut favorite = ghost_action("det-favorite", favorite_label, None, p)
        .role("button")
        .label(favorite_label)
        .focusable(true)
        .focus_ring(2., 2., p.spec.accent)
        .on_press(move |app: &mut App, tx: &mut Tx| {
            app.toggle_favorite(favorite_id.clone(), favorite_now, tx);
        });
    if favorite_now {
        favorite = favorite.fill(p.spec.accent.alpha(0.14));
    }
    col().w_full().gap(4.).child(rail).child(
        links.child(favorite).child(
            ghost_action("det-refresh", "Refresh", None, p)
                .focusable(true)
                .focus_ring(2., 2., p.spec.accent)
                .on_press(move |app: &mut App| app.send(DaemonReq::FetchDetail(id.clone()))),
        ),
    )
}

/// The tracks playback will start with, beside the way out when none of them fit.
fn track_line(p: Paint, det: &ItemDetailPayload, target: &MediaItem) -> Option<El> {
    let searchable = !target.is_youtube && matches!(target.item_type.as_str(), "Movie" | "Episode");
    let (label, copy) = match track_summary(target, det.track_decision.as_ref()) {
        Some(summary) => summary,
        None if searchable => ("Tracks", "not listed yet".to_owned()),
        None => return None,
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
        let label = match episode_code(target) {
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

    let next = (det.item.item_type == "Series")
        .then_some(det.next_episode.as_ref())
        .flatten()
        .map(|e| e.id.as_str());
    let episodes = s.visible_detail_episodes();
    let usual = usual_master(&episodes);
    let mut rows = col().w_full().gap(4.);
    for (idx, ep) in episodes.into_iter().enumerate() {
        let up_next = next == Some(ep.id.as_str());
        let master = master_label(ep).filter(|m| usual.as_ref() != Some(m));
        rows = rows.child(episode_row(s, p, ep, idx, up_next, master));
    }
    col().w_full().px(GUTTER).child(
        col()
            .w_full()
            .max_w(EPISODES_MAX_W)
            .gap(8.)
            .child(head)
            .child(divider_keyed(&p, "episodes-rule"))
            .child(rows),
    )
}

/// The master most of a season shares. Only episodes that differ from it say so.
fn usual_master(episodes: &[&MediaItem]) -> Option<String> {
    let mut counts = BTreeMap::new();
    for master in episodes.iter().filter_map(|e| master_label(e)) {
        *counts.entry(master).or_insert(0) += 1;
    }
    counts.into_iter().max_by_key(|(_, n)| *n).map(|(m, _)| m)
}

/// Episodes lose the series name and code their page already shows. Everything else, YouTube
/// included, keeps its own title.
fn item_title(item: &MediaItem) -> String {
    if item.item_type != "Episode" || item.is_youtube {
        return clean_display_title(&item.name);
    }
    let number = inferred_episode_number(item);
    let title = clean_episode_title(&item.name, item.series_name.as_deref(), number);
    // "Frieren - Beyond Journey's End 09" under "Frieren: Beyond Journey's End" is only a number.
    let letters = |t: &str| -> String {
        t.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let series = letters(item.series_name.as_deref().unwrap_or_default());
    match (number, letters(&title).strip_prefix(&series)) {
        (Some(n), Some(rest)) if !series.is_empty() && rest.parse() == Ok(n) => {
            format!("Episode {n}")
        }
        _ => title,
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

fn episode_meta(s: &App, p: Paint, ep: &MediaItem, up_next: bool, master: Option<String>) -> El {
    let mut meta = row().w_full().h(19.).center_y().gap(8.);
    if up_next {
        meta = meta.child(
            text("Up next")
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
        meta = meta.child(
            row()
                .gap(4.)
                .center_y()
                .child(icon(&icons::CHECK, 14.).color(p.spec.accent).a11y_hidden())
                .child(text("Watched").font(sans(11.5, 550., 15.)).color(p.text())),
        );
    }
    if is_offline(s, ep) {
        meta = meta.child(badge(p, "Offline".into()));
    }
    if let Some(master) = master {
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

/// An episode's picture. Until it loads the plate stays blank: the title is right beside it.
fn episode_still(s: &App, p: Paint, ep: &MediaItem, (w, h): (f32, f32)) -> El {
    let (id, kind, width) = card_art_spec(ep, true);
    let mut plate = col()
        .key(format!("ep-still-{}", ep.id))
        .w(w)
        .min_w(w)
        .h(h)
        .radius(STILL_RADIUS)
        .fill(p.spec.bg_card)
        .shadow(
            1.,
            3.,
            Color::BLACK.alpha(if p.dark() { 0.42 } else { 0.12 }),
        );
    let mut art = el().w(w).h(h);
    if let Some(img) = s.get_artwork(id, kind, width) {
        art = art.child(cover_art(img, ep.is_youtube, Align::Center));
    } else {
        let id = id.to_owned();
        plate = plate.on_visible(move |app: &mut App, visible, _| {
            if visible {
                app.request_artwork(&id, kind, width);
            }
        });
    }
    art = art.children(progress_bar(p, ep, w, h));
    plate
        .child(clipped_content(STILL_RADIUS, art))
        .child(specular_rim(STILL_RADIUS, p.hair))
}

fn episode_row(
    s: &App,
    p: Paint,
    ep: &MediaItem,
    idx: usize,
    up_next: bool,
    master: Option<String>,
) -> El {
    let roomy = roomy(s);
    let selected = !s.detail_actions_focus && s.detail_ep_selected == idx;
    let play_id = ep.id.clone();
    let prewarm = ep.id.clone();
    // A dash says the order is unknown. Videos have no episode order to speak of.
    let number = (!ep.is_youtube)
        .then(|| inferred_episode_number(ep).map_or_else(|| "–".to_owned(), |n| format!("{n:02}")));

    let mut copy = col()
        .grow(1.)
        .min_w(0.)
        .gap(3.)
        .child(
            text(item_title(ep))
                .font(sans(14.5, 580., 19.))
                .color(p.text())
                .truncate(),
        )
        .child(episode_meta(s, p, ep, up_next, master));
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
        .children(number.map(|number| {
            text(number)
                .w(26.)
                .min_w(26.)
                .font(num(14., 550., 18.))
                .color(if selected { p.spec.accent } else { p.muted() })
        }))
        .child(episode_still(
            s,
            p,
            ep,
            if roomy { (144., 81.) } else { (128., 72.) },
        ))
        .child(copy);

    let mut line = row()
        .key(format!("ep-wrap-{}", ep.id))
        .w_full()
        .gap(8.)
        .center_y()
        .padding(8.)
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

/// Shown for the selected row, and for any row under the pointer or holding Tab focus.
fn episode_actions(p: Paint, ep: &MediaItem, selected: bool) -> El {
    let (q_id, dl_id, sub_id) = (ep.id.clone(), ep.id.clone(), ep.id.clone());
    let mut actions = row()
        .gap(2.)
        .center_y()
        .group_opacity(if selected { 1. } else { 0. }, 1.)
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

#[cfg(test)]
mod tests {
    use crate::state::{App, Dialog, Route};
    use runefin_core::models::{ItemDetailPayload, MediaItem};

    fn item(id: &str, kind: &str) -> MediaItem {
        MediaItem {
            id: id.into(),
            name: format!("Title {id}"),
            item_type: kind.into(),
            production_year: Some(2022),
            overview: Some("A long synopsis with punctuation and several words. ".repeat(10)),
            community_rating: Some(8.5),
            runtime_secs: 1440.,
            position_secs: 360.,
            genres: vec!["Comedy".into(), "Animation".into()],
            studios: vec!["Example Animation".into()],
            ..Default::default()
        }
    }

    fn series_with_providers(providers: &[(&str, &str)]) -> MediaItem {
        let mut show = item("show", "Series");
        show.name = "Severance".into();
        show.provider_ids = providers
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        show
    }

    fn detail_of(show: MediaItem) -> ItemDetailPayload {
        ItemDetailPayload {
            item: show,
            seasons: Vec::new(),
            next_episode: None,
            episodes: Vec::new(),
            similar: Vec::new(),
            track_decision: None,
        }
    }

    fn render(mut app: App, size: (f32, f32)) -> rune::Runtime<App> {
        (app.win_w, app.win_h) = size;
        let mut rt = rune::Runtime::new(app, crate::view, size, rune::Env::new(true, 1.0));
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
        rt
    }

    fn rect(rt: &rune::Runtime<App>, key: &str) -> [f32; 4] {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("{key} missing"))
            .rect
    }

    #[test]
    fn series_tmdb_id_requires_a_positive_numeric_value_for_a_series() {
        let id = |kind: &str, key: &str, value: &str| {
            let mut show = item("x", kind);
            show.provider_ids = [(key.to_owned(), value.to_owned())].into();
            super::series_tmdb_id(&show)
        };
        assert_eq!(id("Series", "Tmdb", "1399"), Some(1399));
        assert_eq!(id("Series", "tmdb", " 42 "), Some(42));
        assert_eq!(id("Series", "TMDB", "+7"), Some(7));
        assert_eq!(id("Series", "Tmdb", "0"), None);
        assert_eq!(id("Series", "Tmdb", "-3"), None);
        assert_eq!(id("Series", "Tmdb", "abc"), None);
        assert_eq!(id("Series", "Imdb", "tt123"), None);
        assert_eq!(id("Movie", "Tmdb", "1399"), None);
        assert_eq!(id("Episode", "Tmdb", "1399"), None);
    }

    #[test]
    fn series_request_more_seasons_opens_the_tv_sheet() {
        let mut app = App::new();
        app.route = Route::Detail("show".into());
        app.detail = Some(detail_of(series_with_providers(&[("tmdb", " 1399 ")])));
        let mut rt = render(app, (1360., 860.));
        assert!(rt.find_by_role("button", "Request more seasons").is_ok());
        let [_, _, w, h] = rect(&rt, "det-request-seasons");
        assert!(w > 100. && (30.0..=40.0).contains(&h), "button is {w}×{h}");
        rt.click("det-request-seasons");
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.state.dialog,
            Some(Dialog::SeerrRequest {
                media_type: "tv".into(),
                tmdb_id: 1399,
            })
        );
        assert!(rt.state.seerr_sheet.open);
        assert!(rt.state.detail_actions_focus);
        assert_eq!(rt.state.detail_action_btn, 5);
    }

    #[test]
    fn series_sheet_returns_focus_after_async_load_without_submitting() {
        use crate::client::{DaemonBridge, DaemonReq, DaemonResp};
        use runefin_core::models::{SeerrDetail, SeerrProfileOption, SeerrSeason, SeerrStatus};
        use std::sync::mpsc;

        let mut app = App::new();
        let (tx, sent) = mpsc::channel();
        let (reply, rx) = mpsc::channel();
        app.bridge = Some(DaemonBridge {
            tx,
            rx,
            base_url: String::new(),
        });
        app.route = Route::Detail("show".into());
        app.detail = Some(detail_of(series_with_providers(&[("Tmdb", "1399")])));
        let mut rt = render(app, (1360., 860.));
        rt.focus_by_role("button", "Request more seasons");
        for _ in 0..60 {
            rt.frame(1. / 60.);
        }
        assert_eq!(rt.state.detail_action_btn, 5);
        let [x, _, w, _] = rect(&rt, "det-request-seasons");
        let [ring_x, _, _, _] = rect(&rt, "det-action-focus");
        assert!((x - 6. ..x + w).contains(&ring_x));
        rt.key(rune::KeyEvent {
            key: rune::Key::Enter,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.state.dialog,
            Some(Dialog::SeerrRequest {
                media_type: "tv".into(),
                tmdb_id: 1399,
            })
        );
        let detail = SeerrDetail {
            id: 1399,
            title: "Severance".into(),
            media_type: "tv".into(),
            seasons: vec![SeerrSeason {
                season_number: 1,
                ..Default::default()
            }],
            ..Default::default()
        };
        let profile = SeerrProfileOption {
            profile_id: 8,
            name: "Standard".into(),
            is_default: true,
            ..Default::default()
        };
        reply
            .send(DaemonResp::SeerrStatus(Ok(SeerrStatus {
                active: true,
                seerr_user_id: Some(1),
                ..Default::default()
            })))
            .unwrap();
        reply
            .send(DaemonResp::SeerrDetail {
                media_type: "tv".into(),
                tmdb_id: 1399,
                r#gen: rt.state.seerr_sheet.detail_gen,
                result: Ok(Box::new((detail, vec![profile], None))),
            })
            .unwrap();
        rt.update(|app, tx| {
            app.poll(tx);
        });
        for _ in 0..30 {
            rt.frame(1. / 60.);
        }
        assert!(rt.state.seerr_sheet.selected_seasons.contains(&1));
        rt.key(rune::KeyEvent {
            key: rune::Key::Escape,
            mods: Default::default(),
        });
        for _ in 0..30 {
            rt.frame(1. / 60.);
        }
        assert!(rt.state.dialog.is_none());
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.focused && e.key.as_deref() == Some("det-request-seasons"))
        );
        assert!(
            !sent
                .try_iter()
                .any(|r| matches!(r, DaemonReq::SeerrSubmitRequest { .. }))
        );
    }

    #[test]
    fn favorite_pill_toggles_without_stealing_an_action_slot() {
        use crate::client::{DaemonBridge, DaemonReq};
        use std::sync::mpsc;

        let mut app = App::new();
        let (tx, sent) = mpsc::channel();
        let (_reply, rx) = mpsc::channel();
        app.bridge = Some(DaemonBridge {
            tx,
            rx,
            base_url: String::new(),
        });
        app.route = Route::Detail("show".into());
        app.detail = Some(detail_of(series_with_providers(&[("Tmdb", "1399")])));
        let mut rt = render(app, (1360., 860.));
        assert!(rt.find_by_role("button", "☆ Favorite").is_ok());
        let [_, fy, _, fh] = rect(&rt, "det-favorite");
        let [_, iy, _, _] = rect(&rt, "det-identify");
        let [_, rf_y, _, _] = rect(&rt, "det-refresh");
        assert_eq!(fy, iy, "favorite sits beside Identify");
        assert_eq!(fy, rf_y, "favorite sits beside Refresh");
        assert!(fh >= 24.);
        assert_eq!(rt.state.detail_action_count(), 6);
        assert_eq!(
            rt.elements()
                .iter()
                .filter(|e| e.key.as_deref() == Some("det-action-focus"))
                .count(),
            1
        );

        rt.click("det-favorite");
        rt.frame(1. / 60.);
        assert!(rt.state.detail.as_ref().unwrap().item.is_favorite);
        assert!(sent.try_iter().any(
            |r| matches!(r, DaemonReq::SetFavorite { item_id, favorite: true } if item_id == "show")
        ));
        assert!(rt.find_by_role("button", "★ Favorited").is_ok());
        assert!(rt.find_by_role("button", "☆ Favorite").is_err());
        assert_eq!(rt.state.detail_action_btn, 0);
        assert_eq!(
            rt.elements()
                .iter()
                .filter(|e| e.key.as_deref() == Some("det-action-focus"))
                .count(),
            1
        );

        rt.click("det-favorite");
        rt.frame(1. / 60.);
        assert!(!rt.state.detail.as_ref().unwrap().item.is_favorite);
        assert!(sent.try_iter().any(
            |r| matches!(r, DaemonReq::SetFavorite { item_id, favorite: false } if item_id == "show")
        ));
        assert!(rt.find_by_role("button", "☆ Favorite").is_ok());
    }

    #[test]
    fn request_more_seasons_fits_a_compact_detail_page() {
        let mut app = App::new();
        app.route = Route::Detail("show".into());
        let mut show = series_with_providers(&[("Tmdb", "94997")]);
        show.name = "A series title long enough to fill the compact hero on one line ".repeat(2);
        app.detail = Some(detail_of(show));
        let rt = render(app, (760., 520.));
        for key in [
            "det-play",
            "det-queue",
            "det-dl",
            "det-played",
            "det-identify",
            "det-request-seasons",
            "det-favorite",
            "det-refresh",
        ] {
            let [x, _, w, h] = rect(&rt, key);
            assert!(
                x >= 0. && x + w <= 760.,
                "{key} overflows the compact width: x={x} w={w}"
            );
            assert!(h >= 24., "{key} is shorter than a pointer target: {h}");
        }
    }

    #[test]
    fn request_more_seasons_is_absent_without_a_usable_series_tmdb_id() {
        let cases = [
            ("movie", item("film", "Movie")),
            ("series without tmdb", series_with_providers(&[])),
            ("series zero tmdb", series_with_providers(&[("Tmdb", "0")])),
            (
                "series text tmdb",
                series_with_providers(&[("Tmdb", "nope")]),
            ),
        ];
        for (name, item) in cases {
            let mut app = App::new();
            app.route = Route::Detail(item.id.clone());
            app.detail = Some(detail_of(item));
            let rt = render(app, (1360., 860.));
            assert!(
                !rt.elements()
                    .iter()
                    .any(|e| e.key.as_deref() == Some("det-request-seasons")),
                "{name} showed Request more seasons"
            );
        }
    }

    #[test]
    fn fourth_episode_fits_above_the_footer() {
        let mut app = App::new();
        app.route = Route::Detail("show".into());
        let episodes: Vec<_> = (1..=8)
            .map(|n| MediaItem {
                season_number: Some(if n <= 6 { 1 } else { 2 }),
                episode_number: Some(n),
                ..item(&n.to_string(), "Episode")
            })
            .collect();
        app.detail = Some(ItemDetailPayload {
            item: item("show", "Series"),
            seasons: vec![item("season", "Season"), item("second", "Season")],
            next_episode: Some(episodes[1].clone()),
            episodes,
            similar: vec![],
            track_decision: None,
        });
        assert_eq!(
            super::play_label(app.detail.as_ref().unwrap()),
            "Resume S01E02 · 18m left"
        );
        let rt = render(app, (1360., 860.));
        let [_, y, _, h] = rect(&rt, "det-play");
        let [_, links_y, _, _] = rect(&rt, "det-identify");
        assert!(links_y >= y + h);
        assert_eq!(links_y, rect(&rt, "det-refresh")[1]);
        let [_, y, _, h] = rect(&rt, "detail-scroll");
        let [_, top, _, height] = rect(&rt, "ep-wrap-4");
        assert!(
            top + height <= y + h,
            "episode 4: {top} + {height}, viewport: {y} + {h}"
        );
    }
}
