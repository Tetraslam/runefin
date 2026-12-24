use rune::{Color, Cursor, El, ScrollSpec, SurfaceFit, TextEdit, Tx, col, el, row, text};
use rune_ui::{
    Button, ButtonSize, ButtonTone, EmptyState, ListRow, Paint, TabBar, TabItem, Tone, icons,
};

use runefin_core::models::{MediaItem, format_runtime_short};

use crate::client::DaemonReq;
use crate::state::{App, Dialog, Route};
use crate::views::{catalog_register, media_card};

pub fn view(s: &App, p: Paint) -> El {
    let Some(ref det) = s.detail else {
        return col()
            .w_full()
            .h_full()
            .padding(32.0)
            .child(EmptyState::new("det-loading", &icons::REFRESH, "Loading title…").build(p));
    };

    let item = &det.item;
    let backdrop_h = 270.0;
    let art_id = item.poster_item_id();

    let mut backdrop = el()
        .key(format!("det-bg-{}", item.id))
        .w_full()
        .h(backdrop_h)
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
        .h(backdrop_h)
        .fill(Color::srgba_u8(11, 11, 12, 178));

    let mut poster = p
        .corner(el().w(150.0).h(225.0), p.m.radii.md)
        .fill(p.spec.bg_panel)
        .border(p.hair.max(1.0), p.spec.border_strong)
        .clip_rounded(p.round(p.m.radii.md));
    if let Some(img) = s.get_artwork(art_id, "Primary", 400) {
        poster = poster.child(
            el().w_full()
                .h_full()
                .pixels_fit(img.pixels(), SurfaceFit::Fill),
        );
    }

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
    } else if item.position_secs > 10.0 {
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

    let header_overlay = row()
        .absolute(0.0, 0.0)
        .w_full()
        .h(backdrop_h)
        .px(32.0)
        .py(22.0)
        .gap(24.0)
        .center_y()
        .child(poster)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(10.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(
                            Button::new("Back")
                                .key("det-back")
                                .size(ButtonSize::Small)
                                .on_press(|app: &mut App| {
                                    let prev = app.prev_route.clone();
                                    app.navigate(prev);
                                })
                                .build(p),
                        )
                        .child(
                            text(
                                item.genres
                                    .iter()
                                    .take(3)
                                    .cloned()
                                    .collect::<Vec<_>>()
                                    .join(" · "),
                            )
                            .font(p.meta())
                            .color(p.spec.accent),
                        ),
                )
                .child(
                    text(item.name.clone())
                        .font(p.headline())
                        .color(Color::srgb(0xf4f0e8))
                        .max_lines(2),
                )
                .child(
                    item.overview
                        .as_deref()
                        .map(|o| {
                            text(o.to_string())
                                .font(p.description())
                                .color(Color::srgba_u8(228, 223, 214, 225))
                                .max_lines(3)
                                .max_w(720.0)
                        })
                        .unwrap_or_else(|| el().h(0.0)),
                )
                .child(
                    row()
                        .gap(8.0)
                        .pt(4.0)
                        .child(
                            Button::new(play_label)
                                .key("det-play")
                                .tone(ButtonTone::Primary)
                                .on_press(move |app: &mut App| app.play_item(play_id.clone(), None))
                                .build(p),
                        )
                        .child(
                            Button::new("Queue")
                                .key("det-queue")
                                .on_press(move |app: &mut App| {
                                    app.send(DaemonReq::QueueAdd(q_id.clone()))
                                })
                                .build(p),
                        )
                        .child(
                            Button::new("Download")
                                .key("det-dl")
                                .on_press(move |app: &mut App| {
                                    app.send(DaemonReq::DownloadAdd(dl_id.clone()))
                                })
                                .build(p),
                        )
                        .child(
                            Button::new(if item.played {
                                "Watched ✓"
                            } else {
                                "Mark watched"
                            })
                            .key("det-played")
                            .on_press(move |app: &mut App| {
                                app.send(DaemonReq::SetPlayed {
                                    item_id: played_id.clone(),
                                    played: next_played,
                                })
                            })
                            .build(p),
                        )
                        .child(
                            Button::new("Identify / Fix Match")
                                .key("det-identify")
                                .on_press(move |app: &mut App| {
                                    app.admin_forms.identify_query = TextEdit::new(&fix_name);
                                    app.admin_forms.identify_results.clear();
                                    app.dialog = Some(Dialog::Identify {
                                        item_id: fix_id.clone(),
                                        item_type: fix_type.clone(),
                                    });
                                })
                                .build(p),
                        ),
                ),
        );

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
    if let Some(ref td) = det.track_decision {
        reg_fields.push(("track brain", td.reason.clone()));
    }
    if let Some(r) = item.community_rating {
        reg_fields.push(("rating", format!("{r:.1}")));
    }

    let mut body = col().w_full().gap(24.0).pb(48.0).child(
        el().w_full()
            .h(backdrop_h)
            .child(backdrop)
            .child(scrim)
            .child(header_overlay),
    );

    if !reg_fields.is_empty() {
        body = body.child(col().px(28.0).child(catalog_register(p, &reg_fields)));
    }

    if !item.studios.is_empty() || !item.people.is_empty() {
        let mut chips = row().w_full().gap(8.0).wrap();
        for st in item.studios.iter().take(4) {
            let sname = st.clone();
            chips = chips.child(
                Button::new(format!("studio · {st}"))
                    .key(format!("studio-chip-{st}"))
                    .size(ButtonSize::Small)
                    .on_press(move |app: &mut App| app.navigate(Route::Studio(sname.clone())))
                    .build(p),
            );
        }
        for person in item.people.iter().take(10) {
            let pname = person.name.clone();
            let role = if person.kind.is_empty() {
                String::new()
            } else {
                format!("{} · ", person.kind.to_ascii_lowercase())
            };
            chips = chips.child(
                Button::new(format!("{role}{}", person.name))
                    .key(format!("person-chip-{}-{}", person.kind, person.name))
                    .size(ButtonSize::Small)
                    .on_press(move |app: &mut App| app.navigate(Route::Person(pname.clone())))
                    .build(p),
            );
        }
        body = body.child(
            col()
                .px(28.0)
                .gap(8.0)
                .child(p.section_label("credits & studios (click to explore archive)"))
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
                }
            })
            .build(p);

        let mut ep_col = col().w_full().gap(2.0);
        for ep in det
            .episodes
            .iter()
            .filter(|e| e.season_number.unwrap_or(1) == active_season_num)
        {
            ep_col = ep_col.child(episode_row(p, ep));
        }

        body = body.child(
            col()
                .px(28.0)
                .gap(10.0)
                .child(tabs)
                .child(p.divider())
                .child(ep_col),
        );
    }

    if !det.similar.is_empty() {
        let mut sim_row = row().gap(14.0);
        for sim in det.similar.iter().take(8) {
            sim_row = sim_row.child(media_card(s, p, sim, "similar", false));
        }
        body = body.child(
            col()
                .px(28.0)
                .gap(10.0)
                .child(p.section_label("related in your archive"))
                .child(el().w_full().scroll_x().scroll_x_wheel(true).child(sim_row)),
        );
    }

    col()
        .w_full()
        .h_full()
        .scroll(ScrollSpec::default())
        .child(body)
}

