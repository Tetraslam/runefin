use std::hash::{DefaultHasher, Hash, Hasher};

use rune::tok::motion;
use rune::{Cursor, El, ScrollSpec, Tx, col, row, spacer, text};
use rune_ui::{
    Button, ButtonSize, ButtonTone, EmptyState, ListRow, Paint, Segmented, TextField, Tone, icons,
};
use runefin_core::models::MediaItem;

use crate::client::DaemonReq;
use crate::state::App;
use crate::theme::{floating_sheet, ghost_action, primary_cta, sans, serif};

/// Runtime presets: segment label and the text it puts in the minutes field.
const RUNTIMES: [(&str, &str); 4] = [("90m", "90"), ("120m", "120"), ("150m", "150"), ("Any", "")];

const CHIP_H: f32 = 30.;
/// Height of the rooms card while nobody is watching together.
const ROOM_BAR_H: f32 = 52.;

fn guest_names(csv: &str) -> impl Iterator<Item = &str> {
    csv.split(',').map(str::trim).filter(|n| !n.is_empty())
}

fn has_guest(csv: &str, name: &str) -> bool {
    guest_names(csv).any(|n| n.eq_ignore_ascii_case(name))
}

/// Adds or removes `name`, leaving every other typed name in place.
fn toggle_guest(csv: &str, name: &str) -> String {
    let mut names: Vec<&str> = guest_names(csv)
        .filter(|n| !n.eq_ignore_ascii_case(name))
        .collect();
    if !has_guest(csv, name) {
        names.push(name);
    }
    names.join(", ")
}

fn guest_chip(name: &str, on: bool, p: Paint) -> El {
    let (fill, edge, ink) = if on {
        (
            p.spec.accent.alpha(0.16),
            p.spec.accent.alpha(0.55),
            p.spec.accent,
        )
    } else {
        (p.spec.ink.alpha(0.04), p.spec.ink.alpha(0.14), p.text())
    };
    let picked = name.to_owned();
    row()
        .key(format!("room-user-{name}"))
        .role("button")
        .label(if on {
            format!("{name}, included")
        } else {
            format!("{name}, not included")
        })
        .h(CHIP_H)
        .px(13.)
        .radius(CHIP_H / 2.)
        .center_y()
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2., 2., p.spec.accent)
        .motion(motion::SNAPPY)
        .fill(fill)
        .hover_fill(p.spec.accent.alpha(if on { 0.24 } else { 0.09 }))
        .border(1., edge)
        .on_press(move |app: &mut App| {
            let next = toggle_guest(&app.room_other_users.text, &picked);
            app.room_other_users.replace_text_recorded(next);
            // The old picks were for other guests.
            app.room_results.clear();
        })
        .child(text(name.to_owned()).font(sans(13., 550., 17.)).color(ink))
}

/// One chip tall from the first frame, so the form holds still when the users arrive.
fn guest_picker(s: &App, p: Paint) -> El {
    let chips = row().w_full().min_h(CHIP_H).gap(8.).center_y().flex_wrap();
    let note = |copy: &str| text(copy.to_owned()).font(p.description()).color(p.muted());
    let Some(admin) = &s.admin else {
        return chips
            .key("room-users-loading")
            .role("status")
            .label("Loading guests")
            .children([64., 82., 56.].map(|w| {
                rune::el()
                    .w(w)
                    .h(CHIP_H)
                    .radius(CHIP_H / 2.)
                    .fill(p.spec.ink.alpha(0.05))
            }))
            .child(note("Loading guests…"));
    };
    // Your own history is always excluded.
    let guests: Vec<El> = admin
        .users
        .iter()
        .filter(|u| !u.is_disabled && !u.name.eq_ignore_ascii_case(&s.config.jellyfin_user))
        .map(|u| guest_chip(&u.name, has_guest(&s.room_other_users.text, &u.name), p))
        .collect();
    if guests.is_empty() {
        return chips.child(note("No other Jellyfin users"));
    }
    chips.children(guests)
}

/// `App` prefetches only the first posters, so ask for the rest once each result set mounts.
fn results(s: &App, items: &[MediaItem], p: Paint) -> El {
    let mut hash = DefaultHasher::new();
    for item in items {
        item.id.hash(&mut hash);
    }
    col()
        .key(format!("room-results-{:x}", hash.finish()))
        .w_full()
        .on_mount(|app: &mut App, _: &mut Tx| {
            let art: Vec<_> = app
                .room_results
                .iter()
                .map(|item| {
                    let (id, kind, w) = crate::views::card_art_spec(item, false);
                    (id.to_owned(), kind, w)
                })
                .collect();
            for (id, kind, w) in art {
                app.request_artwork(&id, kind, w);
            }
        })
        .child(crate::views::library::poster_grid(
            s, p, items, "room", false,
        ))
}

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
    let other_users = guest_names(&app.room_other_users.text)
        .map(str::to_owned)
        .collect();
    app.room_results.clear();
    app.send(DaemonReq::RoomFilter {
        other_users,
        max_runtime_mins,
        exclude_anime: app.room_exclude_anime,
        movies_only: true,
    });
    tx.blur();
}

