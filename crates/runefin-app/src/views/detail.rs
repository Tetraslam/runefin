use super::{
    backdrop, catalog_register, credits, facts, media_card, plate, secondary, still, time_label,
};
use crate::theme::{clean_display_title, ghost_action, num, primary_cta, sans, serif};
use rune::{Color, Cursor, El, ScrollSpec, SurfaceFit, TextEdit, Tx, col, el, row, text};
use rune_ui::{EmptyState, Paint, TabBar, TabItem, icons};
use runefin_core::models::{MediaItem, format_runtime_short};

use crate::client::DaemonReq;
use crate::state::{App, Dialog, Route};

pub fn view(s: &App, p: Paint) -> El {
    let Some(det) = s
        .detail
        .as_ref()
        .filter(|d| matches!(&s.route,Route::Detail(id) if id==&d.item.id))
    else {
        return col()
            .w_full()
            .h_full()
            .padding(32.0)
            .child(EmptyState::new("det-loading", &icons::REFRESH, "Loading title…").build(p));
    };

    let item = &det.item;
    let mut poster = plate(p, 160., 240., false);
    let art_id = item.poster_item_id();
    if let Some(img) = s
        .get_artwork(art_id, "Primary", 400)
        .or_else(|| s.get_artwork(art_id, "Primary", 320))
    {
        poster = poster.child(
            el().w_full().h_full().clip_rounded(8.).child(
                el().w_full()
                    .h_full()
                    .pixels_fit(img.pixels(), SurfaceFit::Fill),
            ),
        );
    }
    poster = poster.child(
        el().absolute(0., 0.)
            .w_full()
            .h_full()
            .radius(8.)
            .border(1., Color::WHITE.alpha(0.16)),
    );
    let play_target_id = if item.item_type == "Series" {
        det.next_episode
            .as_ref()
            .map(|e| e.id.clone())
            .unwrap_or_else(|| item.id.clone())
    } else {
        item.id.clone()
    };
    let play_label = if item.item_type == "Series" {
        if let Some(ref ep) = det.next_episode {
            format!(
                "Play {}",
                ep.episode_code().unwrap_or_else(|| "Next".into())
            )
        } else {
            "Play".into()
        }
    } else if item.position_secs > 10.0 && !item.played {
        format!(
            "Resume ({} left)",
            format_runtime_short(item.remaining_secs())
        )
    } else {
        "Play".into()
    };

    let play_id = play_target_id.clone();
    let dl_id = play_target_id.clone();
    let q_id = play_target_id.clone();
    let played_id = item.id.clone();
    let next_played = !item.played;
    let fix_id = item.id.clone();
    let fix_type = item.item_type.clone();
    let fix_name = item.name.clone();

    let actions = row()
        .w_full()
        .wrap()
        .gap(8.)
        .pt(4.)
        .child(
            primary_cta("det-play", play_label, None, p)
                .on_press(move |app: &mut App| app.play_item(play_id.clone(), None)),
        )
        .child(
            secondary("det-queue", "Queue", None, p)
                .on_press(move |app: &mut App| app.send(DaemonReq::QueueAdd(q_id.clone()))),
        )
        .child(
            secondary("det-dl", "Download", None, p)
                .on_press(move |app: &mut App| app.send(DaemonReq::DownloadAdd(dl_id.clone()))),
        )
        .child(
            secondary(
                "det-played",
                if item.played {
                    "Watched ✓"
                } else {
                    "Mark watched"
                },
                None,
                p,
            )
            .on_press(move |app: &mut App| {
                app.send(DaemonReq::SetPlayed {
                    item_id: played_id.clone(),
                    played: next_played,
                })
            }),
        )
        .child(
            secondary("det-identify", "Identify", None, p).on_press(move |app: &mut App| {
                app.admin_forms.identify_query = TextEdit::new(&fix_name);
                app.admin_forms.identify_results.clear();
                app.dialog = Some(Dialog::Identify {
                    item_id: fix_id.clone(),
                    item_type: fix_type.clone(),
                });
            }),
        );
    let mut copy = col()
        .grow(1.)
        .min_w(0.)
        .gap(10.)
        .child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(
                    ghost_action("det-back", "Back", None, p)
                        .on_press(|app: &mut App| app.navigate(app.prev_route.clone())),
                )
                .child(
                    text(item.genres[..item.genres.len().min(3)].join(" · "))
                        .font(sans(12., 550., 16.))
                        .color(p.spec.accent)
                        .truncate(),
                ),
        )
        .child(
            text(clean_display_title(&item.name))
                .font(serif(32., 600., 38.))
                .color(p.text())
                .wrap()
                .max_lines(2),
        );
    if let Some(overview) = &item.overview {
        copy = copy.child(
            text(overview.clone())
                .max_w(710.)
                .font(sans(14., 420., 20.))
                .color(p.text().alpha(0.86))
                .wrap()
                .max_lines(if s.win_w < 1120. { 2 } else { 3 }),
        );
    }
    let overlay = row()
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .px(28.)
        .gap(26.)
        .center_y()
        .child(poster)
        .child(copy.child(actions));
    let mut body = col().w_full().gap(20.).pb(48.).child(
        backdrop(s, p, item, 310., false)
            .key(format!("det-bg-{}", item.id))
            .child(overlay),
    );
    let mut fields = facts(item, true);
    if let Some(td) = &det.track_decision {
        fields.push(("track brain", td.reason.clone()));
    }
    if !fields.is_empty() {
        body = body.child(col().w_full().px(28.).child(catalog_register(p, &fields)));
    }
    if let Some(chips) = credits(p, item, false) {
        body = body.child(
            col()
                .w_full()
                .px(28.)
                .gap(8.)
                .child(p.section_label("credits & studios"))
                .child(chips),
        );
    }
    if !det.episodes.is_empty() {
        let mut season_nums: Vec<i32> = det
            .episodes
            .iter()
            .map(|e| e.season_number.unwrap_or(1))
            .collect();
        season_nums.sort_unstable();
        season_nums.dedup();

        let active_season_num = season_nums
            .get(s.detail_season)
            .copied()
            .unwrap_or_else(|| season_nums.first().copied().unwrap_or(1));

        let tab_items: Vec<TabItem> = season_nums
            .iter()
            .map(|sn| {
                let count = det
                    .episodes
                    .iter()
                    .filter(|e| e.season_number.unwrap_or(1) == *sn)
                    .count();
                let label = if *sn == 0 {
                    "Specials".into()
                } else {
                    format!("Season {sn}")
                };
                TabItem::new(sn.to_string(), label).count(count)
            })
            .collect();

        let active_str = active_season_num.to_string();
        let sn_copy = season_nums.clone();
        let tabs = TabBar::new("season-tabs", tab_items, &active_str)
            .on_pick(move |app: &mut App, id: &str| {
                if let Ok(sn) = id.parse::<i32>()
                    && let Some(pos) = sn_copy.iter().position(|x| *x == sn)
                {
                    app.detail_season = pos;
                    app.detail_ep_selected = 0;
                    let art = app
                        .visible_detail_episodes()
                        .into_iter()
                        .take(12)
                        .map(|ep| {
                            let (id, k, w) = super::card_art_spec(ep, true);
                            (id.to_owned(), k, w)
                        })
                        .collect::<Vec<_>>();
                    for (id, k, w) in art {
                        app.request_artwork(&id, k, w);
                    }
                }
            })
            .build(p);

        let mut ep_col = col().w_full().gap(2.0);
        for (idx, ep) in s.visible_detail_episodes().into_iter().enumerate() {
            ep_col = ep_col.child(episode_row(s, p, ep, idx));
        }
        body = body.child(
            col()
                .w_full()
                .px(28.0)
                .gap(10.0)
                .child(tabs)
                .child(p.divider())
                .child(ep_col),
        );
    }

    if !det.similar.is_empty() {
        let mut sim_row = row().gap(14.0).padding(8.);
        for sim in det.similar.iter().take(8) {
            sim_row = sim_row.child(media_card(s, p, sim, "similar", false, false));
        }
        body = body.child(
            col()
                .w_full()
                .px(28.0)
                .gap(10.0)
                .child(p.section_label("related in your archive"))
                .child(el().w_full().scroll_x().scroll_x_wheel(true).child(sim_row)),
        );
    }

    col()
        .key("detail-scroll")
        .w_full()
        .h_full()
        .scroll(ScrollSpec::default())
        .child(body)
}

