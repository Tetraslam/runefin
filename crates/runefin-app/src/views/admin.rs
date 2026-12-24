use rune::{El, ScrollSpec, TextEdit, col, el, row, spacer, text};
use rune_ui::{
    Button, ButtonSize, ButtonTone, Callout, ConfirmButton, EmptyState, FactRow, Paint,
    SettingsRow, SettingsSection, StatusPill, SurfaceLevel, TabBar, TabItem, Tone, icons, surface,
};

use runefin_core::models::{AdminOverview, format_duration};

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
                .child(
                    primary_cta("admin-scan", "Scan all libraries", None, p)
                        .on_press(|app: &mut App| app.send(DaemonReq::AdminScan)),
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

fn daily_ops(ov: &AdminOverview, p: Paint) -> El {
    let active = ov
        .sessions
        .iter()
        .filter(|s| s.now_playing_id.is_some() || s.now_playing_name.is_some())
        .count();
    let mut metrics = row().w_full().center_y();
    for (i, (label, value, ink)) in [
        (
            "ACTIVE STREAMS",
            active,
            if active > 0 { p.spec.accent } else { p.text() },
        ),
        (
            "TRANSCODING",
            ov.transcoding_count,
            if ov.transcoding_count > 0 {
                p.danger()
            } else {
                p.text()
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
        metrics = metrics.child(
            col()
                .w(0.)
                .grow(1.)
                .px(16.)
                .gap(4.)
                .child(text(label).font(mono(10.5, 500., 14.)).color(p.muted()))
                .child(
                    text(value.to_string())
                        .font(num(22.0, 600.0, 26.0))
                        .color(ink),
                ),
        );
    }
    let mut c = col()
        .w_full()
        .px(28.0)
        .py(20.0)
        .gap(20.0)
        .child(floating_sheet(p).w_full().py(16.).child(metrics));

    if ov.transcoding_count > 0 {
        c = c.child(
            Callout::danger(
                "transcode-alert",
                format!(
                    "Graviton is transcoding on CPU · {} active",
                    ov.transcoding_count
                ),
            )
            .description("tetrapod has no hardware transcoder. Ask the viewer to enable Direct Play or switch to a native client.")
            .build(p),
        );
    }

    let mut sess_section = col()
        .w_full()
        .gap(GUT)
        .child(p.section_label("active sessions & direct-play telemetry"));
    if ov.sessions.is_empty() {
        sess_section = sess_section.child(
            text("No active sessions.")
                .font(serif_i(17., 450., 23.))
                .color(p.muted()),
        );
    } else {
        for sess in &ov.sessions {
            let playing = sess.now_playing_name.is_some() || sess.now_playing_id.is_some();
            let (label, tone) = if sess.is_transcoding {
                ("transcode", Tone::Danger)
            } else if !playing {
                ("idle", Tone::Muted)
            } else if sess.play_method.eq_ignore_ascii_case("DirectStream") {
                ("direct stream", Tone::Success)
            } else {
                ("direct play", Tone::Success)
            };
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
                        .child(StatusPill::new(label).tone(tone).build(p)),
                );
            if playing {
                let title =
                    clean_display_title(sess.now_playing_name.as_deref().unwrap_or("Untitled"));
                let title = match &sess.now_playing_series {
                    Some(series) => format!("{series} · {title}"),
                    None => title,
                };
                let mut clock = format_duration(sess.position_secs);
                if sess.runtime_secs > 0. {
                    clock.push_str(&format!(" / {}", format_duration(sess.runtime_secs)));
                }
                if sess.is_paused {
                    clock.insert_str(0, "paused · ");
                }
                card = card.child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(12.)
                        .child(
                            text(title)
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
            }
            if sess.is_transcoding && !sess.transcode_reasons.is_empty() {
                card = card.child(
                    text(sess.transcode_reasons.join(" · "))
                        .font(p.meta())
                        .color(p.danger())
                        .wrap(),
                );
            }
            sess_section = sess_section.child(card);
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
    let add_user = primary_cta("admin-new-user", "+ New user", None, p)
        .h(30.)
        .on_press(|app: &mut App| {
            app.admin_forms.new_user_name = TextEdit::new("");
            app.admin_forms.new_user_password = TextEdit::new("").secure();
            app.admin_forms.new_user_error = None;
            app.dialog = Some(Dialog::CreateUser);
        });
    let mut sec =
        SettingsSection::new("admin-users-sec", "Accounts & playback policies").accessory(add_user);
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
        let mut badges = row().gap(6.).center_y().child(
            StatusPill::new(if u.is_admin { "admin" } else { "viewer" })
                .tone(Tone::Neutral)
                .build(p),
        );
        if u.is_disabled {
            badges = badges.child(StatusPill::new("disabled").tone(Tone::Danger).build(p));
        }
        let is_self = u.name.eq_ignore_ascii_case(s.config.jellyfin_user.trim());
        let mut controls = row().gap(GUT).center_y().child(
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
            badges = badges.child(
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
                .tag(badges)
                .description(desc)
                .control(controls)
                .build(p),
        );
    }

    col().w_full().px(28.).py(20.).child(sec.build(p))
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
        let mut sec = SettingsSection::new(
            format!("admin-tasks-{category}"),
            if category.is_empty() {
                "Other"
            } else {
                category
            },
        );
        for t in tasks {
            let tid = t.id.clone();
            let is_running = t.state.eq_ignore_ascii_case("Running");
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
            let mut task = SettingsRow::new(format!("task-{}", t.id), t.name.clone())
                .description(t.description.clone())
                .control(btn);
            let pct = t
                .current_progress_percentage
                .filter(|n| n.is_finite())
                .map(|n| n.clamp(0., 100.));
            if is_running {
                task = task.tag(
                    StatusPill::new(
                        pct.map_or_else(|| "running".into(), |n| format!("running · {n:.0}%")),
                    )
                    .tone(Tone::Accent)
                    .build(p),
                );
            } else if let Some(last) = &t.last_execution_status {
                task = task.tag(
                    StatusPill::new(format!("last: {last}"))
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
            sec = sec.row(line);
        }
        body = body.child(sec.build(p));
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
    let mut key_sec = SettingsSection::new("admin-keys-sec", "API keys").accessory(create);
    for (idx, k) in ov.api_keys.iter().enumerate() {
        let tok = k.access_token.clone();
        let tok_state = k.access_token.clone();
        let masked = if tok.is_ascii() && tok.len() > 8 {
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
            SettingsRow::new(format!("key-{idx}"), k.app_name.clone())
                .description(format!(
                    "{masked} · created {}",
                    k.date_created.chars().take(10).collect::<String>()
                ))
                .control(
                    ConfirmButton::new(
                        format!("key-rev-{idx}"),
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
        .child(key_sec.build(p))
        .child(plugin_sec.build(p))
}

fn logs_tab(s: &App, ov: &AdminOverview, p: Paint) -> El {
    let mut files_row = row().w_full().gap(GUT).flex_wrap();
    for log in &ov.logs {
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

    let mut lines = col().w_full().gap(3.);
    if s.admin_forms.log_content.is_empty() {
        lines = lines.child(
            text(if s.admin_forms.selected_log.is_some() {
                "This log is empty."
            } else {
                "Select a file to read its last 180 lines."
            })
            .font(p.description())
            .color(p.muted()),
        );
    }
    for line in s.admin_forms.log_content.lines() {
        let color = if line.contains("[ERR]") || line.contains("[FTL]") {
            p.danger()
        } else if line.contains("[WRN]") {
            p.tone_mark(Tone::Warning)
        } else {
            p.text()
        };
        lines = lines.child(
            text(line.to_owned())
                .w_full()
                .font(mono(12., 400., 19.))
                .color(color)
                .wrap(),
        );
    }
    let log_box = surface::apply(
        col()
            .w_full()
            .padding(16.0)
            .fill(p.spec.bg_card)
            .border(p.hair.max(1.0), p.spec.border)
            .max_h(510.)
            .scroll(ScrollSpec::default())
            .child(lines),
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
