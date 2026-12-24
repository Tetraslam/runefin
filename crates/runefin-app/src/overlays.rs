use rune::{El, ScrollSpec, Tx, col, row, spacer, text};
use rune_ui::{
    Button, ButtonSize, ButtonTone, ListRow, ModalPanel, ModalSheet, ModalWidth, Paint, TextField,
    modal::ScrimBounds,
};

use runefin_player::PlayerCmd;

use crate::client::DaemonReq;
use crate::state::{App, Dialog};

pub fn mount(s: &App, p: Paint, layer: &mut Vec<El>) {
    let Some(ref dialog) = s.dialog else { return };
    let (panel, focus_return) = match dialog {
        Dialog::CreateUser => (create_user_panel(s, p), "admin-new-user"),
        Dialog::CreateApiKey => (create_api_key_panel(s, p), "admin-new-key"),
        Dialog::Identify { item_id, item_type } => (
            identify_panel(s, p, item_id.clone(), item_type.clone()),
            "det-identify",
        ),
        Dialog::AudioOutput => (audio_output_panel(s, p), "hud-audio-out"),
        Dialog::TrackPicker => (track_picker_panel(s, p), "hud-tracks"),
        Dialog::Shortcuts => (shortcuts_panel(p), "nav-home"),
    };

    ModalSheet::new("runefin-dialog", panel)
        .bounds(ScrimBounds::Window)
        .on_close(|app: &mut App| app.dialog = None)
        .shell(s.theme.shell())
        .sidebar(&s.sidebar)
        .focus_return(focus_return)
        .mount(p, layer);
}

fn cancel_btn(p: Paint) -> El {
    Button::new("Cancel")
        .key("dlg-cancel")
        .on_press(|app: &mut App| app.dialog = None)
        .build(p)
}

fn create_user_panel(s: &App, p: Paint) -> El {
    let f = &s.admin_forms;
    let body = col()
        .w_full()
        .px(p.m.row_px)
        .gap(12.0)
        .child(
            TextField::new("new-user-name", &f.new_user_name, |app: &mut App| {
                &mut app.admin_forms.new_user_name
            })
            .label("Username")
            .placeholder("e.g. william")
            .error(f.new_user_error.as_deref())
            .build(p),
        )
        .child(
            TextField::new("new-user-pass", &f.new_user_password, |app: &mut App| {
                &mut app.admin_forms.new_user_password
            })
            .label("Password")
            .placeholder("optional initial password")
            .build(p),
        );

    ModalPanel::new(
        "create-user-dlg",
        "Create Jellyfin user",
        ModalWidth::Narrow,
    )
    .body(body)
    .button(cancel_btn(p))
    .button(
        Button::new("Create user")
            .key("dlg-create-user-submit")
            .tone(ButtonTone::Primary)
            .on_press(|app: &mut App| {
                let name = app.admin_forms.new_user_name.text.trim().to_string();
                if name.is_empty() {
                    app.admin_forms.new_user_error = Some("Username is required.".into());
                    return;
                }
                if name.contains(' ') {
                    app.admin_forms.new_user_error =
                        Some("Username should not contain spaces.".into());
                    return;
                }
                let password = app.admin_forms.new_user_password.text.clone();
                app.admin_forms.new_user_error = None;
                app.dialog = None;
                app.send(DaemonReq::AdminUserCreate { name, password });
            })
            .build(p),
    )
    .build(p)
}

fn create_api_key_panel(s: &App, p: Paint) -> El {
    let f = &s.admin_forms;
    let body = col().w_full().px(p.m.row_px).gap(10.0).child(
        TextField::new("new-key-app", &f.new_key_app, |app: &mut App| {
            &mut app.admin_forms.new_key_app
        })
        .label("Application name")
        .placeholder("e.g. kestrel-bot")
        .error(f.new_key_error.as_deref())
        .build(p),
    );

    ModalPanel::new("create-key-dlg", "Create API key", ModalWidth::Narrow)
        .body(body)
        .button(cancel_btn(p))
        .button(
            Button::new("Create key")
                .key("dlg-create-key-submit")
                .tone(ButtonTone::Primary)
                .on_press(|app: &mut App| {
                    let name = app.admin_forms.new_key_app.text.trim().to_string();
                    if name.is_empty() {
                        app.admin_forms.new_key_error =
                            Some("Application name is required.".into());
                        return;
                    }
                    app.admin_forms.new_key_error = None;
                    app.dialog = None;
                    app.send(DaemonReq::AdminApiKeyCreate(name));
                })
                .build(p),
        )
        .build(p)
}

