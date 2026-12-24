use rune::{El, ScrollSpec, col, row, spacer, text};
use rune_ui::{Button, ButtonSize, ButtonTone, EmptyState, ListRow, Paint, TextField, Tone, icons};

use crate::client::DaemonReq;
use crate::state::App;
use crate::views::library::poster_grid;

pub fn view(s: &App, p: Paint) -> El {
    let header = row()
        .w_full()
        .px(28.0)
        .py(16.0)
        .gap(12.0)
        .center_y()
        .child(
            text("syncplay & room night")
                .font(p.headline())
                .color(p.text()),
        )
        .child(spacer())
        .child(
            Button::new("Leave room")
                .key("sp-leave")
                .size(ButtonSize::Small)
                .on_press(|app: &mut App| app.send(DaemonReq::SyncPlayLeave))
                .build(p),
        )
        .child(
            Button::new("Refresh")
                .key("sp-refresh")
                .size(ButtonSize::Small)
                .on_press(|app: &mut App| app.send(DaemonReq::FetchSyncPlay))
                .build(p),
        );

    let create_row = row()
        .w_full()
        .gap(10.0)
        .center_y()
        .child(
            rune::el().w(280.0).child(
                TextField::new("sp-room-name", &s.syncplay_new_room, |app: &mut App| {
                    &mut app.syncplay_new_room
                })
                .placeholder("room name (e.g. softmax movie night)")
                .build(p),
            ),
        )
        .child(
            Button::new("Create SyncPlay room")
                .key("sp-create")
                .tone(ButtonTone::Primary)
                .on_press(|app: &mut App| {
                    let name = app.syncplay_new_room.text.trim().to_string();
                    if !name.is_empty() {
                        app.send(DaemonReq::SyncPlayCreate(name));
                    }
                })
                .build(p),
        );

    let groups_el = if s.syncplay_groups.is_empty() {
        EmptyState::new("sp-empty", &icons::GLOBE, "No active SyncPlay rooms")
            .description(
                "Create a room above to watch in sync with housemates or friends on tetrapod.",
            )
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

    let room_controls = row()
        .w_full()
        .gap(10.0)
        .child(
            rune::el().w(220.0).child(
                TextField::new("room-users", &s.room_other_users, |app: &mut App| {
                    &mut app.room_other_users
                })
                .label("Also unwatched by")
                .placeholder("arav, bill")
                .build(p),
            ),
        )
        .child(
            rune::el().w(120.0).child(
                TextField::new("room-mins", &s.room_max_mins, |app: &mut App| {
                    &mut app.room_max_mins
                })
                .label("Max runtime (m)")
                .placeholder("135")
                .build(p),
            ),
        )
        .child(
            rune::el().pt(22.0).child(
                Button::new(if s.room_exclude_anime {
                    "Exclude anime: On"
                } else {
                    "Exclude anime: Off"
                })
                .key("room-anime-toggle")
                .size(ButtonSize::Small)
                .on_press(|app: &mut App| app.room_exclude_anime = !app.room_exclude_anime)
                .build(p),
            ),
        )
        .child(
            rune::el().pt(22.0).child(
                Button::new("Find movies for room")
                    .key("room-find")
                    .tone(ButtonTone::Primary)
                    .on_press(|app: &mut App| {
                        let others: Vec<String> = app
                            .room_other_users
                            .text
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .collect();
                        let max_mins = app.room_max_mins.text.trim().parse::<f64>().ok();
                        app.send(DaemonReq::RoomFilter {
                            other_users: others,
                            max_runtime_mins: max_mins,
                            exclude_anime: app.room_exclude_anime,
                            movies_only: true,
                        });
                    })
                    .build(p),
            ),
        );

    let body = col()
        .w_full()
        .px(28.0)
        .py(20.0)
        .gap(24.0)
        .child(
            col()
                .w_full()
                .gap(12.0)
                .child(p.section_label("active syncplay groups"))
                .child(create_row)
                .child(groups_el),
        )
        .child(p.divider())
        .child(
            col()
                .w_full()
                .gap(14.0)
                .child(p.section_label("room-night picker"))
                .child(room_controls)
                .child(if s.room_results.is_empty() {
                    text("pick who's in the room and click Find movies to filter unwatched titles across accounts.")
                        .font(p.description())
                        .color(p.muted())
                } else {
                    poster_grid(s, p, &s.room_results, "room", false)
                }),
        );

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
                .child(body),
        )
}
