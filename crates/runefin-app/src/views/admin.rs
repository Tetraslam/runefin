use std::collections::HashMap;

use rune::{
    Cursor, El, ScrollSnapAlign, ScrollSnapType, ScrollSpec, TextEdit, Tx, col, el, row, spacer,
    text,
};
use rune_ui::{
    Button, ButtonSize, ButtonTone, Callout, ConfirmButton, ConfirmState, EmptyState, FactRow,
    Paint, SettingsCard, SettingsRow, StatusPill, SurfaceLevel, TabBar, TabItem, TextField, Tone,
    icons, surface,
};

use runefin_core::models::{
    AdminOverview, JellyfinUser, RemoteSession, ServerLogFile, format_duration,
};

use crate::client::DaemonReq;
use crate::state::{AdminTab, App, Dialog, Route};
use crate::theme::{
    GUT, clean_display_title, floating_sheet, ghost_action, mono, num, primary_cta, sans, serif,
    serif_i,
};

pub fn view(s: &App, p: Paint, tab: AdminTab) -> El {
    let tab_items = vec![
        TabItem::new("ops", "Daily Ops"),
        TabItem::new("users", "Users").count(s.admin.as_ref().map(|a| a.users.len()).unwrap_or(0)),
        TabItem::new("tasks", "Scheduled Tasks")
            .count(s.admin.as_ref().map(|a| a.tasks.len()).unwrap_or(0)),
        TabItem::new("keys", "API Keys & Plugins"),
        TabItem::new("logs", "Server Logs"),
    ];

    let header = col()
        .w_full()
        .child(
            row()
                .w_full()
                .px(28.0)
                .pt(16.0)
                .pb(10.0)
                .gap(12.0)
                .center_y()
                .child(text("tetrapod").font(serif(29., 600., 36.)).color(p.text()))
                .child(
                    s.admin
                        .as_ref()
                        .map(|a| {
                            StatusPill::new(format!("Jellyfin {}", a.server.version))
                                .key("admin-version")
                                .tone(Tone::Neutral)
                                .build(p)
                        })
                        .unwrap_or_else(|| el().w(0.0)),
                )
                .child(spacer())
                .child(
                    ghost_action("admin-refresh", "Refresh", None, p)
                        .on_press(|app: &mut App| app.send(DaemonReq::FetchAdminOverview)),
                )
                .children((tab == AdminTab::DailyOps).then(|| {
                    primary_cta("admin-scan", "Scan all libraries", None, p)
                        .on_press(|app: &mut App| app.send(DaemonReq::AdminScan))
                })),
        )
        .child(
            row().px(28.0).child(
                TabBar::new("admin-tabs", tab_items, tab.id())
                    .on_pick(|app: &mut App, id: &str| {
                        app.navigate(Route::Admin(AdminTab::from_id(id)));
                    })
                    .build(p),
            ),
        )
        .child(p.divider());

    let content = match &s.admin {
        None => col().padding(32.0).child(
            EmptyState::new(
                "admin-loading",
                &icons::SHIELD,
                "Loading Jellyfin admin telemetry…",
            )
            .action(
                Button::new("Fetch now")
                    .key("admin-load-now")
                    .on_press(|app: &mut App| app.send(DaemonReq::FetchAdminOverview))
                    .build(p),
            )
            .build(p),
        ),
        Some(ov) => match tab {
            AdminTab::DailyOps => daily_ops(s, ov, p),
            AdminTab::Users => users_tab(s, ov, p),
            AdminTab::Tasks => tasks_tab(ov, p),
            AdminTab::KeysPlugins => keys_plugins_tab(s, ov, p),
            AdminTab::Logs => logs_tab(s, ov, p),
        },
    };

    // Logs fill the pane and scroll inside it. Every other tab scrolls as one page.
    let fills = tab == AdminTab::Logs && s.admin.is_some();
    let mut body = col().w_full().grow(1.0).min_h(0.0);
    if !fills {
        body = body.scroll(ScrollSpec::default());
    }
    col()
        .w_full()
        .h_full()
        .child(header)
        .child(body.child(content))
}

/// A section label on the same left edge as the cards under it.
fn heading(title: &str, accessory: Option<El>, p: Paint) -> El {
    row()
        .key("heading")
        .w_full()
        .h(30.)
        .gap(GUT)
        .center_y()
        .child(p.section_label(title).grow(1.))
        .children(accessory)
}

fn section(
    key: impl Into<String>,
    title: &str,
    accessory: Option<El>,
    rows: Vec<El>,
    p: Paint,
) -> El {
    col()
        .key(key.into())
        .w_full()
        .gap(GUT)
        .child(heading(title, accessory, p))
        .child(SettingsCard::new("card").rows(rows).build(p))
}

/// Sets a destructive control apart from the routine ones beside it.
fn set_apart(control: El, p: Paint) -> El {
    row()
        .key("destructive")
        .gap(12.)
        .center_y()
        .child(el().w(1.).h(18.).ml(4.).fill(p.spec.border_strong))
        .child(control)
}

fn meter(p: Paint, fraction: f64) -> El {
    el().w_full()
        .h(3.)
        .radius(1.5)
        .fill(p.spec.ink.alpha(0.1))
        .child(
            el().h_full()
                .w_frac(fraction.clamp(0., 1.) as f32)
                .radius(1.5)
                .fill(p.spec.accent),
        )
}

/// What a session makes the server do, as far as Jellyfin's telemetry proves it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Idle,
    Direct,
    Remux,
    Audio,
    Video,
    /// Transcoding, but nothing says whether the video is being encoded.
    Unknown,
}

fn is_playing(s: &RemoteSession) -> bool {
    s.now_playing_id.is_some() || s.now_playing_name.is_some()
}

fn work(s: &RemoteSession) -> Work {
    if !is_playing(s) {
        return Work::Idle;
    }
    if !s.is_transcoding {
        return Work::Direct;
    }
    let any = |list: &[&str]| {
        s.transcode_reasons
            .iter()
            .any(|r| list.contains(&r.as_str()))
    };
    // DirectStream copies the video whatever the reasons say.
    let copies_video = s.play_method.eq_ignore_ascii_case("DirectStream");
    if !copies_video
        && any(&[
            "VideoCodecNotSupported",
            "VideoProfileNotSupported",
            "VideoLevelNotSupported",
            "VideoResolutionNotSupported",
            "VideoBitDepthNotSupported",
            "VideoFramerateNotSupported",
            "VideoBitrateNotSupported",
            "VideoRangeTypeNotSupported",
            "RefFramesNotSupported",
            "AnamorphicVideoNotSupported",
            "InterlacedVideoNotSupported",
        ])
    {
        return Work::Video;
    }
    let known = |r: &String| r.contains("Audio") || r == "ContainerNotSupported";
    if !copies_video && (s.transcode_reasons.is_empty() || !s.transcode_reasons.iter().all(known)) {
        return Work::Unknown;
    }
    if s.transcode_reasons.iter().any(|r| r.contains("Audio")) {
        Work::Audio
    } else {
        Work::Remux
    }
}