fn identify_panel(s: &App, p: Paint, item_id: String, item_type: String) -> El {
    let f = &s.admin_forms;
    let itype_search = item_type.clone();
    let search_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            rune::el().grow(1.0).min_w(0.0).child(
                TextField::new("id-search-q", &f.identify_query, |app: &mut App| {
                    &mut app.admin_forms.identify_query
                })
                .placeholder("Title on TMDb / OMDb…")
                .build(p),
            ),
        )
        .child(
            rune::el().w(90.0).child(
                TextField::new("id-search-yr", &f.identify_year, |app: &mut App| {
                    &mut app.admin_forms.identify_year
                })
                .placeholder("Year")
                .build(p),
            ),
        )
        .child(
            Button::new("Search")
                .key("id-search-go")
                .tone(ButtonTone::Primary)
                .on_press(move |app: &mut App| {
                    let q = app.admin_forms.identify_query.text.trim().to_string();
                    if !q.is_empty() {
                        let year = app
                            .admin_forms
                            .identify_year
                            .text
                            .trim()
                            .parse::<i32>()
                            .ok();
                        app.send(DaemonReq::AdminIdentifySearch {
                            item_type: itype_search.clone(),
                            name: q,
                            year,
                        });
                    }
                })
                .build(p),
        );

    let mut results_col = col()
        .w_full()
        .gap(4.0)
        .max_h(320.0)
        .scroll(ScrollSpec::default());
    for (idx, res) in f.identify_results.iter().enumerate() {
        let apply_item = item_id.clone();
        let apply_res = res.clone();
        let yr = res
            .production_year
            .map(|y| y.to_string())
            .unwrap_or_else(|| "?".into());
        results_col = results_col.child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    rune::el().grow(1.0).min_w(0.0).child(
                        ListRow::new(format!("id-res-{idx}"), format!("{} ({yr})", res.name))
                            .secondary(res.overview.clone().unwrap_or_default())
                            .trailing(res.search_provider_name.clone())
                            .build(p),
                    ),
                )
                .child(
                    Button::new("Apply")
                        .key(format!("id-apply-{idx}"))
                        .size(ButtonSize::Small)
                        .tone(ButtonTone::Primary)
                        .on_press(move |app: &mut App| {
                            app.dialog = None;
                            app.send(DaemonReq::AdminIdentifyApply {
                                item_id: apply_item.clone(),
                                result: apply_res.clone(),
                            });
                        })
                        .build(p),
                ),
        );
    }

    ModalPanel::new("identify-dlg", "Identify / Fix Match", ModalWidth::Medium)
        .body(
            col()
                .w_full()
                .px(p.m.row_px)
                .gap(12.0)
                .child(search_row)
                .child(results_col),
        )
        .button(cancel_btn(p))
        .build(p)
}

fn audio_output_panel(s: &App, p: Paint) -> El {
    let mut list = col()
        .w_full()
        .px(p.m.row_px)
        .gap(4.0)
        .max_h(340.0)
        .scroll(ScrollSpec::default());
    let current = &s.playback.audio_device;

    let mut devs = s.audio_devices.clone();
    if devs.is_empty() {
        devs.push(runefin_core::models::AudioDeviceInfo {
            name: "auto".into(),
            description: "Autoselect system default (PipeWire)".into(),
        });
    }

    for (idx, d) in devs.iter().enumerate() {
        let dev_name = d.name.clone();
        let active = current == &d.name || (current.is_empty() && d.name == "auto");
        list = list.child(
            rune::el()
                .w_full()
                .on_press(move |app: &mut App, tx: &mut Tx| {
                    if let Some(ref pl) = app.player {
                        pl.send(PlayerCmd::SetAudioDevice(dev_name.clone()));
                    }
                    app.config.playback.audio_device = Some(dev_name.clone());
                    app.send(DaemonReq::SaveConfig(app.config.clone()));
                    app.dialog = None;
                    app.toast("audio output switched", Some(dev_name.clone()), tx);
                })
                .child(
                    ListRow::new(format!("adev-{idx}"), d.description.clone())
                        .secondary(d.name.clone())
                        .selected(active)
                        .build(p),
                ),
        );
    }

    ModalPanel::new("audio-dev-dlg", "Audio output device", ModalWidth::Medium)
        .body(list)
        .button(cancel_btn(p))
        .build(p)
}

