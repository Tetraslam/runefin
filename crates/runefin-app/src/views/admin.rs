use rune::{El, ScrollSpec, TextEdit, col, el, row, spacer, text};
use rune_ui::{
    Button, ButtonSize, ButtonTone, Callout, ConfirmButton, EmptyState, FactRow, ListRow, Paint,
    SettingsRow, SettingsSection, StatusPill, SurfaceLevel, TabBar, TabItem, Tone, icons, surface,
};

use runefin_core::models::{AdminOverview, format_duration};

use crate::client::DaemonReq;
use crate::state::{AdminTab, App, Dialog, Route};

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
                .child(text("admin · tetrapod").font(p.headline()).color(p.text()))
                .child(
                    s.admin
                        .as_ref()
                        .map(|a| {
                            StatusPill::new(format!("Jellyfin {}", a.server.version))
                                .tone(Tone::Neutral)
                                .build(p)
                        })
                        .unwrap_or_else(|| el().w(0.0)),
                )
                .child(spacer())
                .child(
                    Button::new("Scan all libraries")
                        .key("admin-scan")
                        .tone(ButtonTone::Primary)
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App| app.send(DaemonReq::AdminScan))
                        .build(p),
                )
                .child(
                    Button::new("Refresh")
                        .key("admin-refresh")
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App| app.send(DaemonReq::FetchAdminOverview))
                        .build(p),
                ),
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
            AdminTab::DailyOps => daily_ops(ov, p),
            AdminTab::Users => users_tab(s, ov, p),
            AdminTab::Tasks => tasks_tab(ov, p),
            AdminTab::KeysPlugins => keys_plugins_tab(s, ov, p),
            AdminTab::Logs => logs_tab(s, ov, p),
        },
    };

    col().w_full().h_full().child(header).child(
        col()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(content),
    )
}

fn daily_ops(ov: &AdminOverview, p: Paint) -> El {
    let mut c = col().w_full().px(28.0).py(20.0).gap(20.0);

    if ov.transcoding_count > 0 {
        c = c.child(
            Callout::danger(
                "transcode-alert",
                format!(
                    "{} active session(s) transcoding on Graviton (CPU-only)",
                    ov.transcoding_count
                ),
            )
            .description("tetrapod has no hardware transcoder. Ask the viewer to enable Direct Play or switch to a native client.")
            .build(p),
        );
    }

    let mut sess_section = col()
        .w_full()
        .gap(8.0)
        .child(p.section_label("active sessions & direct-play telemetry"));
    if ov.sessions.is_empty() {
        sess_section = sess_section.child(
            text("no active Jellyfin sessions right now.")
                .font(p.description())
                .color(p.muted()),
        );
    } else {
        for sess in &ov.sessions {
            let title = format!(
                "{} · {} ({})",
                sess.user_name, sess.device_name, sess.client
            );
            let playing = match &sess.now_playing_name {
                Some(n) => format!(
                    "{}{}  ({} / {})",
                    sess.now_playing_series
                        .as_deref()
                        .map(|sn| format!("{sn} — "))
                        .unwrap_or_default(),
                    n,
                    format_duration(sess.position_secs),
                    format_duration(sess.runtime_secs)
                ),
                None => "idle".into(),
            };
            let (tag_label, tag_tone) = if sess.is_transcoding {
                (
                    format!(
                        "TRANSCODE ({})",
                        sess.transcode_reasons
                            .first()
                            .map(String::as_str)
                            .unwrap_or("cpu")
                    ),
                    Tone::Danger,
                )
            } else if sess.now_playing_name.is_some() {
                ("direct play".into(), Tone::Success)
            } else {
                ("idle".into(), Tone::Muted)
            };
            sess_section = sess_section.child(
                ListRow::new(format!("sess-{}", sess.id), title)
                    .secondary(playing)
                    .tag(tag_label, tag_tone)
                    .build(p),
            );
        }
    }
    c = c.child(sess_section);

    let mut server_sec = SettingsSection::new("admin-server", "Server")
        .row(FactRow::new("name", "Server name", &ov.server.server_name).build(p))
        .row(FactRow::new("ver", "Jellyfin version", &ov.server.version).build(p))
        .row(FactRow::new("addr", "Local address", &ov.server.local_address).build(p));

    for lib in &ov.libraries {
        server_sec = server_sec.row(
            FactRow::new(
                format!("vf-{}", lib.item_id),
                format!("Library · {}", lib.name),
                lib.locations.join(", "),
            )
            .build(p),
        );
    }

    c.child(server_sec.build(p))
}