// Playback may not have started yet. The room list also reports Jellyfin usernames.
fn joined_room(s: &App) -> Option<&str> {
    s.playback.syncplay_group_id.as_deref().or_else(|| {
        let user = s.config.jellyfin_user.trim();
        s.syncplay_groups.iter().find_map(|g| {
            (!user.is_empty() && g.participants.iter().any(|n| n.eq_ignore_ascii_case(user)))
                .then_some(g.group_id.as_str())
        })
    })
}

fn rooms_card(s: &App, p: Paint) -> El {
    let title = |copy: String| text(copy).font(sans(15., 600., 20.)).color(p.text());
    if let Some(ref err) = s.syncplay_error {
        return floating_sheet(p).key("sp-rooms").w_full().child(
            row()
                .w_full()
                .px(16.)
                .py(8.)
                .gap(12.)
                .center_y()
                .child(
                    col()
                        .grow(1.)
                        .min_w(0.)
                        .child(title("Could not load SyncPlay rooms".into()).color(p.accent()))
                        .child(
                            text(err.clone())
                                .font(p.description())
                                .color(p.muted())
                                .wrap()
                                .wrap_anywhere(),
                        ),
                )
                .child(
                    primary_cta("sp-retry", "Retry", None, p)
                        .h(34.)
                        .on_press(|app: &mut App| app.send(DaemonReq::FetchSyncPlay)),
                ),
        );
    }
    let name = rune::el().grow(1.).min_w(0.).child(
        TextField::new("sp-room-name", &s.syncplay_new_room, |app: &mut App| {
            &mut app.syncplay_new_room
        })
        .placeholder("Room name")
        .on_submit(create_room)
        .build(p),
    );
    let create = primary_cta("sp-create", "Create room", None, p)
        .h(34.)
        .on_press(create_room);

    let join = |id: &str, label: String| {
        let gid = id.to_owned();
        Button::new(label)
            .key(format!("sp-join-{id}"))
            .size(ButtonSize::Small)
            .tone(ButtonTone::Primary)
            .on_press(move |app: &mut App| app.send(DaemonReq::SyncPlayJoin(gid.clone())))
            .build(p)
    };
    let Some(active) = joined_room(s) else {
        let available = if s.syncplay_groups.is_empty() {
            title("No active rooms".into())
        } else {
            let mut buttons = row().gap(8.).center_y();
            for g in &s.syncplay_groups {
                buttons = buttons.child(join(&g.group_id, format!("Join {}", g.group_name)));
            }
            rune::el()
                .grow(1.)
                .min_w(0.)
                .scroll_x()
                .scroll_x_wheel(true)
                .scroll_edge_fade(12.)
                .child(buttons)
        };
        return floating_sheet(p).key("sp-rooms").w_full().child(
            row()
                .w_full()
                .h(ROOM_BAR_H)
                .px(16.)
                .gap(12.)
                .center_y()
                .child(available)
                .child(name)
                .child(create),
        );
    };

    let mut groups = col().w_full().gap(4.);
    for g in &s.syncplay_groups {
        groups = groups.child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(
                    rune::el().grow(1.).min_w(0.).child(
                        ListRow::new(format!("sp-g-{}", g.group_id), g.group_name.clone())
                            .secondary(g.participants.join(", "))
                            .tag(g.state.clone(), Tone::Accent)
                            .build(p),
                    ),
                )
                .child(if g.group_id == active {
                    title("Joined".into())
                } else {
                    join(&g.group_id, "Join".into())
                }),
        );
    }
    floating_sheet(p)
        .key("sp-rooms")
        .w_full()
        .padding(16.)
        .gap(12.)
        .child(
            row()
                .w_full()
                .center_y()
                .child(title(format!(
                    "SyncPlay rooms · {}",
                    s.syncplay_groups.len()
                )))
                .child(spacer())
                .child(
                    ghost_action("sp-leave", "Leave room", None, p)
                        .on_press(|app: &mut App| app.send(DaemonReq::SyncPlayLeave)),
                ),
        )
        .child(groups)
        .child(p.divider())
        .child(row().w_full().gap(10.).center_y().child(name).child(create))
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
            ghost_action("sp-refresh", "Refresh", None, p).on_press(|app: &mut App| {
                app.send(DaemonReq::FetchSyncPlay);
                // Also the way back from a failed guest load.
                if app.admin.is_none() {
                    app.send(DaemonReq::FetchAdminOverview);
                }
            }),
        );

    let rooms = rooms_card(s, p);
    let room_fields = row()
        .w_full()
        .gap(12.)
        .child(
            rune::el().min_w(0.).grow(1.).child(
                TextField::new("room-users", &s.room_other_users, |app: &mut App| {
                    &mut app.room_other_users
                })
                .label("Guest usernames")
                .placeholder("Comma separated")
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
    let minutes = s.room_max_mins.text.trim();
    let runtime = Segmented::new(
        "room-runtime",
        &RUNTIMES.map(|(label, _)| label),
        RUNTIMES.iter().position(|(_, mins)| *mins == minutes),
    )
    .label("Max runtime")
    .on_pick(|app: &mut App, i, _: &mut Tx| {
        app.room_max_mins.replace_text_recorded(RUNTIMES[i].1);
        app.room_results.clear();
    })
    .build(p);
    let room_actions = row()
        .w_full()
        .center_y()
        .gap(10.)
        .flex_wrap()
        .child(runtime)
        .child(
            Button::new(if s.room_exclude_anime {
                "Anime excluded"
            } else {
                "Anime included"
            })
            .key("room-anime-toggle")
            .size(ButtonSize::Small)
            .on_press(|app: &mut App| {
                app.room_exclude_anime = !app.room_exclude_anime;
                app.room_results.clear();
            })
            .build(p),
        )
        .child(spacer())
        .child(
            primary_cta("room-find", "Find movies", None, p)
                .h(34.)
                .on_press(find_movies),
        );
    let mut body = col().w_full().px(28.).py(14.).gap(14.).child(rooms).child(
        floating_sheet(p)
            .w_full()
            .padding(16.)
            .gap(10.)
            .child(
                col()
                    .w_full()
                    .gap(2.)
                    .child(
                        text("Room-night picker")
                            .font(sans(15., 600., 20.))
                            .color(p.text()),
                    )
                    .child(
                        text("Find movies nobody in the room has watched.")
                            .font(p.description())
                            .color(p.muted())
                            .wrap(),
                    ),
            )
            .child(guest_picker(s, p))
            .child(room_fields)
            .child(room_actions),
    );
    let n = s.room_results.len();
    body = if n == 0 {
        // The bridge reports neither an empty match nor a failed search.
        body.child(
            EmptyState::new("room-empty", &icons::SEARCH, "No picks to show")
                .description(
                    "Choose who is watching, then find movies. If nothing turns up, check the usernames or allow a longer runtime.",
                )
                .build(p),
        )
    } else {
        body.child(p.section_label(&format!("{n} {}", if n == 1 { "match" } else { "matches" })))
            .child(results(s, &s.room_results, p))
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_room_fetch_replaces_empty_state_until_recovery() {
        let mut app = App::new();
        app.route = crate::state::Route::SyncPlay;
        app.syncplay_error = Some("HTTP 502".into());
        let mut rt = rune::Runtime::new(app, crate::view, (760., 520.), rune::Env::new(true, 1.));
        rt.frame(1. / 60.);
        assert!(rt.find("sp-retry").is_some());
        rt.update(|app, _| app.syncplay_error = None);
        rt.frame(1. / 60.);
        assert!(rt.find("sp-retry").is_none());
        assert!(rt.find("sp-create").is_some());
    }

    #[test]
    fn unjoined_bar_keeps_find_movies_above_the_fold() {
        let mut app = App::new();
        app.route = crate::state::Route::SyncPlay;
        let mut rt = rune::Runtime::new(app, crate::view, (900., 700.), rune::Env::new(true, 1.));
        rt.update(|_, _| {});
        rt.frame(1. / 60.);
        let bounds = |key: &str| {
            rt.elements()
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
                .target
        };
        assert!(rt.find("sp-leave").is_none());
        assert!(bounds("sp-rooms")[3] <= ROOM_BAR_H + 2.);
        let [x, y, w, h] = bounds("room-find");
        assert!(x + w <= 900. && y + h <= 600., "{x} {y} {w} {h}");
    }

    #[test]
    fn another_users_room_does_not_offer_leave() {
        let mut app = App::new();
        app.config.jellyfin_user = "Sam".into();
        app.syncplay_groups
            .push(runefin_core::models::SyncPlayGroup {
                group_id: "room".into(),
                group_name: "Friday".into(),
                participants: vec!["Sammy".into()],
                state: String::new(),
                last_updated_at: String::new(),
            });
        assert_eq!(joined_room(&app), None);
        app.syncplay_groups[0].participants.push("sam".into());
        assert_eq!(joined_room(&app), Some("room"));
        app.playback.syncplay_group_id = Some("current".into());
        assert_eq!(joined_room(&app), Some("current"));
    }

    #[test]
    fn toggling_a_guest_keeps_custom_names() {
        assert_eq!(toggle_guest("", "bill"), "bill");
        assert_eq!(toggle_guest("arav, someone", "bill"), "arav, someone, bill");
        assert_eq!(toggle_guest(" Arav ,, someone", "arav"), "someone");
        assert!(!has_guest("aravind", "arav"));
    }
}