fn track_picker_panel(s: &App, p: Paint) -> El {
    let mut body = col()
        .w_full()
        .px(p.m.row_px)
        .gap(14.0)
        .max_h(440.0)
        .scroll(ScrollSpec::default());

    if let Some(ref item) = s.active_item {
        body = body.child(p.section_label("audio tracks"));
        let audio_streams: Vec<_> = item
            .streams
            .iter()
            .filter(|st| st.stream_type == "Audio")
            .collect();
        for (ord, st) in audio_streams.iter().enumerate() {
            let mpv_id = (ord + 1) as i32;
            let jf_idx = st.index;
            let item_id = item.id.clone();
            let active = s.playback.audio_index == Some(mpv_id);
            body = body.child(
                rune::el()
                    .w_full()
                    .on_press(move |app: &mut App, tx: &mut Tx| {
                        if let Some(ref pl) = app.player {
                            pl.send(PlayerCmd::SetAudioTrack(Some(mpv_id)));
                        }
                        app.send(DaemonReq::SaveTrackOverride {
                            item_id: item_id.clone(),
                            audio_index: Some(jf_idx),
                            subtitle_index: app
                                .active_decision
                                .as_ref()
                                .and_then(|d| d.subtitle_index),
                            secondary_subtitle_index: None,
                            series_wide: true,
                        });
                        app.toast("audio track saved for series", None, tx);
                    })
                    .child(
                        ListRow::new(format!("tr-a-{mpv_id}"), st.display_title.clone())
                            .secondary(format!(
                                "{} · {}ch",
                                st.codec.to_uppercase(),
                                st.channels.unwrap_or(2)
                            ))
                            .selected(active)
                            .build(p),
                    ),
            );
        }

        body = body.child(p.section_label("subtitles (click for primary · [2nd] for dual-sub)"));
        let item_id_off = item.id.clone();
        body = body.child(
            rune::el()
                .w_full()
                .on_press(move |app: &mut App| {
                    if let Some(ref pl) = app.player {
                        pl.send(PlayerCmd::SetSubTrack(None));
                    }
                    app.send(DaemonReq::SaveTrackOverride {
                        item_id: item_id_off.clone(),
                        audio_index: app.active_decision.as_ref().and_then(|d| d.audio_index),
                        subtitle_index: None,
                        secondary_subtitle_index: None,
                        series_wide: true,
                    });
                })
                .child(
                    ListRow::new("tr-s-off", "Subtitles Off")
                        .selected(s.playback.subtitle_index.is_none())
                        .build(p),
                ),
        );

        let sub_streams: Vec<_> = item
            .streams
            .iter()
            .filter(|st| st.stream_type == "Subtitle")
            .collect();
        for (ord, st) in sub_streams.iter().enumerate() {
            let mpv_id = (ord + 1) as i32;
            let jf_idx = st.index;
            let item_id = item.id.clone();
            let active = s.playback.subtitle_index == Some(mpv_id);
            let active_sec = s.playback.secondary_subtitle_index == Some(mpv_id);
            body = body.child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(
                        rune::el()
                            .grow(1.0)
                            .min_w(0.0)
                            .on_press(move |app: &mut App, tx: &mut Tx| {
                                if let Some(ref pl) = app.player {
                                    pl.send(PlayerCmd::SetSubTrack(Some(mpv_id)));
                                }
                                app.send(DaemonReq::SaveTrackOverride {
                                    item_id: item_id.clone(),
                                    audio_index: app
                                        .active_decision
                                        .as_ref()
                                        .and_then(|d| d.audio_index),
                                    subtitle_index: Some(jf_idx),
                                    secondary_subtitle_index: None,
                                    series_wide: true,
                                });
                                app.toast("subtitle track saved for series", None, tx);
                            })
                            .child(
                                ListRow::new(format!("tr-s-{mpv_id}"), st.display_title.clone())
                                    .secondary(st.codec.to_uppercase())
                                    .selected(active)
                                    .build(p),
                            ),
                    )
                    .child(
                        Button::new(if active_sec { "2nd ✓" } else { "2nd" })
                            .key(format!("tr-sec-{mpv_id}"))
                            .size(ButtonSize::Small)
                            .tone(if active_sec {
                                ButtonTone::Primary
                            } else {
                                ButtonTone::Neutral
                            })
                            .on_press(move |app: &mut App| {
                                let next = if app.playback.secondary_subtitle_index == Some(mpv_id)
                                {
                                    None
                                } else {
                                    Some(mpv_id)
                                };
                                if let Some(ref pl) = app.player {
                                    pl.send(PlayerCmd::SetSecondarySubTrack(next));
                                }
                            })
                            .build(p),
                    ),
            );
        }

        let item_id_d1 = item.id.clone();
        let item_id_d2 = item.id.clone();
        body = body.child(
            row()
                .w_full()
                .pt(6.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(format!(
                        "subtitle delay: {:+.2}s",
                        s.playback.sub_delay_secs
                    ))
                    .font(p.tabular(p.meta()))
                    .color(p.muted()),
                )
                .child(spacer())
                .child(
                    Button::new("-0.1s [Z]")
                        .key("tr-delay-minus")
                        .size(ButtonSize::Small)
                        .on_press(move |app: &mut App| {
                            let next = app.playback.sub_delay_secs - 0.1;
                            if let Some(ref pl) = app.player {
                                pl.send(PlayerCmd::SetSubDelay(next));
                            }
                            app.send(DaemonReq::SaveSubDelay {
                                item_id: item_id_d1.clone(),
                                delay_secs: next,
                            });
                        })
                        .build(p),
                )
                .child(
                    Button::new("+0.1s [X]")
                        .key("tr-delay-plus")
                        .size(ButtonSize::Small)
                        .on_press(move |app: &mut App| {
                            let next = app.playback.sub_delay_secs + 0.1;
                            if let Some(ref pl) = app.player {
                                pl.send(PlayerCmd::SetSubDelay(next));
                            }
                            app.send(DaemonReq::SaveSubDelay {
                                item_id: item_id_d2.clone(),
                                delay_secs: next,
                            });
                        })
                        .build(p),
                ),
        );
    } else {
        body = body.child(
            text("Start playing a title to switch audio or subtitle tracks.")
                .font(p.description())
                .color(p.muted()),
        );
    }

    ModalPanel::new("track-dlg", "Tracks & Dual Subtitles", ModalWidth::Medium)
        .body(body)
        .button(cancel_btn(p))
        .build(p)
}