fn users_tab(s: &App, ov: &AdminOverview, p: Paint) -> El {
    let c = col().w_full().px(28.0).py(20.0).gap(16.0).child(
        row()
            .w_full()
            .center_y()
            .child(p.section_label("users & playback policies"))
            .child(spacer())
            .child(
                Button::new("+ New user")
                    .key("admin-new-user")
                    .tone(ButtonTone::Primary)
                    .size(ButtonSize::Small)
                    .on_press(|app: &mut App| {
                        app.admin_forms.new_user_name = TextEdit::new("");
                        app.admin_forms.new_user_password = TextEdit::new("");
                        app.admin_forms.new_user_error = None;
                        app.dialog = Some(Dialog::CreateUser);
                    })
                    .build(p),
            ),
    );

    let mut sec = SettingsSection::new("admin-users-sec", "Accounts");
    for u in &ov.users {
        let uid_admin = u.id.clone();
        let next_admin = !u.is_admin;
        let uid_tc = u.id.clone();
        let next_tc = !u.enable_video_transcoding;
        let uid_del = u.id.clone();
        let uid_del_state = u.id.clone();
        let confirm_st = s
            .admin_forms
            .delete_user_confirm
            .get(&u.id)
            .copied()
            .unwrap_or_default();

        let desc = format!(
            "admin: {} · video transcoding: {} · remote: {}",
            if u.is_admin { "yes" } else { "no" },
            if u.enable_video_transcoding {
                "allowed"
            } else {
                "blocked"
            },
            if u.enable_remote_access { "yes" } else { "no" }
        );

        let is_self = u.name.eq_ignore_ascii_case(&s.config.jellyfin_user);
        let mut controls = row().gap(8.0).center_y().child(
            Button::new(if u.enable_video_transcoding {
                "Block transcode"
            } else {
                "Allow transcode"
            })
            .key(format!("u-tc-{}", u.id))
            .size(ButtonSize::Small)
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
        if is_self {
            controls = controls.child(
                StatusPill::new("current account")
                    .tone(Tone::Accent)
                    .build(p),
            );
        } else {
            controls = controls
                .child(
                    Button::new(if u.is_admin {
                        "Revoke admin"
                    } else {
                        "Make admin"
                    })
                    .key(format!("u-adm-{}", u.id))
                    .size(ButtonSize::Small)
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
                .child(
                    ConfirmButton::new(
                        format!("u-del-{}", u.id),
                        "Delete",
                        confirm_st,
                        move |app: &mut App| {
                            app.admin_forms
                                .delete_user_confirm
                                .entry(uid_del_state.clone())
                                .or_default()
                        },
                    )
                    .confirm_label("Confirm delete?")
                    .on_confirm(move |app: &mut App, _| {
                        app.send(DaemonReq::AdminUserDelete(uid_del.clone()));
                    })
                    .build(p),
                );
        }

        sec = sec.row(
            SettingsRow::new(format!("user-row-{}", u.id), u.name.clone())
                .description(desc)
                .control(controls)
                .build(p),
        );
    }

    c.child(sec.build(p))
}

fn tasks_tab(ov: &AdminOverview, p: Paint) -> El {
    let mut sec = SettingsSection::new("admin-tasks-sec", "Scheduled tasks");
    for t in &ov.tasks {
        let tid = t.id.clone();
        let is_running = t.state.eq_ignore_ascii_case("Running");
        let desc = match (t.current_progress_percentage, &t.last_execution_status) {
            (Some(pct), _) if is_running => format!("{} · running ({pct:.0}%)", t.category),
            (_, Some(st)) => format!("{} · last: {st} — {}", t.category, t.description),
            _ => format!("{} — {}", t.category, t.description),
        };
        let btn = if is_running {
            Button::new("Stop")
                .key(format!("task-stop-{}", t.id))
                .size(ButtonSize::Small)
                .tone(ButtonTone::Danger)
                .on_press(move |app: &mut App| app.send(DaemonReq::AdminTaskStop(tid.clone())))
                .build(p)
        } else {
            Button::new("Run")
                .key(format!("task-run-{}", t.id))
                .size(ButtonSize::Small)
                .on_press(move |app: &mut App| app.send(DaemonReq::AdminTaskRun(tid.clone())))
                .build(p)
        };
        sec = sec.row(
            SettingsRow::new(format!("task-{}", t.id), t.name.clone())
                .description(desc)
                .control(btn)
                .build(p),
        );
    }
    col().w_full().px(28.0).py(20.0).child(sec.build(p))
}

fn keys_plugins_tab(s: &App, ov: &AdminOverview, p: Paint) -> El {
    let mut key_sec = SettingsSection::new("admin-keys-sec", "API keys");
    for k in &ov.api_keys {
        let tok = k.access_token.clone();
        let tok_state = k.access_token.clone();
        let masked = if tok.len() > 8 {
            format!("{}••••{}", &tok[..4], &tok[tok.len() - 4..])
        } else {
            "••••".into()
        };
        let confirm_st = s
            .admin_forms
            .revoke_key_confirm
            .get(&k.access_token)
            .copied()
            .unwrap_or_default();

        key_sec = key_sec.row(
            SettingsRow::new(format!("key-{}", k.access_token), k.app_name.clone())
                .description(format!(
                    "{masked} · created {}",
                    &k.date_created[..k.date_created.len().min(10)]
                ))
                .control(
                    ConfirmButton::new(
                        format!("key-rev-{}", k.access_token),
                        "Revoke",
                        confirm_st,
                        move |app: &mut App| {
                            app.admin_forms
                                .revoke_key_confirm
                                .entry(tok_state.clone())
                                .or_default()
                        },
                    )
                    .confirm_label("Confirm revoke?")
                    .on_confirm(move |app: &mut App, _| {
                        app.send(DaemonReq::AdminApiKeyRevoke(tok.clone()));
                    })
                    .build(p),
                )
                .build(p),
        );
    }

    let mut plugin_sec = SettingsSection::new("admin-plugins-sec", "Installed plugins");
    for pl in &ov.plugins {
        let tone = if pl.status.eq_ignore_ascii_case("Active") {
            Tone::Success
        } else {
            Tone::Warning
        };
        plugin_sec = plugin_sec.row(
            SettingsRow::new(
                format!("pl-{}", pl.id),
                format!("{}  v{}", pl.name, pl.version),
            )
            .description(pl.description.clone())
            .control(StatusPill::new(pl.status.clone()).tone(tone).build(p))
            .build(p),
        );
    }

    col()
        .w_full()
        .px(28.0)
        .py(20.0)
        .gap(20.0)
        .child(
            row()
                .w_full()
                .center_y()
                .child(p.section_label("api keys"))
                .child(spacer())
                .child(
                    Button::new("+ Create API key")
                        .key("admin-new-key")
                        .tone(ButtonTone::Primary)
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App| {
                            app.admin_forms.new_key_app = TextEdit::new("");
                            app.admin_forms.new_key_error = None;
                            app.dialog = Some(Dialog::CreateApiKey);
                        })
                        .build(p),
                ),
        )
        .child(key_sec.build(p))
        .child(plugin_sec.build(p))
}

fn logs_tab(s: &App, ov: &AdminOverview, p: Paint) -> El {
    let mut files_row = row().gap(8.0).wrap();
    for log in ov.logs.iter().take(10) {
        let name = log.name.clone();
        let selected = s.admin_forms.selected_log.as_deref() == Some(&log.name);
        files_row = files_row.child(
            Button::new(format!("{} ({} KB)", log.name, log.size / 1024))
                .key(format!("log-file-{}", log.name))
                .size(ButtonSize::Small)
                .tone(if selected {
                    ButtonTone::Primary
                } else {
                    ButtonTone::Neutral
                })
                .on_press(move |app: &mut App| {
                    app.send(DaemonReq::AdminLogRead(name.clone()));
                })
                .build(p),
        );
    }

    let log_box = surface::apply(
        col()
            .w_full()
            .padding(16.0)
            .fill(p.spec.bg_card)
            .border(p.hair.max(1.0), p.spec.border)
            .child(
                text(if s.admin_forms.log_content.is_empty() {
                    "select a log file above to tail the latest 180 lines from tetrapod."
                        .to_string()
                } else {
                    s.admin_forms.log_content.clone()
                })
                .font(p.mono())
                .color(p.text())
                .wrap(),
            ),
        p,
        SurfaceLevel::Card,
        p.m.radii.md,
    );

    col()
        .w_full()
        .px(28.0)
        .py(20.0)
        .gap(16.0)
        .child(p.section_label("jellyfin server logs"))
        .child(files_row)
        .child(log_box)
}
