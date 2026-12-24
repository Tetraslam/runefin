use rune::{El, ScrollSpec, Tx, col, row, spacer, text};
use rune_ui::{
    Button, ButtonSize, ButtonTone, ListRow, ModalPanel, ModalSheet, ModalWidth, Paint, TextField,
    modal::ScrimBounds,
};

use runefin_player::PlayerCmd;

use crate::client::DaemonReq;
use crate::state::{App, Dialog};
use crate::theme::{keycap, num, sans};

pub fn mount(s: &App, p: Paint, layer: &mut Vec<El>) {
    let Some(ref dialog) = s.dialog else { return };
    let (panel, focus_return) = match dialog {
        Dialog::CreateUser => (create_user_panel(s, p), "admin-new-user"),
        Dialog::CreateApiKey => (create_api_key_panel(s, p), "admin-new-key"),
        Dialog::Identify { item_id, .. } => (identify_panel(s, p, item_id.clone()), "det-identify"),
        Dialog::AudioOutput => (
            audio_output_panel(s, p),
            if matches!(s.route, crate::state::Route::Settings) {
                "set-choose-audio"
            } else {
                "hud-audio-out"
            },
        ),
        Dialog::TrackPicker => (track_picker_panel(s, p), "hud-tracks"),
        Dialog::Shortcuts => (
            shortcuts_panel(p),
            if matches!(s.route, crate::state::Route::Settings) {
                "settings-shortcuts"
            } else {
                "nav-home"
            },
        ),
    };

    ModalSheet::new("runefin-dialog", panel)
        .bounds(ScrimBounds::Window)
        .on_close(close_dialog)
        .shell(s.theme.shell())
        .sidebar(&s.sidebar)
        .focus_return(focus_return)
        .mount(p, layer);
}

fn close_dialog(app: &mut App) {
    if matches!(app.dialog, Some(Dialog::CreateUser)) {
        app.admin_forms.new_user_password = rune::TextEdit::new("").secure();
    }
    app.dialog = None;
}

fn cancel_btn(p: Paint) -> El {
    Button::new("Cancel")
        .key("dlg-cancel")
        .on_press(close_dialog)
        .build(p)
}

fn submit_user(app: &mut App) {
    let f = &mut app.admin_forms;
    let name = f.new_user_name.text.clone();
    if name.trim().is_empty() {
        f.new_user_error = Some("Username is required.".into());
        return;
    }
    if name.chars().any(char::is_whitespace) {
        f.new_user_error = Some("Use a username without spaces.".into());
        return;
    }
    let mut password_edit = std::mem::take(&mut f.new_user_password);
    let password = std::mem::take(&mut password_edit.text);
    f.new_user_error = None;
    app.dialog = None;
    app.send(DaemonReq::AdminUserCreate { name, password });
}