fn shortcuts_panel(p: Paint) -> El {
    let entries = [
        (
            "Ctrl+K",
            "Command palette (search library, Seerr, actions, themes)",
        ),
        ("Space", "Play / pause"),
        (
            "A",
            "Intuitive line-accurate subtitle rewind (jump to previous line)",
        ),
        ("Left / Right", "Seek -10s / +10s"),
        (", / .", "Step backward / forward one frame"),
        ("S", "Skip active Intro / Outro / SponsorBlock segment"),
        ("P", "Toggle corner PiP mini-player / fullscreen"),
        ("[ / ]", "Mark clip start / end & export to Zipline"),
        (
            "Z / X",
            "Nudge subtitle delay -0.1s / +0.1s (saved per episode)",
        ),
        ("T", "Toggle dark Screening Room / light paper"),
        (
            "G then H/Q/D/Y/A/,",
            "Go to Home / Queue / Downloads / SyncPlay / Admin / Settings",
        ),
    ];
    let mut list = col().w_full().px(p.m.row_px).gap(8.0);
    for (k, desc) in entries {
        list = list.child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(text(k).font(p.mono()).color(p.spec.accent).w(140.0))
                .child(text(desc).font(p.description()).color(p.text()).grow(1.0)),
        );
    }
    ModalPanel::new("shortcuts-dlg", "Keyboard shortcuts", ModalWidth::Medium)
        .body(list)
        .button(cancel_btn(p))
        .build(p)
}