fn episode_row(s: &App, p: Paint, ep: &MediaItem, idx: usize) -> El {
    let selected = s.detail_ep_selected == idx;
    let play_id = ep.id.clone();
    let q_id = ep.id.clone();
    let dl_id = ep.id.clone();
    let prewarm = ep.id.clone();
    let number = ep
        .episode_number
        .map(|n| format!("{n:02}"))
        .unwrap_or_default();
    let mut meta = row().w_full().center_y().gap(9.);
    if let Some(time) = time_label(ep) {
        meta = meta.child(text(time).font(num(12., 500., 16.)).color(
            if ep.progress_fraction() > 0. && !ep.played {
                p.spec.accent
            } else {
                p.muted()
            },
        ));
    }
    if let Some(master) = ep.video_badge() {
        meta = meta.child(
            text(master)
                .font(num(11., 500., 15.))
                .color(p.muted())
                .px(5.)
                .py(2.)
                .radius(4.)
                .fill(p.spec.ink.alpha(0.055))
                .truncate(),
        );
    }
    if ep.played {
        meta = meta.child(text("watched").font(sans(11.5, 450., 15.)).color(p.faint()));
    }
    let play = row()
        .grow(1.)
        .min_w(0.)
        .gap(14.)
        .center_y()
        .cursor(Cursor::Pointer)
        .on_press(move |app: &mut App, _tx: &mut Tx| {
            app.detail_ep_selected = idx;
            app.play_item(play_id.clone(), None);
        })
        .child(
            text(number)
                .w(25.)
                .font(num(13., 550., 17.))
                .color(if selected { p.spec.accent } else { p.muted() }),
        )
        .child(still(
            s,
            p,
            ep,
            format!("ep-still-{}", ep.id),
            (116., 65.),
            true,
            false,
        ))
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(6.)
                .child(
                    text(clean_display_title(&ep.name))
                        .font(sans(14., 550., 18.))
                        .color(p.text())
                        .truncate(),
                )
                .child(meta),
        );
    let mut line = row()
        .key(format!("ep-wrap-{}", ep.id))
        .w_full()
        .gap(6.)
        .center_y()
        .padding(10.)
        .radius(9.)
        .hover_fill(p.spec.ink.alpha(0.06))
        .on_hover(move |app: &mut App| app.send(DaemonReq::Prewarm(prewarm.clone())));
    if selected {
        line = line
            .fill(p.spec.accent.alpha(0.09))
            .border(1., p.spec.accent.alpha(0.54));
    }
    line.child(play)
        .child(
            ghost_action(format!("ep-q-{}", ep.id), "+Queue", None, p)
                .on_press(move |app: &mut App| app.send(DaemonReq::QueueAdd(q_id.clone()))),
        )
        .child(
            ghost_action(format!("ep-dl-{}", ep.id), "Download", None, p)
                .on_press(move |app: &mut App| app.send(DaemonReq::DownloadAdd(dl_id.clone()))),
        )
}