fn create_user_panel(s: &App, p: Paint) -> El {
    let f = &s.admin_forms;
    let body = col()
        .w_full()
        .px(p.m.row_px)
        .gap(12.0)
        .child(
            TextField::new("new-user-name", &f.new_user_name, |app: &mut App| {
                app.admin_forms.new_user_error = None;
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
            .on_submit(|app, _| submit_user(app))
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
            .on_press(submit_user)
            .build(p),
    )
    .build(p)
}

fn submit_key(app: &mut App) {
    let name = app.admin_forms.new_key_app.text.trim().to_owned();
    if name.is_empty() {
        app.admin_forms.new_key_error = Some("Application name is required.".into());
        return;
    }
    app.admin_forms.new_key_error = None;
    app.dialog = None;
    app.send(DaemonReq::AdminApiKeyCreate(name));
}

fn create_api_key_panel(s: &App, p: Paint) -> El {
    let f = &s.admin_forms;
    let body = col().w_full().px(p.m.row_px).gap(10.0).child(
        TextField::new("new-key-app", &f.new_key_app, |app: &mut App| {
            app.admin_forms.new_key_error = None;
            &mut app.admin_forms.new_key_app
        })
        .label("Application name")
        .placeholder("e.g. kestrel-bot")
        .on_submit(|app, _| submit_key(app))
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
                .on_press(submit_key)
                .build(p),
        )
        .build(p)
}

// One identify dialog per UI thread. Drop pending work when its sheet closes.
thread_local! {
    static SEARCH: std::cell::RefCell<Option<rune::Latest<()>>> = const { std::cell::RefCell::new(None) };
}

fn search_match(app: &mut App, immediate: bool) {
    SEARCH.with_borrow(|pending| {
        if let Some(task) = pending {
            task.cancel()
        }
    });
    let Some(Dialog::Identify { item_type, .. }) = &app.dialog else {
        return;
    };
    let f = &mut app.admin_forms;
    f.identify_results.clear();
    let name = f.identify_query.text.trim().to_owned();
    let year = f.identify_year.text.trim();
    if name.is_empty() || (!immediate && name.chars().count() < 2) {
        return;
    }
    let year = if year.is_empty() {
        None
    } else if let Ok(n @ 1000..=9999) = year.parse::<i32>() {
        Some(n)
    } else {
        return;
    };
    let request = DaemonReq::AdminIdentifySearch {
        item_type: item_type.clone(),
        name,
        year,
    };
    if !immediate && let (Some(bridge), Some(waker)) = (&app.bridge, &app.waker) {
        let sender = bridge.tx.clone();
        SEARCH.with_borrow_mut(|pending| {
            let task = pending.get_or_insert_with(|| {
                rune::Latest::new(waker.clone()).debounce(std::time::Duration::from_millis(400))
            });
            task.request(request, move |req| {
                let _ = sender.send(req);
            });
        });
    } else {
        app.send(request);
    }
}

fn identify_field(
    p: Paint,
    key: &'static str,
    hint: &'static str,
    value: &rune::TextEdit,
    access: fn(&mut App) -> &mut rune::TextEdit,
) -> El {
    let input = rune::text_input(value, p.row_title())
        .key(key)
        .single_line()
        .label(hint)
        .placeholder(hint, p.faint())
        .color(p.text())
        .min_w(0.)
        .grow(1.)
        .on_edit(access)
        .on_input_change(|app: &mut App, _| search_match(app, false))
        .on_submit(|app: &mut App, _| search_match(app, true));
    rune_ui::surface::control_field(
        row()
            .w_full()
            .h(34.)
            .center_y()
            .px(10.)
            .child(rune_ui::surface::caret(input, p, p.row_title())),
        p,
        p.m.radii.md,
        false,
    )
}

fn identify_panel(s: &App, p: Paint, item_id: String) -> El {
    let f = &s.admin_forms;
    let search_row = row()
        .w_full()
        .center_y()
        .gap(8.)
        .key("id-search-form")
        .on_mount(|app: &mut App, _| search_match(app, true))
        .on_unmount(|_: &mut App, _| SEARCH.with_borrow_mut(|pending| *pending = None))
        .child(rune::el().grow(1.).min_w(0.).child(identify_field(
            p,
            "id-search-q",
            "Title on TMDb / OMDb",
            &f.identify_query,
            |app| &mut app.admin_forms.identify_query,
        )))
        .child(rune::el().w(88.).child(identify_field(
            p,
            "id-search-yr",
            "Year",
            &f.identify_year,
            |app| &mut app.admin_forms.identify_year,
        )))
        .child(
            Button::new("Search")
                .key("id-search-go")
                .tone(ButtonTone::Primary)
                .on_press(|app: &mut App| search_match(app, true))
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
    let current = if s.playback.active {
        s.playback.audio_device.as_str()
    } else {
        s.config.playback.audio_device.as_deref().unwrap_or("auto")
    };

    let mut devs = s.audio_devices.clone();
    if devs.is_empty() {
        devs.push(runefin_core::models::AudioDeviceInfo {
            name: "auto".into(),
            description: "Autoselect system default (PipeWire)".into(),
        });
    }

    for (idx, d) in devs.iter().enumerate() {
        let dev_name = d.name.clone();
        let active = current == d.name || (current.is_empty() && d.name == "auto");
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
                    .font(num(12., 500., 16.))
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

fn shortcut_group(p: Paint, title: &str, entries: &[(&str, &str)]) -> El {
    let mut group = col()
        .w(0.)
        .min_w(0.)
        .grow(1.)
        .gap(7.)
        .child(p.section_label(title));
    for &(keys, label) in entries {
        let mut caps = row().gap(3.).center_y();
        for key in keys.split_whitespace() {
            caps = caps.child(keycap(key, p));
        }
        group = group.child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .min_h(22.)
                .child(
                    text(label.to_owned())
                        .font(sans(12., 450., 16.))
                        .color(p.text())
                        .min_w(0.)
                        .grow(1.)
                        .wrap(),
                )
                .child(caps),
        );
    }
    group
}

fn shortcuts_panel(p: Paint) -> El {
    let nav = shortcut_group(
        p,
        "Navigation",
        &[
            ("Ctrl+K", "Command palette"),
            ("H J K L", "Move selection"),
            ("Enter", "Open or play"),
            ("Space", "Play selection / pause"),
            ("V", "Peek in library"),
            ("D", "Download"),
            ("Q", "Add to queue"),
            ("/", "Filter or search"),
            ("T", "Light / dark"),
            ("G H", "Home"),
            ("G M/S/Y", "Movies / shows / YouTube"),
            ("G Q/D", "Queue / downloads"),
            ("G P/A/,", "SyncPlay / admin / settings"),
        ],
    );
    let cinema = shortcut_group(
        p,
        "Cinema Player",
        &[
            ("Space", "Play / pause"),
            ("Left Right", "Seek 10 seconds"),
            ("Shift+Left Shift+Right", "Seek 1 minute"),
            ("A", "Rewind one subtitle line"),
            ("S", "Skip current segment"),
            (", .", "Step back / forward a frame"),
            ("[", "Mark clip start"),
            ("]", "End clip and send to Zipline"),
            ("Z X", "Subtitle delay ±0.1 s"),
            ("U", "Audio & subtitle tracks"),
            ("O", "Audio output"),
            ("C", "Chapters"),
            ("P", "Picture in picture"),
        ],
    );
    let body = col()
        .w_full()
        .max_h(430.)
        .scroll(ScrollSpec::default())
        .child(
            row()
                .w_full()
                .px(p.m.row_px)
                .gap(18.)
                .child(nav)
                .child(rune::el().w(1.).fill(p.spec.border))
                .child(cinema),
        );
    ModalPanel::new("shortcuts-dlg", "Keyboard shortcuts", ModalWidth::Wide)
        .body(body)
        .button(
            Button::new("Done")
                .key("shortcuts-close")
                .on_press(|app: &mut App| app.dialog = None)
                .build(p),
        )
        .build(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::DaemonBridge;
    use std::sync::mpsc;

    fn fixture(dialog: Dialog) -> (App, mpsc::Receiver<DaemonReq>) {
        let mut app = App::new();
        let (tx, requests) = mpsc::channel();
        app.bridge = Some(DaemonBridge {
            tx,
            rx: mpsc::channel().1,
            base_url: String::new(),
        });
        app.dialog = Some(dialog);
        (app, requests)
    }

    #[test]
    fn invalid_user_stays_open_and_sends_nothing() {
        let (mut app, requests) = fixture(Dialog::CreateUser);
        for name in ["", "  ", "two words", "leading\tspace", "trailing "] {
            app.admin_forms.new_user_name = rune::TextEdit::new(name);
            submit_user(&mut app);
            assert!(matches!(app.dialog, Some(Dialog::CreateUser)));
            assert!(app.admin_forms.new_user_error.is_some());
            assert!(requests.try_recv().is_err());
        }
        app.admin_forms.new_user_name = rune::TextEdit::new("william");
        app.admin_forms.new_user_password = rune::TextEdit::new("test password").secure();
        submit_user(&mut app);
        assert!(
            matches!(requests.try_recv(),Ok(DaemonReq::AdminUserCreate{name,password}) if name=="william" && password=="test password")
        );
        assert!(app.admin_forms.new_user_password.text.is_empty());
        assert!(app.dialog.is_none());
    }

    #[test]
    fn key_requires_an_app_name_but_permits_internal_spaces() {
        let (mut app, requests) = fixture(Dialog::CreateApiKey);
        app.admin_forms.new_key_app = rune::TextEdit::new("   ");
        submit_key(&mut app);
        assert!(app.admin_forms.new_key_error.is_some());
        assert!(requests.try_recv().is_err());
        app.admin_forms.new_key_app = rune::TextEdit::new("  test client ");
        submit_key(&mut app);
        assert!(
            matches!(requests.try_recv(),Ok(DaemonReq::AdminApiKeyCreate(name)) if name=="test client")
        );
        assert!(app.dialog.is_none());
    }
}