fn episode_row(p: Paint, ep: &MediaItem) -> El {
    let play_id = ep.id.clone();
    let dl_id = ep.id.clone();
    let q_id = ep.id.clone();
    let prewarm_id = ep.id.clone();

    let num = ep
        .episode_number
        .map(|n| format!("{n:02}"))
        .unwrap_or_else(|| "—".into());
    let title = format!("{num}  {}", ep.name);
    let runtime = if ep.runtime_secs > 60.0 {
        format_runtime_short(ep.runtime_secs)
    } else {
        String::new()
    };

    let mut lr = ListRow::new(format!("ep-{}", ep.id), title)
        .trailing(runtime)
        .unread(!ep.played);
    if let Some(ref vb) = ep.video_badge() {
        lr = lr.secondary(vb.clone());
    }
    if ep.offline_status.as_deref() == Some("completed") {
        lr = lr.tag("offline", Tone::Success);
    } else if ep.position_secs > 10.0 && !ep.played {
        lr = lr.tag(
            format!("{} left", format_runtime_short(ep.remaining_secs())),
            Tone::Accent,
        );
    }

    row()
        .key(format!("ep-wrap-{}", ep.id))
        .w_full()
        .gap(8.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .on_hover(move |app: &mut App| {
            app.send(DaemonReq::Prewarm(prewarm_id.clone()));
        })
        .child(
            el().grow(1.0)
                .min_w(0.0)
                .on_press(move |app: &mut App, _tx: &mut Tx| app.play_item(play_id.clone(), None))
                .child(lr.build(p)),
        )
        .child(
            Button::new("+Queue")
                .key(format!("ep-q-{}", ep.id))
                .size(ButtonSize::Small)
                .on_press(move |app: &mut App| app.send(DaemonReq::QueueAdd(q_id.clone())))
                .build(p),
        )
        .child(
            Button::new("Download")
                .key(format!("ep-dl-{}", ep.id))
                .size(ButtonSize::Small)
                .on_press(move |app: &mut App| app.send(DaemonReq::DownloadAdd(dl_id.clone())))
                .build(p),
        )
}
