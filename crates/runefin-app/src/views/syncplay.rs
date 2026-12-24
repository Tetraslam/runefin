use rune::{El, ScrollSpec, col, row, spacer, text};
use rune_ui::{Button, ButtonSize, ButtonTone, EmptyState, ListRow, Paint, TextField, Tone, icons};

use crate::client::DaemonReq;
use crate::state::App;
use crate::theme::{floating_sheet, ghost_action, primary_cta, sans, serif};

fn create_room(app: &mut App, tx: &mut rune::Tx) {
    let name = app.syncplay_new_room.text.trim();
    if name.is_empty() {
        app.toast("Enter a room name", None, tx);
        return;
    }
    app.send(DaemonReq::SyncPlayCreate(name.to_owned()));
    tx.blur();
}

fn find_movies(app: &mut App, tx: &mut rune::Tx) {
    let runtime = app.room_max_mins.text.trim();
    let max_runtime_mins = if runtime.is_empty() {
        None
    } else if let Ok(n) = runtime.parse::<f64>()
        && n.is_finite()
        && n > 0.
    {
        Some(n)
    } else {
        app.toast("Enter a positive runtime in minutes", None, tx);
        return;
    };
    let other_users = app
        .room_other_users
        .text
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    app.send(DaemonReq::RoomFilter {
        other_users,
        max_runtime_mins,
        exclude_anime: app.room_exclude_anime,
        movies_only: true,
    });
    tx.blur();
}

pub fn view(s: &App, p: Paint) -> El {
    let header = row()
        .w_full()
        .px(28.0)
        .py(16.0)
        .gap(12.0)
        .center_y()
        .child(
            text("syncplay & room night")
                .font(serif(29., 600., 36.))
                .color(p.text()),
        )
        .child(spacer())
        .child(
            ghost_action("sp-refresh", "Refresh", None, p)
                .on_press(|app: &mut App| app.send(DaemonReq::FetchSyncPlay)),
        );

    let create_row = row()
        .w_full()
        .gap(10.0)
        .center_y()
        .child(
            rune::el().grow(1.).min_w(0.).child(
                TextField::new("sp-room-name", &s.syncplay_new_room, |app: &mut App| {
                    &mut app.syncplay_new_room
                })
                .placeholder("Room name")
                .on_submit(create_room)
                .build(p),
            ),
        )
        .child(
            primary_cta("sp-create", "Create SyncPlay room", None, p)
                .h(34.)
                .on_press(create_room),
        );

    let groups_el = if s.syncplay_groups.is_empty() {
        EmptyState::new("sp-empty", &icons::GLOBE, "No active SyncPlay rooms")
            .description("Create a room to watch together on tetrapod.")
            .build(p)
    } else {
        let mut c = col().w_full().gap(4.0);
        for g in &s.syncplay_groups {
            let gid = g.group_id.clone();
            c = c.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        rune::el().grow(1.0).min_w(0.0).child(
                            ListRow::new(format!("sp-g-{}", g.group_id), g.group_name.clone())
                                .secondary(g.participants.join(", "))
                                .tag(g.state.clone(), Tone::Accent)
                                .build(p),
                        ),
                    )
                    .child(
                        Button::new("Join")
                            .key(format!("sp-join-{}", g.group_id))
                            .size(ButtonSize::Small)
                            .tone(ButtonTone::Primary)
                            .on_press(move |app: &mut App| {
                                app.send(DaemonReq::SyncPlayJoin(gid.clone()))
                            })
                            .build(p),
                    ),
            );
        }
        c
    };

    let room_fields = row()
        .w_full()
        .gap(12.)
        .child(
            rune::el().min_w(0.).grow(1.).child(
                TextField::new("room-users", &s.room_other_users, |app: &mut App| {
                    &mut app.room_other_users
                })
                .label("Also unwatched by")
                .placeholder("arav, bill")
                .on_submit(find_movies)
                .build(p),
            ),
        )
        .child(
            rune::el().w(150.).child(
                TextField::new("room-mins", &s.room_max_mins, |app: &mut App| {
                    &mut app.room_max_mins
                })
                .label("Max runtime (min)")
                .placeholder("Any length")
                .on_submit(find_movies)
                .build(p),
            ),
        );
    let room_actions = row()
        .w_full()
        .center_y()
        .gap(10.)
        .child(
            Button::new(if s.room_exclude_anime {
                "Anime excluded"
            } else {
                "Anime included"
            })
            .key("room-anime-toggle")
            .size(ButtonSize::Small)
            .on_press(|app: &mut App| app.room_exclude_anime = !app.room_exclude_anime)
            .build(p),
        )
        .child(spacer())
        .child(
            primary_cta("room-find", "Find movies for room", None, p)
                .h(34.)
                .on_press(find_movies),
        );
    let card = || floating_sheet(p).w_full().padding(20.).gap(14.);
    let mut body = col()
        .w_full()
        .px(28.)
        .py(20.)
        .gap(24.)
        .child(
            card()
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .child(
                            text(format!("SyncPlay rooms · {}", s.syncplay_groups.len()))
                                .font(sans(15., 600., 20.))
                                .color(p.text()),
                        )
                        .child(spacer())
                        .child(
                            ghost_action("sp-leave", "Leave room", None, p)
                                .on_press(|app: &mut App| app.send(DaemonReq::SyncPlayLeave)),
                        ),
                )
                .child(create_row)
                .child(p.divider())
                .child(groups_el),
        )
        .child(
            card()
                .child(
                    text("Room-night picker")
                        .font(sans(15., 600., 20.))
                        .color(p.text()),
                )
                .child(
                    text(
                        "Find movies nobody has watched. Separate Jellyfin usernames with commas.",
                    )
                    .font(p.description())
                    .color(p.muted())
                    .wrap(),
                )
                .child(room_fields)
                .child(room_actions),
        );
    if !s.room_results.is_empty() {
        body = body
            .child(p.section_label(&format!("{} matches", s.room_results.len())))
            .child(crate::views::library::poster_grid(
                s,
                p,
                &s.room_results,
                "room",
                false,
            ));
    }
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
                .child(body),
        )
}