/// "VideoCodecNotSupported" becomes "video codec not supported".
fn humanize(reason: &str) -> String {
    let mut out = String::new();
    for (i, c) in reason.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            out.push(' ');
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// Output codec, speed and reasons. Values Jellyfin did not send are left out.
fn transcode_facts(s: &RemoteSession, work: Work) -> String {
    let mut facts = Vec::new();
    let codec = |c: &Option<String>| {
        c.as_deref()
            .filter(|c| !c.is_empty())
            .map(str::to_uppercase)
    };
    match work {
        Work::Video | Work::Unknown => {
            // Jellyfin names an output codec even when it copies the video.
            facts.extend(codec(&s.transcode_video_codec).map(|c| match work {
                Work::Video => format!("to {c}"),
                _ => format!("{c} output"),
            }));
            facts.extend(
                s.transcode_fps
                    .filter(|f| f.is_finite() && *f > 0.)
                    .map(|f| format!("{f} fps")),
            );
        }
        Work::Audio => {
            facts.extend(codec(&s.transcode_audio_codec).map(|c| format!("audio to {c}")))
        }
        _ => {}
    }
    facts.extend(s.transcode_reasons.iter().map(|r| humanize(r)));
    facts.join(" · ")
}

/// Every distinct reason Jellyfin gave for these sessions, in the order it gave them.
fn reported_reasons(sessions: &[&RemoteSession]) -> String {
    let mut reasons: Vec<String> = Vec::new();
    for reason in sessions.iter().flat_map(|s| &s.transcode_reasons) {
        let reason = humanize(reason);
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
    if reasons.is_empty() {
        "no reason reported".to_owned()
    } else {
        reasons.join(", ")
    }
}

fn now_playing(s: &RemoteSession) -> String {
    let title = clean_display_title(s.now_playing_name.as_deref().unwrap_or("Untitled"));
    match &s.now_playing_series {
        Some(series) => format!("{series} · {title}"),
        None => title,
    }
}

fn daily_ops(s: &App, ov: &AdminOverview, p: Paint) -> El {
    let mut active: Vec<_> = ov.sessions.iter().filter(|s| is_playing(s)).collect();
    active.sort_by(|a, b| (&a.user_name, &a.id).cmp(&(&b.user_name, &b.id)));
    let video: Vec<_> = active
        .iter()
        .filter(|s| work(s) == Work::Video)
        .copied()
        .collect();
    let unknown: Vec<_> = active
        .iter()
        .filter(|s| work(s) == Work::Unknown)
        .copied()
        .collect();
    let audio = active.iter().filter(|s| work(s) == Work::Audio).count();

    let transcoding = video.len() + unknown.len() + audio;

    let mut metrics = row().w_full().center_y();
    for (i, (label, value, ink)) in [
        (
            "ACTIVE STREAMS",
            active.len(),
            if active.is_empty() {
                p.text()
            } else {
                p.spec.accent
            },
        ),
        (
            "TRANSCODING",
            transcoding,
            if transcoding == 0 {
                p.text()
            } else {
                p.tone_mark(Tone::Warning)
            },
        ),
        ("USERS", ov.users.len(), p.text()),
        ("PLUGINS", ov.plugins.len(), p.text()),
    ]
    .into_iter()
    .enumerate()
    {
        if i > 0 {
            metrics = metrics.child(el().w(1.).h(44.).fill(p.spec.border));
        }
        let mut count = row().h(26.).center_y().child(
            text(value.to_string())
                .font(num(22.0, 600.0, 26.0))
                .color(ink),
        );
        if label == "TRANSCODING" && value > 0 {
            count = count
                .px(10.)
                .radius(13.)
                .fill(ink.alpha(0.16))
                .border(1., ink.alpha(0.45));
        }
        metrics = metrics.child(
            col()
                .w(0.)
                .grow(1.)
                .px(16.)
                .gap(4.)
                .child(text(label).font(mono(10.5, 500., 14.)).color(p.muted()))
                .child(row().child(count)),
        );
    }
    let mut c = col()
        .w_full()
        .px(28.0)
        .py(20.0)
        .gap(20.0)
        .child(floating_sheet(p).w_full().py(16.).child(metrics));

    let plural = |n: usize| if n == 1 { "stream" } else { "streams" };
    if !video.is_empty() {
        let lines: Vec<_> = video
            .iter()
            .map(|s| {
                format!(
                    "{}, {}: {}",
                    s.user_name,
                    now_playing(s),
                    transcode_facts(s, Work::Video)
                )
            })
            .collect();
        c = c.child(
            Callout::danger(
                "transcode-alert",
                format!(
                    "Graviton is re-encoding video for {} {}",
                    video.len(),
                    plural(video.len())
                ),
            )
            .role("status")
            .description(lines.join("\n"))
            .build(p),
        );
    }
    if !unknown.is_empty() {
        let lines: Vec<_> = unknown
            .iter()
            .map(|s| format!("{}, {}", s.user_name, now_playing(s)))
            .collect();
        c = c.child(
            Callout::warning(
                "transcode-unknown",
                format!(
                    "{} {} transcoding: {}",
                    unknown.len(),
                    plural(unknown.len()),
                    reported_reasons(&unknown)
                ),
            )
            .role("status")
            .description(format!(
                "{}\nJellyfin has not said whether the video itself is re-encoded.",
                lines.join("\n")
            ))
            .build(p),
        );
    }

    let mut sessions = col()
        .w_full()
        .gap(GUT)
        .child(heading("Active sessions", None, p));
    if active.is_empty() {
        sessions = sessions.child(
            text("Nothing is playing.")
                .font(serif_i(17., 450., 23.))
                .color(p.muted()),
        );
    }
    for sess in &active {
        sessions = sessions.child(session_card(s, sess, p));
    }
    c = c.child(sessions);

    let idle: Vec<_> = ov.sessions.iter().filter(|s| !is_playing(s)).collect();
    if !idle.is_empty() {
        let mut rows = Vec::new();
        for sess in idle {
            rows.push(
                FactRow::new(
                    format!("idle-{}", sess.id),
                    if sess.user_name.is_empty() {
                        "No user"
                    } else {
                        sess.user_name.as_str()
                    },
                    format!("{} · {}", sess.client, sess.device_name),
                )
                .build(p),
            );
        }
        c = c.child(section("admin-idle", "Connected, idle", None, rows, p));
    }

    let mut server = vec![
        FactRow::new("name", "Server name", &ov.server.server_name).build(p),
        FactRow::new("ver", "Jellyfin version", &ov.server.version).build(p),
        FactRow::new("addr", "Local address", &ov.server.local_address).build(p),
    ];

    for lib in &ov.libraries {
        server.push(
            FactRow::new(
                format!("vf-{}", lib.item_id),
                format!("Library · {}", lib.name),
                lib.locations.join(", "),
            )
            .build(p),
        );
    }

    c.child(section("admin-server", "Server", None, server, p))
}

fn session_card(s: &App, sess: &RemoteSession, p: Paint) -> El {
    let work = work(sess);
    let (label, tone) = match work {
        Work::Idle => ("idle", Tone::Muted),
        Work::Direct => ("direct play", Tone::Success),
        Work::Remux => ("remux", Tone::Success),
        Work::Audio => ("audio transcode", Tone::Warning),
        Work::Video => ("video transcode", Tone::Danger),
        Work::Unknown => ("transcode", Tone::Warning),
    };
    let mut clock = format_duration(sess.position_secs);
    if sess.runtime_secs > 0. {
        clock.push_str(&format!(" / {}", format_duration(sess.runtime_secs)));
    }
    if sess.is_paused {
        clock.insert_str(0, "paused · ");
    }
    let mut card = col()
        .key(format!("sess-{}", sess.id))
        .w_full()
        .px(16.)
        .py(13.)
        .gap(9.)
        .fill(p.spec.bg_card)
        .radius(p.m.radii.md)
        .border(1., p.spec.border)
        .child(
            row()
                .w_full()
                .gap(10.)
                .center_y()
                .child(
                    text(sess.user_name.clone())
                        .font(sans(13., 600., 18.))
                        .color(p.text()),
                )
                .child(
                    text(format!("{} · {}", sess.client, sess.device_name))
                        .font(p.meta())
                        .color(p.muted())
                        .grow(1.)
                        .min_w(0.)
                        .truncate(),
                )
                .child(
                    StatusPill::new(label)
                        .key(format!("sess-work-{}", sess.id))
                        .tone(tone)
                        .build(p),
                ),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .gap(12.)
                .child(
                    text(now_playing(sess))
                        .font(serif(19., 550., 24.))
                        .color(p.text())
                        .grow(1.)
                        .min_w(0.)
                        .truncate(),
                )
                .child(text(clock).font(mono(11.5, 500., 16.)).color(p.muted())),
        );
    if sess.runtime_secs > 0. {
        card = card.child(meter(p, sess.position_secs / sess.runtime_secs));
    }
    let facts = transcode_facts(sess, work);
    if !facts.is_empty() {
        card = card.child(
            text(facts)
                .font(p.meta())
                .color(if work == Work::Video {
                    p.danger()
                } else {
                    p.muted()
                })
                .wrap(),
        );
    }

    if !sess.supports_remote_control {
        return card.child(
            text("This client does not accept remote control.")
                .font(p.meta())
                .color(p.muted()),
        );
    }
    // Clients that do not list their commands are left for the server to judge.
    let can_message = sess
        .supported_commands
        .as_ref()
        .is_none_or(|c| c.iter().any(|c| c == "DisplayMessage"));
    if s.admin_forms.message_session_id.as_deref() == Some(&sess.id) {
        return card.child(message_form(s, &sess.id, p));
    }

    // Keyed by title too, so an armed Stop never carries over to the next thing played.
    let playing = (sess.now_playing_id.clone(), sess.now_playing_name.clone());
    let confirm_key = format!(
        "{}|{}",
        sess.id,
        playing.0.as_deref().or(playing.1.as_deref()).unwrap_or("")
    );
    let confirm_st = confirm_state(&s.admin_forms.stop_session_confirm, &confirm_key);
    let (sid_msg, sid_stop) = (sess.id.clone(), sess.id.clone());
    card.child(
        row()
            .w_full()
            .gap(GUT)
            .center_y()
            .child(spacer())
            .child(
                Button::new("Message")
                    .key(format!("sess-msg-{}", sess.id))
                    .disabled(!can_message)
                    .help(if can_message {
                        "Show a message on this device"
                    } else {
                        "This client cannot show messages"
                    })
                    .on_press(move |app: &mut App| {
                        app.admin_forms.message_text = TextEdit::new("");
                        app.admin_forms.message_session_id = Some(sid_msg.clone());
                    })
                    .build(p),
            )
            .child(set_apart(
                ConfirmButton::new(
                    format!("sess-stop-{confirm_key}"),
                    "Stop",
                    confirm_st,
                    move |app: &mut App| {
                        app.admin_forms
                            .stop_session_confirm
                            .entry(confirm_key.clone())
                            .or_default()
                    },
                )
                .confirm_label("Stop playback?")
                .danger_at_rest(true)
                .on_confirm(move |app: &mut App, tx| {
                    let current = app.admin.as_ref().is_some_and(|a| {
                        a.sessions.iter().any(|s| {
                            s.id == sid_stop
                                && s.now_playing_id == playing.0
                                && s.now_playing_name == playing.1
                        })
                    });
                    if current {
                        app.send(DaemonReq::AdminSessionStop(sid_stop.clone()));
                    } else {
                        app.toast("that stream already ended", None, tx);
                    }
                })
                .build(p),
                p,
            )),
    )
}

fn confirm_state(map: &HashMap<String, ConfirmState>, key: &str) -> ConfirmState {
    map.get(key).copied().unwrap_or_default()
}

fn close_message(app: &mut App) {
    app.admin_forms.message_session_id = None;
    app.admin_forms.message_text = TextEdit::new("");
}

fn submit_message(app: &mut App) {
    let text = app.admin_forms.message_text.text.trim().to_owned();
    if text.is_empty() {
        return;
    }
    if let Some(session_id) = app.admin_forms.message_session_id.clone() {
        app.send(DaemonReq::AdminSessionMessage { session_id, text });
        close_message(app);
    }
}

fn message_form(s: &App, session_id: &str, p: Paint) -> El {
    let field = format!("sess-msg-field-{session_id}");
    let input = format!("{field}-input");
    let trigger = format!("sess-msg-{session_id}");
    let owner = session_id.to_owned();
    row()
        .key(format!("sess-msg-form-{session_id}"))
        .w_full()
        .gap(GUT)
        .center_y()
        .on_mount(move |_: &mut App, tx| tx.focus(input.clone(), false))
        // Another card may already have opened its own form.
        .on_unmount(move |app: &mut App, _| {
            if app.admin_forms.message_session_id.as_ref() == Some(&owner) {
                close_message(app);
            }
        })
        .on_escape(move |app: &mut App, tx| {
            close_message(app);
            tx.focus(trigger.clone(), true);
        })
        .child(
            el().grow(1.).min_w(0.).child(
                TextField::new(field, &s.admin_forms.message_text, |app: &mut App| {
                    &mut app.admin_forms.message_text
                })
                .placeholder("Message to show on this device")
                .on_submit(|app, _| submit_message(app))
                .build(p),
            ),
        )
        .child(
            Button::new("Cancel")
                .key("sess-msg-cancel")
                .on_press(close_message)
                .build(p),
        )
        .child(
            Button::new("Send")
                .key("sess-msg-send")
                .tone(ButtonTone::Primary)
                .disabled(s.admin_forms.message_text.text.trim().is_empty())
                .on_press(submit_message)
                .build(p),
        )
}

fn users_tab(s: &App, ov: &AdminOverview, p: Paint) -> El {
    let add_user = primary_cta("admin-new-user", "+ New user", None, p)
        .h(30.)
        .focusable(true)
        .focus_on_press()
        .focus_ring(2., 2., p.spec.accent)
        .on_press(|app: &mut App| {
            app.admin_forms.new_user_name = TextEdit::new("");
            app.admin_forms.new_user_password = TextEdit::new("").secure();
            app.admin_forms.new_user_error = None;
            app.dialog = Some(Dialog::CreateUser);
        });
    let rows = ov.users.iter().map(|u| user_row(s, ov, u, p)).collect();
    col().w_full().px(28.).py(20.).child(section(
        "admin-users-sec",
        "Accounts & playback policies",
        Some(add_user),
        rows,
        p,
    ))
}

fn user_row(s: &App, ov: &AdminOverview, u: &JellyfinUser, p: Paint) -> El {
    let is_self = u
        .name
        .trim()
        .eq_ignore_ascii_case(s.config.jellyfin_user.trim());
    let last_admin = u.is_admin
        && !ov
            .users
            .iter()
            .any(|o| o.id != u.id && o.is_admin && !o.is_disabled);

    let mut badges = row().gap(6.).center_y();
    if u.is_admin {
        badges = badges.child(
            StatusPill::new("admin")
                .key(format!("u-pill-admin-{}", u.id))
                .tone(Tone::Neutral)
                .build(p),
        );
    }
    if is_self {
        badges = badges.child(
            StatusPill::new("current account")
                .key(format!("u-pill-self-{}", u.id))
                .tone(Tone::Warning)
                .build(p),
        );
    }
    if u.is_disabled {
        badges = badges.child(
            StatusPill::new("disabled")
                .key(format!("u-pill-disabled-{}", u.id))
                .tone(Tone::Danger)
                .build(p),
        );
    }

    let resetting = s.admin_forms.reset_user_id.as_deref() == Some(&u.id);
    let (uid_reset, uid_tc) = (u.id.clone(), u.id.clone());
    let next_tc = !u.enable_video_transcoding;
    let mut controls = row()
        .gap(GUT)
        .center_y()
        .flex_wrap()
        .child(
            Button::new("Reset password")
                .key(format!("u-pw-{}", u.id))
                .disabled(resetting)
                .on_press(move |app: &mut App| {
                    app.admin_forms.reset_password = TextEdit::new("").secure();
                    app.admin_forms.reset_error = None;
                    app.admin_forms.reset_user_id = Some(uid_reset.clone());
                })
                .build(p),
        )
        .child(
            Button::new(if u.enable_video_transcoding {
                "Block transcode"
            } else {
                "Allow transcode"
            })
            .key(format!("u-tc-{}", u.id))
            .on_press(move |app: &mut App| {
                app.send(DaemonReq::AdminUserPolicy {
                    user_id: uid_tc.clone(),
                    is_admin: None,
                    is_disabled: None,
                    enable_video_transcoding: Some(next_tc),
                });
            })
            .build(p),
        );
    if !is_self {
        let (uid_admin, uid_del, uid_state) = (u.id.clone(), u.id.clone(), u.id.clone());
        let next_admin = !u.is_admin;
        controls = controls
            .child(
                Button::new(if u.is_admin {
                    "Revoke admin"
                } else {
                    "Make admin"
                })
                .key(format!("u-adm-{}", u.id))
                .disabled(last_admin)
                .on_press(move |app: &mut App| {
                    app.send(DaemonReq::AdminUserPolicy {
                        user_id: uid_admin.clone(),
                        is_admin: Some(next_admin),
                        is_disabled: None,
                        enable_video_transcoding: None,
                    });
                })
                .build(p),
            )
            .child(set_apart(
                ConfirmButton::new(
                    format!("u-del-{}", u.id),
                    "Delete",
                    confirm_state(&s.admin_forms.delete_user_confirm, &u.id),
                    move |app: &mut App| {
                        app.admin_forms
                            .delete_user_confirm
                            .entry(uid_state.clone())
                            .or_default()
                    },
                )
                .confirm_label("Confirm delete?")
                .danger_at_rest(true)
                .disabled(last_admin)
                .on_confirm(move |app: &mut App, _| {
                    app.send(DaemonReq::AdminUserDelete(uid_del.clone()));
                })
                .build(p),
                p,
            ));
    }

    let mut desc = format!(
        "{} · {}",
        if u.enable_video_transcoding {
            "transcode allowed"
        } else {
            "transcode blocked"
        },
        if u.enable_remote_access {
            "remote access"
        } else {
            "local only"
        }
    );
    if is_self {
        desc.push_str(
            " · Runefin signs in as this account, so it cannot be demoted or deleted here",
        );
    } else if last_admin {
        desc.push_str(" · last admin, so it cannot be demoted or deleted");
    }
    let line = col().key(format!("user-{}", u.id)).w_full().child(
        SettingsRow::new(format!("user-row-{}", u.id), u.name.clone())
            .tag(badges)
            .description(desc)
            .control(controls)
            .build(p),
    );
    if resetting {
        line.child(reset_form(s, u, p))
    } else {
        line
    }
}

fn close_reset(app: &mut App) {
    app.admin_forms.reset_user_id = None;
    app.admin_forms.reset_password = TextEdit::new("").secure();
    app.admin_forms.reset_error = None;
}

fn submit_reset(app: &mut App) {
    // Spaces inside or around a password are part of it. Only an all-blank one is refused.
    if app.admin_forms.reset_password.text.trim().is_empty() {
        app.admin_forms.reset_error = Some("Enter a new password.".into());
        return;
    }
    let Some(user_id) = app.admin_forms.reset_user_id.clone() else {
        return;
    };
    let mut draft = std::mem::take(&mut app.admin_forms.reset_password);
    let password = std::mem::take(&mut draft.text);
    close_reset(app);
    app.send(DaemonReq::AdminUserPasswordReset { user_id, password });
}

fn reset_form(s: &App, u: &JellyfinUser, p: Paint) -> El {
    let field = format!("u-pw-field-{}", u.id);
    let input = format!("{field}-input");
    let trigger = format!("u-pw-{}", u.id);
    let owner = u.id.clone();
    col()
        .key(format!("u-pw-form-{}", u.id))
        .w_full()
        .px(p.m.row_px)
        .pb(14.)
        .gap(10.)
        .on_mount(move |_: &mut App, tx| tx.focus(input.clone(), false))
        // Another row may already have opened its own form.
        .on_unmount(move |app: &mut App, _| {
            if app.admin_forms.reset_user_id.as_ref() == Some(&owner) {
                close_reset(app);
            }
        })
        .on_escape(move |app: &mut App, tx| {
            close_reset(app);
            tx.focus(trigger.clone(), true);
        })
        .child(
            TextField::new(field, &s.admin_forms.reset_password, |app: &mut App| {
                app.admin_forms.reset_error = None;
                &mut app.admin_forms.reset_password
            })
            .label(format!("New password for {}", u.name))
            .error(s.admin_forms.reset_error.as_deref())
            .on_submit(|app, _| submit_reset(app))
            .build(p),
        )
        .child(
            row()
                .w_full()
                .gap(GUT)
                .center_y()
                .child(
                    text("They may need to sign in again on other devices.")
                        .font(p.description())
                        .color(p.muted())
                        .grow(1.)
                        .min_w(0.)
                        .wrap(),
                )
                .child(
                    Button::new("Cancel")
                        .key("u-pw-cancel")
                        .on_press(close_reset)
                        .build(p),
                )
                .child(
                    Button::new("Set password")
                        .key("u-pw-submit")
                        .tone(ButtonTone::Primary)
                        .on_press(submit_reset)
                        .build(p),
                ),
        )
}

fn tasks_tab(ov: &AdminOverview, p: Paint) -> El {
    let mut groups = std::collections::BTreeMap::new();
    for t in &ov.tasks {
        groups
            .entry(t.category.as_str())
            .or_insert_with(Vec::new)
            .push(t);
    }
    let mut body = col().w_full().px(28.).py(20.).gap(18.);
    for (category, tasks) in groups {
        let title = if category.is_empty() {
            "Other"
        } else {
            category
        };
        let mut rows = Vec::new();
        for t in tasks {
            let tid = t.id.clone();
            let is_running = t.state.eq_ignore_ascii_case("Running");
            let stopping = t.state.eq_ignore_ascii_case("Cancelling");
            let btn = if is_running || stopping {
                Button::new("Stop")
                    .key(format!("task-stop-{}", t.id))
                    .size(ButtonSize::Small)
                    .tone(ButtonTone::Danger)
                    .disabled(stopping)
                    .on_press(move |app: &mut App| app.send(DaemonReq::AdminTaskStop(tid.clone())))
                    .build(p)
            } else {
                Button::new("Run")
                    .key(format!("task-run-{}", t.id))
                    .size(ButtonSize::Small)
                    .on_press(move |app: &mut App| app.send(DaemonReq::AdminTaskRun(tid.clone())))
                    .build(p)
            };
            let mut task = SettingsRow::new(format!("task-{}", t.id), t.name.clone())
                .description(t.description.clone())
                .control(btn);
            let pct = t
                .current_progress_percentage
                .filter(|n| n.is_finite())
                .map(|n| n.clamp(0., 100.));
            if stopping {
                task = task.tag(
                    StatusPill::new("stopping")
                        .key(format!("task-pill-{}", t.id))
                        .tone(Tone::Warning)
                        .build(p),
                );
            } else if is_running {
                task = task.tag(
                    StatusPill::new(
                        pct.map_or_else(|| "starting".into(), |n| format!("running · {n:.0}%")),
                    )
                    .key(format!("task-pill-{}", t.id))
                    .tone(Tone::Accent)
                    .build(p),
                );
            } else if let Some(last) = &t.last_execution_status {
                task = task.tag(
                    StatusPill::new(format!("last: {last}"))
                        .key(format!("task-pill-{}", t.id))
                        .tone(if last.eq_ignore_ascii_case("Failed") {
                            Tone::Danger
                        } else {
                            Tone::Muted
                        })
                        .build(p),
                );
            }
            let mut line = col().w_full().child(task.build(p));
            if is_running && let Some(n) = pct {
                line = line.child(meter(p, n / 100.));
            }
            rows.push(line);
        }
        body = body.child(section(
            format!("admin-tasks-{category}"),
            title,
            None,
            rows,
            p,
        ));
    }
    body
}

fn keys_plugins_tab(s: &App, ov: &AdminOverview, p: Paint) -> El {
    let create = primary_cta("admin-new-key", "+ Create API key", None, p)
        .h(30.)
        .on_press(|app: &mut App| {
            app.admin_forms.new_key_app = TextEdit::new("");
            app.admin_forms.new_key_error = None;
            app.dialog = Some(Dialog::CreateApiKey);
        });
    let mut key_rows = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for k in &ov.api_keys {
        // Rows are told apart by name and date, never by any part of the key itself.
        let base = format!("{}@{}", k.app_name, k.date_created);
        let nth = seen.entry(base.clone()).or_default();
        let id = format!("{base}#{nth}");
        *nth += 1;

        let id_state = id.clone();
        let (tok_copy, tok_revoke) = (k.access_token.clone(), k.access_token.clone());
        let copyable = !k.access_token.is_empty() && !k.access_token.contains('•');
        // runefind sends masked keys, which are no use on a clipboard.
        let secret = if copyable {
            Button::new("Copy")
                .key(format!("key-copy-{id}"))
                .help("Copy the full key")
                .on_press_tx(move |app: &mut App, tx| {
                    app.copy_pending = Some(tok_copy.clone());
                    tx.wake_after(std::time::Duration::ZERO);
                })
                .build(p)
        } else {
            row()
                .key(format!("key-mask-{id}"))
                .h(24.)
                .px(8.)
                .radius(p.m.radii.sm)
                .center_y()
                .fill(p.spec.ink.alpha(0.06))
                .child(
                    text(mask_key(&k.access_token))
                        .font(mono(11.5, 500., 16.))
                        .color(p.muted()),
                )
        };
        let created: String = k.date_created.chars().take(10).collect();
        key_rows.push(
            SettingsRow::new(format!("key-{id}"), k.app_name.clone())
                .description(if copyable {
                    format!("{} · created {created}", mask_key(&k.access_token))
                } else {
                    format!("created {created}")
                })
                .control(secret)
                .control(set_apart(
                    ConfirmButton::new(
                        format!("key-rev-{id}"),
                        "Revoke",
                        confirm_state(&s.admin_forms.revoke_key_confirm, &id),
                        move |app: &mut App| {
                            app.admin_forms
                                .revoke_key_confirm
                                .entry(id_state.clone())
                                .or_default()
                        },
                    )
                    .confirm_label("Confirm revoke?")
                    .danger_at_rest(true)
                    .on_confirm(move |app: &mut App, _| {
                        app.send(DaemonReq::AdminApiKeyRevoke(tok_revoke.clone()));
                    })
                    .build(p),
                    p,
                ))
                .build(p),
        );
    }
    let mut key_sec = section("admin-keys-sec", "API keys", Some(create), key_rows, p);
    if ov.api_keys.iter().any(|k| k.access_token.contains('•')) {
        key_sec = key_sec.child(
            text("Full keys stay on the server. Copy them from Jellyfin's own dashboard.")
                .font(p.meta())
                .color(p.muted())
                .wrap(),
        );
    }

    let mut plugins = Vec::new();
    for pl in &ov.plugins {
        let tone = if pl.status.eq_ignore_ascii_case("Active") {
            Tone::Success
        } else {
            Tone::Warning
        };
        plugins.push(
            SettingsRow::new(
                format!("pl-{}", pl.id),
                format!("{}  v{}", pl.name, pl.version),
            )
            .description(pl.description.clone())
            .control(
                StatusPill::new(pl.status.clone())
                    .key(format!("pl-pill-{}", pl.id))
                    .tone(tone)
                    .build(p),
            )
            .build(p),
        );
    }

    col()
        .w_full()
        .px(28.0)
        .py(20.0)
        .gap(20.0)
        .child(key_sec)
        .child(section(
            "admin-plugins-sec",
            "Installed plugins",
            None,
            plugins,
            p,
        ))
}

/// `••••` and the last four characters. A short key shows none of itself.
fn mask_key(token: &str) -> String {
    let shown = token.trim_start_matches('•');
    let len = shown.chars().count();
    let tail: String = if shown.len() < token.len() || len >= 12 {
        shown.chars().skip(len.saturating_sub(4)).collect()
    } else {
        String::new()
    };
    format!("••••{tail}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Error,
    Warning,
    Other,
}

/// The level of a line that opens an entry: `[time] [LVL] …`. Tags inside a message do not count.
fn header_level(line: &str) -> Option<Level> {
    let (_, rest) = line.strip_prefix('[')?.split_once(']')?;
    let (tag, _) = rest.trim_start().strip_prefix('[')?.split_once(']')?;
    match tag.trim().to_ascii_uppercase().as_str() {
        "ERR" | "ERROR" | "FTL" | "FATAL" => Some(Level::Error),
        "WRN" | "WARN" | "WARNING" => Some(Level::Warning),
        "INF" | "INFO" | "DBG" | "DEBUG" | "VRB" => Some(Level::Other),
        _ => None,
    }
}

/// Every line with its entry's level, so a stack trace stays with the error that raised it, and
/// whether the line opens the entry.
fn log_lines(content: &str) -> Vec<(Level, bool, &str)> {
    let mut level = Level::Other;
    content
        .lines()
        .map(|line| {
            let header = header_level(line);
            level = header.unwrap_or(level);
            (level, header.is_some(), line)
        })
        .collect()
}

/// Where a log came from, by Jellyfin's file naming, and its place in the picker.
fn log_kind(name: &str) -> (u8, &'static str) {
    if name.starts_with("log_") {
        (4, "Server")
    } else if name.starts_with("FFmpeg.Transcode") {
        (3, "FFmpeg Transcode")
    } else if name.starts_with("FFmpeg.Remux") {
        (2, "FFmpeg Remux")
    } else if name.starts_with("FFmpeg.DirectStream") {
        (1, "DirectStream")
    } else {
        (0, "Other")
    }
}

/// Grouped by source, the server's own files first, and newest first within each.
fn newest_logs(logs: &[ServerLogFile]) -> Vec<&ServerLogFile> {
    let mut logs: Vec<_> = logs.iter().collect();
    logs.sort_by_cached_key(|l| {
        let at = chrono::DateTime::parse_from_rfc3339(&l.date_modified)
            .map_or(i64::MIN, |t| t.timestamp_millis());
        std::cmp::Reverse((log_kind(&l.name).0, at))
    });
    logs
}

/// The filename's wall clock has no offset. Use Jellyfin's timestamp for UTC.
fn log_label(log: &ServerLogFile) -> String {
    let (_, kind) = log_kind(&log.name);
    let name = if kind == "Other" { &log.name } else { kind };
    let Ok(at) = chrono::DateTime::parse_from_rfc3339(&log.date_modified)
        .or_else(|_| chrono::DateTime::parse_from_rfc3339(&log.date_created))
    else {
        return log.name.clone();
    };
    let when = at
        .with_timezone(&chrono::Utc)
        .format("%Y-%m-%d %H:%M:%S UTC")
        .to_string();
    format!("{name} · {when}")
}

fn log_size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{} KB", bytes / 1024),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

/// `ERR 3`, or `ERR —` until the file has been read.
fn count_label(tag: &str, count: Option<usize>) -> String {
    count.map_or_else(|| format!("{tag} —"), |n| format!("{tag} {n}"))
}

const LOG_ROW_H: f32 = 23.;

fn log_row(log: &ServerLogFile, selected: bool, p: Paint) -> El {
    let label = log_label(log);
    let size = log_size(log.size);
    let name = log.name.clone();
    let cell = |copy: String| {
        text(copy)
            .font(mono(11.5, 400., 16.))
            .color(p.muted())
            .nowrap()
    };
    let mut line = row()
        .key(format!("log-file-{}", log.name))
        .w_full()
        .h(LOG_ROW_H)
        .min_h(LOG_ROW_H)
        .scroll_snap_align(ScrollSnapAlign::Start)
        .px(12.)
        .gap(12.)
        .center_y()
        .role("button")
        .label(format!("{label}, {size}, {}", log.name))
        .help(log.name.clone())
        .cursor(Cursor::Pointer)
        .hover_fill(p.spec.ink.alpha(0.06))
        .focusable(true)
        .focus_ring(2., -2., p.spec.accent)
        .on_press(move |app: &mut App| read_log(app, name.clone()));
    if selected {
        line = line
            .description("Selected")
            .fill(p.accent_fill().alpha(0.14));
    }
    line.child(
        text(label)
            .font(sans(12.5, if selected { 600. } else { 500. }, 16.))
            .color(if selected { p.accent() } else { p.text() })
            .grow(1.)
            .shrink()
            .min_w(0.)
            .truncate(),
    )
    .child(row().w(60.).justify_end().child(cell(size)))
}

fn read_log(app: &mut App, name: String) {
    app.admin_forms.log_requested = Some(name.clone());
    app.send(DaemonReq::AdminLogRead(name));
}

fn logs_tab(s: &App, ov: &AdminOverview, p: Paint) -> El {
    let f = &s.admin_forms;
    let logs = newest_logs(&ov.logs);
    let page = col().w_full().px(28.0).pt(16.0).pb(16.0).gap(12.0);
    let Some(newest) = logs.first().map(|l| l.name.clone()) else {
        return page.child(
            text("The server listed no log files.")
                .font(p.description())
                .color(p.muted()),
        );
    };

    let shown = f.log_requested.as_ref().or(f.selected_log.as_ref());
    let loading = shown != f.selected_log.as_ref() || shown.is_none();
    let rows = logs.len().min(if s.win_h < 620. { 3 } else { 5 });
    let mut files = col()
        .key("log-picker")
        .w_full()
        .h(rows as f32 * LOG_ROW_H)
        .scroll(ScrollSpec::default())
        .scroll_snap_type(ScrollSnapType::y_mandatory())
        .scroll_edge_fade(4.);
    for log in &logs {
        files = files.child(log_row(log, shown == Some(&log.name), p));
    }
    let picker = surface::apply(
        col()
            .key("log-files")
            .w_full()
            .fill(p.spec.bg_card)
            .border(p.hair.max(1.0), p.spec.border)
            .child(files),
        p,
        SurfaceLevel::Card,
        p.m.radii.md,
    );

    let entries = if loading {
        Vec::new()
    } else {
        log_lines(&f.log_content)
    };
    let count = |level| (!loading).then(|| entries.iter().filter(|e| e.1 && e.0 == level).count());
    let mut filters = row().gap(GUT).center_y();
    for (id, label) in [
        (0u8, "All".to_owned()),
        (1, count_label("ERR", count(Level::Error))),
        (2, count_label("WRN", count(Level::Warning))),
    ] {
        filters = filters.child(
            Button::new(label)
                .key(format!("log-filter-{id}"))
                .size(ButtonSize::Small)
                .tone(if f.log_filter == id {
                    ButtonTone::Primary
                } else {
                    ButtonTone::Neutral
                })
                .on_press(move |app: &mut App| app.admin_forms.log_filter = id)
                .build(p),
        );
    }

    let mut lines = col().w_full().gap(3.);
    let mut empty = true;
    for (level, _, line) in &entries {
        let wanted = match f.log_filter {
            1 => *level == Level::Error,
            2 => *level == Level::Warning,
            _ => true,
        };
        if !wanted {
            continue;
        }
        empty = false;
        lines = lines.child(
            text((*line).to_owned())
                .w_full()
                .font(mono(12., 400., 19.))
                .color(match level {
                    Level::Error => p.danger(),
                    Level::Warning => p.tone_mark(Tone::Warning),
                    Level::Other => p.text(),
                })
                .wrap()
                .wrap_anywhere(),
        );
    }
    if empty {
        let note = if loading {
            "Reading…".to_owned()
        } else if entries.is_empty() {
            "This log is empty.".to_owned()
        } else {
            "No matching entries in the last 180 lines.".to_owned()
        };
        lines = lines.child(text(note).font(p.description()).color(p.muted()));
    }
    let log_box = surface::apply(
        col()
            // A new file or filter opens at its latest line.
            .key(format!(
                "log-view-{}-{}",
                f.log_filter,
                shown.unwrap_or(&newest)
            ))
            .w_full()
            .padding(16.0)
            .fill(p.spec.bg_card)
            .border(p.hair.max(1.0), p.spec.border)
            .grow(1.)
            .min_h(0.)
            .scroll(ScrollSpec::stick_bottom())
            .child(lines),
        p,
        SurfaceLevel::Card,
        p.m.radii.md,
    );

    let viewer_head = row()
        .key("log-head")
        .w_full()
        .gap(16.)
        .center_y()
        .child(
            text(shown.unwrap_or(&newest).clone())
                .key("log-name")
                .role("heading")
                .level(2)
                .font(mono(12.5, 600., 18.))
                .color(p.text())
                .grow(1.)
                .shrink()
                .min_w(0.)
                .wrap()
                .wrap_anywhere(),
        )
        .child(filters);

    page.key("admin-logs")
        .h_full()
        .min_h(0.)
        .on_mount(move |app: &mut App, _: &mut Tx| {
            read_log(app, newest.clone());
        })
        .child(picker)
        .child(viewer_head)
        .child(log_box)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overview() -> AdminOverview {
        AdminOverview {
            server: Default::default(),
            sessions: vec![],
            transcoding_count: 0,
            libraries: vec![],
            users: vec![],
            tasks: vec![],
            plugins: vec![],
            api_keys: vec![],
            logs: vec![],
        }
    }

    #[test]
    fn new_user_escape_restores_the_actual_opener() {
        let mut app = App::new();
        app.route = Route::Admin(AdminTab::Users);
        app.admin = Some(overview());
        let mut rt = rune::Runtime::new(app, crate::view, (900., 700.), rune::Env::new(true, 1.));
        rt.update(|_, _| {});
        rt.frame(1. / 60.);
        rt.click("admin-new-user");
        rt.frame(1. / 60.);
        assert_eq!(rt.state.dialog, Some(Dialog::CreateUser));
        rt.key(rune::KeyEvent {
            key: rune::Key::Escape,
            mods: Default::default(),
        });
        rt.frame(1. / 60.);
        assert!(rt.state.dialog.is_none());
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.focused && e.key.as_deref() == Some("admin-new-user"))
        );
    }

    #[test]
    fn log_viewer_stays_above_fold_with_47_files() {
        for size in [(900., 700.), (1440., 900.)] {
            let mut app = App::new();
            app.route = Route::Admin(AdminTab::Logs);
            let mut ov = overview();
            for index in 0..47 {
                ov.logs.push(ServerLogFile {
                    name: format!(
                        "FFmpeg.Transcode-2026-12-24_{}.log",
                        "1234567890".repeat(6) + &index.to_string()
                    ),
                    date_created: String::new(),
                    date_modified: "2026-12-24T18:00:00Z".into(),
                    size: 320_000,
                });
            }
            app.admin = Some(ov);
            let mut rt = rune::Runtime::new(app, crate::view, size, rune::Env::new(true, 1.));
            rt.update(|_, _| {});
            for _ in 0..4 {
                rt.frame(1. / 60.);
            }
            let all = rt.elements();
            let rect = |prefix: &str| {
                all.iter()
                    .find(|e| e.key.as_deref().is_some_and(|key| key.starts_with(prefix)))
                    .unwrap_or_else(|| panic!("missing {prefix}"))
                    .rect
            };
            assert!(rect("log-files")[3] <= 120.);
            let [_, start, _, height] = rect("log-picker");
            assert_eq!(height, 5. * LOG_ROW_H);
            let rows = all
                .iter()
                .filter(|e| {
                    e.key
                        .as_deref()
                        .is_some_and(|key| key.starts_with("log-file-"))
                })
                .filter(|e| e.rect[1] >= start && e.rect[1] + e.rect[3] <= start + height);
            assert_eq!(rows.count(), 5);
            let [_, y, _, h] = rect("log-view-");
            assert!(
                y < 350. && h > size.1 - 410. && y + h <= size.1,
                "{size:?}: {y}, {h}"
            );
            for key in ["log-name", "log-filter-2", "log-file-"] {
                let [x, _, w, _] = rect(key);
                assert!(x + w <= size.0 - 8., "{key}: {x}, {w}");
            }
        }
    }

    fn stream(method: &str, reasons: &[&str]) -> RemoteSession {
        RemoteSession {
            now_playing_id: Some("m".into()),
            play_method: method.into(),
            is_transcoding: true,
            transcode_reasons: reasons.iter().map(|r| r.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn only_proven_video_encodes_count_as_video() {
        let of = |method, reasons: &[&str]| work(&stream(method, reasons));
        let video = "VideoCodecNotSupported";
        let audio = "AudioCodecNotSupported";
        assert_eq!(of("Transcode", &[audio, video]), Work::Video);
        assert_eq!(of("Transcode", &[audio]), Work::Audio);
        assert_eq!(of("Transcode", &["ContainerNotSupported"]), Work::Remux);
        assert_eq!(of("DirectStream", &[audio]), Work::Audio);
        assert_eq!(of("DirectStream", &[]), Work::Remux);
        assert_eq!(of("Transcode", &[]), Work::Unknown);
        assert_eq!(
            of("Transcode", &["SubtitleCodecNotSupported"]),
            Work::Unknown
        );
        assert_eq!(work(&RemoteSession::default()), Work::Idle);
        assert_eq!(
            of("Transcode", &["ContainerBitrateExceedsLimit"]),
            Work::Unknown
        );
        assert_eq!(humanize(video), "video codec not supported");
    }

    #[test]
    fn unproven_transcodes_show_the_reported_reason() {
        let subs = stream("Transcode", &["SubtitleCodecNotSupported"]);
        let silent = stream("Transcode", &[]);
        assert_eq!(
            reported_reasons(&[&subs, &silent, &subs]),
            "subtitle codec not supported"
        );
        assert_eq!(reported_reasons(&[&silent]), "no reason reported");
    }

    #[test]
    fn unread_logs_have_unknown_counts() {
        assert_eq!(count_label("ERR", None), "ERR —");
        assert_eq!(count_label("ERR", Some(0)), "ERR 0");
    }

    #[test]
    fn log_rows_are_concise() {
        let name = "FFmpeg.Transcode-2026-12-24_18-00-00_abc_def.log";
        assert_eq!(log_kind(name).1, "FFmpeg Transcode");
        assert_eq!(
            log_label(&ServerLogFile {
                name: name.into(),
                date_created: String::new(),
                date_modified: "2026-12-24T18:00:00-05:00".into(),
                size: 0,
            }),
            "FFmpeg Transcode · 2026-12-24 23:00:00 UTC"
        );
        assert_eq!(log_kind("log_20261224.log").1, "Server");
        assert_eq!(log_size(900), "900 B");
        assert_eq!(log_size(2048), "2 KB");
        assert_eq!(log_size(3 * 1_048_576 / 2), "1.5 MB");
    }

    #[test]
    fn stack_traces_keep_their_level_and_messages_cannot_set_it() {
        let log = "orphan\n[12:00:00] [ERR] [7] boom\n   at Foo()\n[12:00:01] [INF] saw [ERR] text";
        let got: Vec<_> = log_lines(log).iter().map(|l| (l.0, l.1)).collect();
        assert_eq!(
            got,
            [
                (Level::Other, false),
                (Level::Error, true),
                (Level::Error, false),
                (Level::Other, true),
            ]
        );
    }

    #[test]
    fn newest_server_log_beats_newer_ffmpeg_logs() {
        let log = |name: &str, at: &str| ServerLogFile {
            name: name.into(),
            date_created: String::new(),
            date_modified: at.into(),
            size: 0,
        };
        let logs = [
            log("FFmpeg.Transcode.log", "2026-12-24T18:00:00Z"),
            log("log_20261223.log", "2026-12-23T23:59:00Z"),
            log("log_20261224.log", "2026-12-24T15:22:00.123Z"),
        ];
        assert_eq!(newest_logs(&logs)[0].name, "log_20261224.log");
    }

    #[test]
    fn keys_show_at_most_four_characters() {
        assert_eq!(mask_key("••••••••cdef"), "••••cdef");
        assert_eq!(mask_key("••••••••"), "••••");
        assert_eq!(mask_key("0123456789abcdef"), "••••cdef");
        assert_eq!(mask_key("short"), "••••");
    }

    #[test]
    fn password_reset_refuses_blank_and_clears_the_draft() {
        let mut app = App::new();
        app.admin_forms.reset_user_id = Some("u".into());
        app.admin_forms.reset_password = TextEdit::new("  ").secure();
        submit_reset(&mut app);
        assert!(app.admin_forms.reset_error.is_some());
        assert!(app.admin_forms.reset_user_id.is_some());
        app.admin_forms.reset_password = TextEdit::new(" pw ").secure();
        submit_reset(&mut app);
        assert!(app.admin_forms.reset_password.text.is_empty());
        assert!(app.admin_forms.reset_user_id.is_none());
    }
}
