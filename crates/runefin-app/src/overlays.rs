use rune::{
    El, ScrollFade, ScrollSnapAlign, ScrollSnapType, ScrollSpec, Spring, TextEdit, Tx, TxHandler,
    col, el, row, spacer, text,
};
use rune_ui::{
    Button, ButtonSize, ButtonTone, ListRow, MODAL, ModalPanel, ModalWidth, Paint, TextField,
    field_error, modal, motion, ornament,
};

use runefin_core::TrackMap;
use runefin_core::models::{MediaItem, MediaStream, MpvTrack, PlaybackSnapshot};
use runefin_player::PlayerCmd;

use crate::client::DaemonReq;
use crate::state::{App, Dialog, Route};
use crate::theme::{SHEET_RADIUS, floating_sheet, keycap, num, sans};

const SHORTCUTS_WIDTH: f32 = 712.0;

pub fn mount(s: &App, p: Paint, layer: &mut Vec<El>) {
    let Some(ref dialog) = s.dialog else { return };
    let (panel, width) = match dialog {
        Dialog::CreateUser => (create_user_panel(s, p), ModalWidth::Narrow.px()),
        Dialog::CreateApiKey => (create_api_key_panel(s, p), ModalWidth::Narrow.px()),
        Dialog::Identify { item_id, .. } => (
            identify_panel(s, p, item_id.clone()),
            ModalWidth::Medium.px(),
        ),
        Dialog::AudioOutput => (audio_output_panel(s, p), ModalWidth::Medium.px()),
        Dialog::TrackPicker => (track_picker_panel(s, p), ModalWidth::Medium.px()),
        Dialog::Shortcuts => (shortcuts_panel(s, p), SHORTCUTS_WIDTH),
        Dialog::SeerrRequest { .. } => (
            col()
                .key("seerr-request-dlg")
                .padding(24.)
                .child(text("Request via Seerr").color(p.text()))
                .child(cancel_btn(p)),
            560.,
        ),
    };
    // Rune hands focus back to whatever had it. A clicked "New user" never did, so name it.
    let focus_return = (*dialog == Dialog::CreateUser).then_some("admin-new-user");
    mount_sheet(p, panel, width, focus_return, layer);
}

/// Mounts `panel` over a scrim on two layers: an unclipped box that casts the shadow and carries
/// the rim, and inside it a rounded clip for the content.
///
/// `focus_return` names the control that takes focus when the sheet closes. Without one, focus
/// goes back to whatever had it.
fn mount_sheet(p: Paint, panel: El, width: f32, focus_return: Option<&str>, layer: &mut Vec<El>) {
    let cover = |e: El| e.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    layer.push(
        cover(el().key("runefin-dialog-scrim"))
            .role("none")
            .fill(modal::scrim(p))
            .transition(motion::modal_scrim(p))
            .a11y_hidden(),
    );

    let mut panel = panel
        .max_w(width)
        .radius(0.0)
        .fill(p.spec.bg_panel)
        .shrink()
        .min_h(0.0)
        .modal_handler(
            true,
            TxHandler::new(|app: &mut App, _: &mut Tx| close_dialog(app)),
        );
    if let Some(key) = focus_return {
        panel = panel.focus_return(key);
    }
    // `theme::clipped_content` grows, which has no height to grow into in a content-sized sheet.
    let clipped = col()
        .key("runefin-dialog-clip")
        .w_full()
        .shrink()
        .min_h(0.0)
        .clip_rounded(SHEET_RADIUS - p.hair)
        .child(panel);
    // The hairline of padding keeps the rim clear of the content's fill.
    let carrier = floating_sheet(p)
        .key("runefin-dialog-carrier")
        .w_full()
        .max_w(width)
        .shrink()
        .min_h(0.0)
        .padding(p.hair)
        .child(clipped);

    let cut = motion::arrival(p) == motion::Arrival::Cut;
    let sheet = cover(col().key("runefin-dialog-layer"))
        .role("none")
        .padding(MODAL.margin)
        .center()
        .transition(motion::modal_panel(p))
        .motion(if p.reduced_motion || cut {
            Spring::NONE
        } else {
            motion::FOLD
        })
        .child(carrier);
    layer.push(if cut { sheet.instant_changes() } else { sheet });
}

fn close_dialog(app: &mut App) {
    match app.dialog.take() {
        Some(Dialog::CreateUser) => {
            app.admin_forms.new_user_password = TextEdit::new("").secure();
        }
        // The next title must not inherit this one's year or matches.
        Some(Dialog::Identify { .. }) => {
            app.admin_forms.identify_year = TextEdit::new("");
            app.admin_forms.identify_results.clear();
        }
        _ => {}
    }
}

/// Makes a pressable list row a tab stop.
fn choice(row: El, label: String, selected: bool, p: Paint) -> El {
    row.role("button")
        .label(if selected {
            format!("{label}, selected")
        } else {
            label
        })
        .focusable(true)
        .keyboard_focus_only()
        .focus_ring(2.0, -2.0, p.spec.accent)
}

fn cancel_btn(p: Paint) -> El {
    Button::new("Cancel")
        .key("dlg-cancel")
        .on_press(close_dialog)
        .build(p)
}

fn user_name_error(app: &App) -> Option<&'static str> {
    let name = &app.admin_forms.new_user_name.text;
    if name.trim().is_empty() {
        return Some("Username is required.");
    }
    if name.chars().any(char::is_whitespace) {
        return Some("Use a username without spaces.");
    }
    let taken = app
        .admin
        .iter()
        .flat_map(|a| &a.users)
        .any(|u| u.name.to_lowercase() == name.to_lowercase());
    taken.then_some("That username is already taken.")
}

fn submit_user(app: &mut App, tx: &mut Tx) {
    if app.dialog != Some(Dialog::CreateUser) {
        return;
    }
    if let Some(error) = user_name_error(app) {
        app.admin_forms.new_user_error = Some(error.into());
        tx.focus("new-user-name-input", true);
        return;
    }
    let f = &mut app.admin_forms;
    f.new_user_error = None;
    let name = f.new_user_name.text.clone();
    let password = std::mem::take(&mut f.new_user_password.text);
    close_dialog(app);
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
                &mut app.admin_forms.new_user_name
            })
            .label("Username")
            .placeholder("e.g. william")
            .on_submit(submit_user)
            .error(f.new_user_error.as_ref().and_then(|_| user_name_error(s)))
            .build(p),
        )
        .child(
            TextField::new("new-user-pass", &f.new_user_password, |app: &mut App| {
                &mut app.admin_forms.new_user_password
            })
            .label("Password")
            .placeholder("optional initial password")
            .on_submit(submit_user)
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

fn submit_key(app: &mut App, tx: &mut Tx) {
    if app.dialog != Some(Dialog::CreateApiKey) {
        return;
    }
    let name = app.admin_forms.new_key_app.text.trim().to_owned();
    if name.is_empty() {
        app.admin_forms.new_key_error = Some("Application name is required.".into());
        tx.focus("new-key-app-input", true);
        return;
    }
    app.admin_forms.new_key_error = None;
    close_dialog(app);
    app.send(DaemonReq::AdminApiKeyCreate(name));
}

fn create_api_key_panel(s: &App, p: Paint) -> El {
    let f = &s.admin_forms;
    let body = col().w_full().px(p.m.row_px).gap(10.0).child(
        TextField::new("new-key-app", &f.new_key_app, |app: &mut App| {
            &mut app.admin_forms.new_key_app
        })
        .label("Application name")
        .placeholder("e.g. kestrel-bot")
        .on_submit(submit_key)
        .error(
            f.new_key_error
                .as_deref()
                .filter(|_| f.new_key_app.text.trim().is_empty()),
        )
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
    /// Enter or Search was pressed since the last edit, so unfinished input is now an error.
    static SUBMITTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const NAME_ERROR: &str = "Enter a title to search for.";
const YEAR_ERROR: &str = "Use a four-digit year, or leave it blank.";

/// The optional year, or `Err` if the text is not one.
fn parse_year(text: &str) -> Result<Option<i32>, ()> {
    match text.trim() {
        "" => Ok(None),
        t if t.len() == 4 => match t.parse() {
            Ok(n @ 1000..=9999) => Ok(Some(n)),
            _ => Err(()),
        },
        _ => Err(()),
    }
}

/// What to say under the search fields. A year still being typed is not wrong yet.
fn identify_error(name: &str, year: &str, submitted: bool) -> Option<&'static str> {
    if submitted && name.trim().is_empty() {
        return Some(NAME_ERROR);
    }
    let year = year.trim();
    let unfinished = year.len() < 4 && year.bytes().all(|b| b.is_ascii_digit());
    (parse_year(year).is_err() && (submitted || !unfinished)).then_some(YEAR_ERROR)
}

/// Enter or the Search button: searches now, or says what is wrong and keeps the text.
fn submit_search(app: &mut App, tx: &mut Tx) {
    SUBMITTED.set(true);
    let f = &app.admin_forms;
    if f.identify_query.text.trim().is_empty() {
        tx.focus("id-search-q", true);
    } else if parse_year(&f.identify_year.text).is_err() {
        tx.focus("id-search-yr", true);
    }
    search_match(app, true);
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
    if name.is_empty() || (!immediate && name.chars().count() < 2) {
        return;
    }
    let Ok(year) = parse_year(&f.identify_year.text) else {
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
    value: &TextEdit,
    access: fn(&mut App) -> &mut TextEdit,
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
        .on_input_change(|app: &mut App, _| {
            SUBMITTED.set(false);
            search_match(app, false);
        })
        .on_submit(submit_search);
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
        .on_mount(|app: &mut App, _| {
            SUBMITTED.set(false);
            search_match(app, true);
        })
        .on_unmount(|_: &mut App, _| SEARCH.with_borrow_mut(|pending| *pending = None))
        .child(el().grow(1.).min_w(0.).child(identify_field(
            p,
            "id-search-q",
            "Title on TMDb / OMDb",
            &f.identify_query,
            |app| &mut app.admin_forms.identify_query,
        )))
        .child(el().w(88.).child(identify_field(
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
                .on_press(submit_search)
                .build(p),
        );

    let error = identify_error(
        &f.identify_query.text,
        &f.identify_year.text,
        SUBMITTED.get(),
    );
    let form = col()
        .w_full()
        .child(search_row)
        .child(field_error(p, "id-search-error", error));

    let mut results_col = col()
        .w_full()
        .gap(4.0)
        .max_h(320.0)
        .scroll(ScrollSpec::default());
    // Replies carry no error or "none found", so this has to be true of every empty list.
    if f.identify_results.is_empty() && error.is_none() {
        results_col = results_col.child(
            text("Matches appear here. If none do, try the original title or drop the year.")
                .font(p.description())
                .color(p.muted())
                .wrap(),
        );
    }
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
                    el().grow(1.0).min_w(0.0).child(
                        ListRow::new(format!("id-res-{idx}"), format!("{} ({yr})", res.name))
                            .secondary(res.overview.clone().unwrap_or_default())
                            .lead_width(200.0)
                            .trailing(res.search_provider_name.clone())
                            .trailing_width(84.0)
                            .build(p),
                    ),
                )
                .child(
                    Button::new("Apply")
                        .key(format!("id-apply-{idx}"))
                        .size(ButtonSize::Small)
                        .tone(ButtonTone::Primary)
                        .on_press(move |app: &mut App| {
                            close_dialog(app);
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
                .child(form)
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
        let row = ListRow::new(format!("adev-{idx}"), d.description.clone())
            .lead_width(300.0)
            .secondary(d.name.clone())
            .selected(active)
            .on_press(move |app: &mut App, tx: &mut Tx| {
                if let Some(ref pl) = app.player {
                    pl.send(PlayerCmd::SetAudioDevice(dev_name.clone()));
                }
                app.config.playback.audio_device = Some(dev_name.clone());
                app.send(DaemonReq::SaveConfig(app.config.clone()));
                close_dialog(app);
                app.toast("audio output switched", Some(dev_name.clone()), tx);
            })
            .build(p);
        list = list.child(choice(row, d.description.clone(), active, p));
    }

    ModalPanel::new("audio-dev-dlg", "Audio output device", ModalWidth::Medium)
        .body(list)
        .button(cancel_btn(p))
        .build(p)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Audio,
    Subtitle,
    Second,
}

/// A track mpv has loaded, with the Jellyfin stream it is, if that is certain.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TrackChoice {
    id: i32,
    stream: Option<i32>,
    title: String,
    detail: String,
}

/// The Jellyfin stream behind a sidecar mpv attached. Snapshots omit its URL, so the title and
/// language have to name exactly one stream and one track.
fn sidecar_stream(streams: &[MediaStream], tracks: &[MpvTrack], track: &MpvTrack) -> Option<i32> {
    let same = |s: &MediaStream, t: &MpvTrack| {
        let title = s
            .title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or(&s.display_title);
        s.is_external
            && s.stream_type == "Subtitle"
            && t.external
            && t.kind == "sub"
            && t.title.as_deref() == Some(title)
            && (t.lang.is_none() || t.lang == s.language)
    };
    let mut hits = streams.iter().filter(|s| same(s, track));
    let hit = hits.next()?;
    let unique = hits.next().is_none() && tracks.iter().filter(|t| same(hit, t)).count() == 1;
    unique.then_some(hit.index)
}

/// The live tracks of `kind`. IDs come from mpv alone: counting Jellyfin's streams picks the
/// wrong track whenever a file has external subtitles.
fn track_choices(item: &MediaItem, pb: &PlaybackSnapshot, kind: &str) -> Vec<TrackChoice> {
    let map = TrackMap::resolve(&item.streams, &pb.tracks, &[]);
    let (active, active_stream) = if kind == "audio" {
        (pb.audio_index, pb.active_audio_jf_index)
    } else {
        (pb.subtitle_index, pb.active_sub_jf_index)
    };
    pb.tracks
        .iter()
        .filter(|t| t.kind == kind)
        .map(|t| {
            let stream = active_stream
                .filter(|_| active == Some(t.id))
                .or_else(|| map.jf_index(kind, t.id))
                .or_else(|| sidecar_stream(&item.streams, &pb.tracks, t));
            let known = stream.and_then(|i| item.streams.iter().find(|s| s.index == i));
            let title = known
                .map(|s| s.display_title.clone())
                .into_iter()
                .chain(t.title.clone())
                .chain(t.lang.as_ref().map(|l| l.to_uppercase()))
                .find(|name| !name.trim().is_empty())
                .unwrap_or_else(|| format!("Track {}", t.id));
            let codec = t.codec.clone().or_else(|| known.map(|s| s.codec.clone()));
            let channels = t.channels.or_else(|| known.and_then(|s| s.channels));
            let mut detail: Vec<String> = codec
                .filter(|c| !c.is_empty())
                .map(|c| c.to_uppercase())
                .into_iter()
                .collect();
            detail.extend(channels.map(|n| format!("{n}ch")));
            if t.is_forced {
                detail.push("forced".into());
            }
            if t.external {
                detail.push("external".into());
            }
            TrackChoice {
                id: t.id,
                stream,
                title,
                detail: detail.join(" · "),
            }
        })
        .collect()
}

/// Switches `slot` to `track` (`None` is Off) and remembers it for the series.
fn choose_track(
    app: &mut App,
    item_id: &str,
    slot: Slot,
    track: Option<(i32, Option<i32>)>,
    tx: &mut Tx,
) {
    // The next episode may have loaded under an open picker, with IDs of its own.
    if app.playback.item_id.as_deref() != Some(item_id) {
        return;
    }
    let id = track.map(|(id, _)| id);
    if let Some(ref pl) = app.player {
        pl.send(match slot {
            Slot::Audio => PlayerCmd::SetAudioTrack(id),
            Slot::Subtitle => PlayerCmd::SetSubTrack(id),
            Slot::Second => PlayerCmd::SetSecondarySubTrack(id),
        });
    }
    let stream = track.and_then(|(_, stream)| stream);
    if track.is_some() && stream.is_none() {
        app.toast(
            "track switched for this playback",
            Some("It matches no Jellyfin track, so it can't be remembered.".into()),
            tx,
        );
        return;
    }

    // The save replaces all three slots, so carry over the other two.
    let pb = &app.playback;
    let (mut audio, mut sub, mut second) = match &app.active_decision {
        Some(d) => (d.audio_index, d.subtitle_index, d.secondary_subtitle_index),
        None => (pb.active_audio_jf_index, pb.active_sub_jf_index, None),
    };
    // As the player does: one track never fills both subtitle slots, and Off clears both.
    match slot {
        Slot::Audio => audio = stream,
        Slot::Subtitle => {
            sub = stream;
            if stream.is_none() || second == stream {
                second = None;
            }
        }
        Slot::Second => {
            if stream.is_some() && sub == stream {
                sub = None;
            }
            second = stream;
        }
    }
    if let Some(d) = &mut app.active_decision {
        d.audio_index = audio;
        d.subtitle_index = sub;
        d.secondary_subtitle_index = second;
    }
    app.send(DaemonReq::SaveTrackOverride {
        item_id: item_id.to_owned(),
        audio_index: audio,
        subtitle_index: sub,
        secondary_subtitle_index: second,
        series_wide: true,
    });
}

fn track_row(p: Paint, item_id: &str, slot: Slot, track: &TrackChoice, selected: bool) -> El {
    let item_id = item_id.to_owned();
    let pick = Some((track.id, track.stream));
    let key = if slot == Slot::Audio { "tr-a" } else { "tr-s" };
    let row = ListRow::new(format!("{key}-{}", track.id), track.title.clone())
        .lead_width(300.0)
        .secondary(track.detail.clone())
        .selected(selected)
        .on_press(move |app: &mut App, tx: &mut Tx| choose_track(app, &item_id, slot, pick, tx))
        .build(p);
    choice(row, track.title.clone(), selected, p)
}

fn second_button(p: Paint, item_id: &str, track: &TrackChoice, pb: &PlaybackSnapshot) -> El {
    let item_id = item_id.to_owned();
    let on = pb.secondary_subtitle_index == Some(track.id);
    let pick = (!on).then_some((track.id, track.stream));
    Button::new(if on { "2nd ✓" } else { "2nd" })
        .key(format!("tr-sec-{}", track.id))
        .label(format!("{} as second subtitle", track.title))
        .size(ButtonSize::Small)
        .tone(if on {
            ButtonTone::Primary
        } else {
            ButtonTone::Neutral
        })
        .disabled(pb.subtitle_index == Some(track.id))
        .on_press(move |app: &mut App, tx: &mut Tx| {
            choose_track(app, &item_id, Slot::Second, pick, tx);
        })
        .build(p)
}

fn track_picker_panel(s: &App, p: Paint) -> El {
    let pb = &s.playback;
    let note = |copy: &'static str| text(copy).font(p.description()).color(p.muted()).wrap();
    let mut body = col()
        .w_full()
        .px(p.m.row_px)
        .gap(6.0)
        .max_h(440.0)
        .scroll(ScrollSpec::default());

    // A title still loading leaves the previous one's tracks in the snapshot.
    let item = s
        .active_item
        .as_ref()
        .filter(|i| pb.active && pb.item_id.as_deref() == Some(i.id.as_str()));
    if let Some(item) = item.filter(|_| !pb.tracks.is_empty()) {
        body = body.child(p.section_label("Audio").key("tr-label-audio"));
        let audio = track_choices(item, pb, "audio");
        if audio.is_empty() {
            body = body.child(note("This file has no audio."));
        }
        for t in &audio {
            let on = pb.audio_index == Some(t.id);
            body = body.child(track_row(p, &item.id, Slot::Audio, t, on));
        }

        body = body.child(p.section_label("Subtitles").key("tr-label-subtitles"));
        let off = pb.subtitle_index.is_none();
        let item_id = item.id.clone();
        let off_row = ListRow::new("tr-s-off", "Off")
            .selected(off)
            .on_press(move |app: &mut App, tx: &mut Tx| {
                choose_track(app, &item_id, Slot::Subtitle, None, tx);
            })
            .build(p);
        body = body.child(choice(off_row, "Subtitles off".into(), off, p));
        for t in &track_choices(item, pb, "sub") {
            let on = pb.subtitle_index == Some(t.id);
            body = body.child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(
                        track_row(p, &item.id, Slot::Subtitle, t, on)
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(second_button(p, &item.id, t, pb)),
            );
        }

        body = body.child(
            row()
                .w_full()
                .pt(6.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(format!("Subtitle delay {:+.1} s", pb.sub_delay_secs))
                        .font(num(12., 500., 16.))
                        .color(p.muted()),
                )
                .child(spacer())
                .child(
                    Button::new("-0.1 s [Z]")
                        .key("tr-delay-minus")
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App, tx: &mut Tx| {
                            crate::nudge_sub_delay(app, -0.1, tx);
                        })
                        .build(p),
                )
                .child(
                    Button::new("+0.1 s [X]")
                        .key("tr-delay-plus")
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App, tx: &mut Tx| {
                            crate::nudge_sub_delay(app, 0.1, tx);
                        })
                        .build(p),
                ),
        );
    } else if s.active_item.is_some() {
        body = body.child(note("Waiting for the player to list this title's tracks."));
    } else {
        body = body.child(note(
            "Start playing a title to switch audio or subtitle tracks.",
        ));
    }

    ModalPanel::new("track-dlg", "Tracks & dual subtitles", ModalWidth::Medium)
        .body(body)
        .button(
            Button::new("Done")
                .key("dlg-cancel")
                .on_press(close_dialog)
                .build(p),
        )
        .build(p)
}

type Shortcut = (&'static str, &'static str);

// Keep these in step with `on_key` and `player_key` in main.rs. The tests below compare every
// printable key.
const ANYWHERE: &[Shortcut] = &[
    ("Ctrl+K", "Command palette"),
    ("/", "Filter a library, or search"),
    ("?", "This sheet"),
    ("T", "Light / dark"),
    ("Esc Backspace", "Back one step"),
];
const BROWSE: &[Shortcut] = &[
    ("H J K L", "Move, as do the arrows"),
    ("H L", "Choose a hero or detail button"),
    ("Enter", "Open, or run the chosen button"),
    ("Space", "Play the selection, or pause"),
    ("V", "Show or hide Peek in a library"),
    ("L H", "Enter Peek from the grid's edge, and leave"),
    ("D", "Download"),
    ("Q", "Add to queue"),
    ("[ ]", "Previous / next season or Admin tab"),
    ("P", "Return to the player"),
    (",", "Settings"),
    ("Ctrl+B Ctrl+\\", "Show or hide the sidebar"),
];
const GO_TO: &[Shortcut] = &[
    ("G H", "Home"),
    ("G M", "Movies"),
    ("G S", "Shows"),
    ("G Y", "YouTube"),
    ("G Q", "Queue"),
    ("G D", "Downloads"),
    ("G P", "SyncPlay"),
    ("G A", "Admin"),
    ("G ,", "Settings"),
];
const CINEMA: &[Shortcut] = &[
    ("Space", "Play / pause"),
    ("Left Right H L", "Seek 10 seconds"),
    ("Shift+Left Shift+Right", "Seek 1 minute"),
    ("Up Down K J", "Volume up / down"),
    ("M", "Mute"),
    ("A", "Rewind one subtitle line"),
    ("S", "Skip the current segment"),
    ("Enter", "Play Up Next, skip, or show controls"),
    ("N", "Next in the queue or series"),
    (", .", "Step back / forward a frame"),
    ("[", "Mark clip start"),
    ("]", "End clip and send to Zipline"),
    ("Z X", "Subtitle delay -/+ 0.1 s"),
    ("F", "Toggle fullscreen"),
];
const PANELS: &[Shortcut] = &[
    ("U", "Tracks & subtitles"),
    ("O", "Audio output"),
    ("R", "Speed"),
    ("C", "Chapters"),
    ("H J K L", "Move in a panel, as do the arrows"),
    ("Enter", "Activate the focused control"),
    ("I", "Stats for Nerds"),
    ("P", "Picture in picture"),
    ("Esc", "Close the panel, then leave"),
];

type Section = (&'static str, &'static [Shortcut]);

/// Every heading, row and gap in the sheet is one line tall and the list scrolls by whole lines,
/// so neither edge can cut through a keycap.
const LINE: f32 = 22.0;
/// The sheet's margins, title and footer, with a few points to spare.
const SHORTCUTS_CHROME: f32 = 198.0;

thread_local! {
    /// Shortcuts remain below the fold. One sheet per UI thread.
    static MORE_BELOW: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// The two columns, each led by keys for where the viewer is.
fn shortcut_columns(in_player: bool) -> [Vec<Section>; 2] {
    let browse = ("Browsing", BROWSE);
    let go_to = ("Go to", GO_TO);
    let anywhere = ("Anywhere", ANYWHERE);
    let cinema = ("Cinema", CINEMA);
    let panels = ("Cinema panels", PANELS);
    if in_player {
        [vec![cinema, browse], vec![panels, anywhere, go_to]]
    } else {
        [vec![browse, cinema], vec![go_to, anywhere, panels]]
    }
}

/// Lines in a column: a heading per section, its rows, and a gap between sections.
fn column_lines(sections: &[Section]) -> usize {
    let rows: usize = sections.iter().map(|(_, entries)| entries.len() + 1).sum();
    rows + sections.len().saturating_sub(1)
}

fn shortcut_column(p: Paint, sections: &[Section]) -> El {
    let line = |key: String| {
        row()
            .key(key)
            .w_full()
            .h(LINE)
            .min_h(LINE)
            .center_y()
            .scroll_snap_align(ScrollSnapAlign::Start)
    };
    let mut column = col().grow(1.).flex_basis(0.).min_w(0.);
    for (at, (title, entries)) in sections.iter().enumerate() {
        let slug = title.to_lowercase().replace(' ', "-");
        if at > 0 {
            let rule = ornament::divider(p, &format!("shortcut-rule-{slug}"));
            column = column.child(line(format!("shortcut-gap-{slug}")).child(rule));
        }
        column = column.child(
            line(format!("shortcut-title-{slug}"))
                .child(p.section_label(title).key(format!("shortcut-label-{slug}"))),
        );
        for (i, (keys, label)) in entries.iter().enumerate() {
            let caps = keys.split_whitespace().map(|key| keycap(key, p));
            column = column.child(
                line(format!("shortcut-row-{slug}-{i}"))
                    .gap(8.)
                    .child(
                        text(*label)
                            .font(sans(12., 450., 16.))
                            .color(p.text())
                            .min_w(0.)
                            .grow(1.)
                            .truncate(),
                    )
                    .child(row().gap(3.).center_y().children(caps)),
            );
        }
    }
    column
}

fn shortcuts_panel(s: &App, p: Paint) -> El {
    let columns = shortcut_columns(s.route == Route::Player);
    let sections: usize = columns.iter().map(Vec::len).sum();
    let lines = columns.iter().map(|c| column_lines(c)).max().unwrap_or(0);
    let room = ((s.win_h - SHORTCUTS_CHROME) / LINE).floor().max(6.) as usize;
    let more = lines > room && MORE_BELOW.get();

    // Focusable, so Up, Down and Space scroll it.
    let body = col()
        .key("shortcuts-scroll")
        .w_full()
        .h(room.min(lines) as f32 * LINE)
        .scroll(ScrollSpec::default())
        .scroll_snap_type(ScrollSnapType::y_mandatory())
        .scroll_fade(ScrollFade::strength(if s.win_h < 620. { 3. } else { 16. }).linear())
        .on_scroll_tail_gap_if(1., |_: &mut App, more| MORE_BELOW.replace(more) != more)
        .focusable(true)
        .label("Shortcut list")
        .child(
            row()
                .key("shortcuts-columns")
                .w_full()
                .px(p.m.row_px)
                .gap(28.)
                .items_start()
                .children(columns.iter().map(|c| shortcut_column(p, c))),
        );
    let footer = if more {
        format!("{sections} sections · Scroll for more")
    } else {
        format!("{sections} sections")
    };
    ModalPanel::new("shortcuts-dlg", "Keyboard shortcuts", ModalWidth::Wide)
        .body(body)
        .footer_lead(
            text(footer)
                .key("shortcuts-footer")
                .font(num(12., 450., 16.))
                .color(p.muted()),
        )
        .button(
            Button::new("Done")
                .key("shortcuts-close")
                .on_press(close_dialog)
                .build(p),
        )
        .build(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::DaemonBridge;
    use crate::state::AdminTab;
    use rune::{AppSpec, Env, Key, KeyEvent, Mods, Runtime};
    use std::collections::BTreeSet;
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
            app.admin_forms.new_user_name = TextEdit::new(name);
            submit_user(&mut app, &mut Tx::default());
            assert!(matches!(app.dialog, Some(Dialog::CreateUser)));
            assert!(app.admin_forms.new_user_error.is_some());
            assert_eq!(app.admin_forms.new_user_name.text, name);
            assert!(requests.try_recv().is_err());
        }
        app.admin_forms.new_user_name = TextEdit::new("william");
        app.admin_forms.new_user_password = TextEdit::new("test password").secure();
        submit_user(&mut app, &mut Tx::default());
        assert!(
            matches!(requests.try_recv(),Ok(DaemonReq::AdminUserCreate{name,password}) if name=="william" && password=="test password")
        );
        assert!(app.admin_forms.new_user_password.text.is_empty());
        assert!(app.dialog.is_none());
    }

    #[test]
    fn key_requires_an_app_name_but_permits_internal_spaces() {
        let (mut app, requests) = fixture(Dialog::CreateApiKey);
        app.admin_forms.new_key_app = TextEdit::new("   ");
        submit_key(&mut app, &mut Tx::default());
        assert!(app.admin_forms.new_key_error.is_some());
        assert!(requests.try_recv().is_err());
        app.admin_forms.new_key_app = TextEdit::new("  test client ");
        submit_key(&mut app, &mut Tx::default());
        assert!(
            matches!(requests.try_recv(),Ok(DaemonReq::AdminApiKeyCreate(name)) if name=="test client")
        );
        assert!(app.dialog.is_none());
    }

    #[test]
    fn identify_explains_bad_input_and_keeps_it() {
        assert_eq!(identify_error("Dune", "", true), None);
        assert_eq!(identify_error("Dune", "2021", true), None);
        assert_eq!(identify_error("Dune", "20", false), None, "still typing");
        for (year, submitted) in [("20", true), ("20x", false), ("0999", false)] {
            assert_eq!(identify_error("Dune", year, submitted), Some(YEAR_ERROR));
        }
        assert_eq!(identify_error(" ", "", true), Some(NAME_ERROR));

        let (mut app, requests) = fixture(Dialog::Identify {
            item_id: "a".into(),
            item_type: "Movie".into(),
        });
        app.admin_forms.identify_query = TextEdit::new("Dune");
        app.admin_forms.identify_year = TextEdit::new("20");
        submit_search(&mut app, &mut Tx::default());
        assert!(requests.try_recv().is_err());
        assert_eq!(app.admin_forms.identify_year.text, "20");
        app.admin_forms.identify_year = TextEdit::new("2021");
        submit_search(&mut app, &mut Tx::default());
        assert!(matches!(
            requests.try_recv(),
            Ok(DaemonReq::AdminIdentifySearch { name, year: Some(2021), .. }) if name == "Dune"
        ));
        close_dialog(&mut app);
        assert!(app.admin_forms.identify_year.text.is_empty());
    }

    /// Jellyfin lists the sidecar first; mpv numbers it last. One embedded track is unknown.
    fn playing() -> (App, mpsc::Receiver<DaemonReq>) {
        let (mut app, requests) = fixture(Dialog::TrackPicker);
        let stream = |index, kind: &str, codec: &str, title: &str, is_external| MediaStream {
            index,
            stream_type: kind.into(),
            codec: codec.into(),
            display_title: title.into(),
            is_external,
            ..Default::default()
        };
        let track = |id, kind: &str, codec: &str, ff: Option<i32>, title: &str| MpvTrack {
            id,
            kind: kind.into(),
            codec: Some(codec.into()),
            ff_index: ff,
            external: ff.is_none(),
            title: Some(title.into()),
            ..Default::default()
        };
        app.active_item = Some(MediaItem {
            id: "e1".into(),
            streams: vec![
                stream(0, "Subtitle", "subrip", "English SRT", true),
                stream(1, "Video", "hevc", "", false),
                stream(2, "Audio", "flac", "Japanese", false),
                stream(3, "Subtitle", "ass", "Signs", false),
            ],
            ..Default::default()
        });
        app.playback = PlaybackSnapshot {
            active: true,
            item_id: Some("e1".into()),
            audio_index: Some(1),
            active_audio_jf_index: Some(2),
            tracks: vec![
                track(1, "video", "hevc", Some(0), ""),
                track(1, "audio", "flac", Some(1), ""),
                track(1, "sub", "ass", Some(2), "Signs"),
                track(2, "sub", "subrip", None, "English SRT"),
                track(3, "sub", "subrip", None, "Dropped in by hand"),
            ],
            ..Default::default()
        };
        (app, requests)
    }

    #[test]
    fn picker_uses_live_ids_not_jellyfin_order() {
        let (app, _) = playing();
        let item = app.active_item.as_ref().unwrap();
        let subs: Vec<_> = track_choices(item, &app.playback, "sub")
            .into_iter()
            .map(|t| (t.id, t.stream, t.title))
            .collect();
        assert_eq!(
            subs,
            [
                (1, Some(3), "Signs".to_owned()),
                (2, Some(0), "English SRT".to_owned()),
                (3, None, "Dropped in by hand".to_owned()),
            ]
        );
        // With no Jellyfin streams at all, the live list still stands.
        let bare = MediaItem::default();
        assert_eq!(track_choices(&bare, &app.playback, "sub").len(), 3);
    }

    #[test]
    fn track_choices_save_every_slot_once_and_only_when_known() {
        let (mut app, requests) = playing();
        let mut tx = Tx::default();
        let mut pick = |app: &mut App, item: &str, slot, track| {
            choose_track(app, item, slot, track, &mut tx);
            requests.try_iter().find_map(|r| match r {
                DaemonReq::SaveTrackOverride {
                    audio_index,
                    subtitle_index,
                    secondary_subtitle_index,
                    ..
                } => Some((audio_index, subtitle_index, secondary_subtitle_index)),
                _ => None,
            })
        };
        app.active_decision = Some(
            serde_json::from_value(serde_json::json!({
                "item_id": "e1", "series_id": null, "audio_index": 2, "subtitle_index": 3,
                "secondary_subtitle_index": null, "reason": "", "source": "", "confidence": 1.0,
                "stream_signature": ""
            }))
            .unwrap(),
        );
        let second = pick(&mut app, "e1", Slot::Second, Some((2, Some(0))));
        assert_eq!(second, Some((Some(2), Some(3), Some(0))));
        let audio = pick(&mut app, "e1", Slot::Audio, Some((1, Some(2))));
        assert_eq!(audio, second, "audio keeps both subtitles");
        assert_eq!(pick(&mut app, "e1", Slot::Subtitle, Some((3, None))), None);
        let swapped = pick(&mut app, "e1", Slot::Subtitle, Some((2, Some(0))));
        assert_eq!(swapped, Some((Some(2), Some(0), None)));
        let off = pick(&mut app, "e1", Slot::Subtitle, None);
        assert_eq!(off, Some((Some(2), None, None)));
        assert_eq!(pick(&mut app, "stale", Slot::Subtitle, None), None);
    }

    /// The single-character keys in `groups`.
    fn listed(groups: &[&[Shortcut]]) -> BTreeSet<char> {
        groups
            .iter()
            .flat_map(|g| g.iter())
            .flat_map(|(keys, _)| keys.split_whitespace())
            .filter_map(|key| match key {
                "Space" => Some(' '),
                _ if key.len() == 1 => key.to_lowercase().chars().next(),
                _ => None,
            })
            .collect()
    }

    /// Every printable key the app acts on in the state `prepare` sets up.
    fn handled(prepare: impl Fn(&mut App)) -> BTreeSet<char> {
        (' '..='~')
            .filter(|c| !c.is_ascii_uppercase())
            .filter(|c| {
                let mut app = App::new();
                app.playback.active = true;
                app.playback.item_id = Some("playing".into());
                prepare(&mut app);
                let ev = KeyEvent {
                    key: Key::Text(c.to_string()),
                    mods: Mods::default(),
                };
                crate::on_key(&mut app, &ev, &mut Tx::default())
            })
            .collect()
    }

    #[test]
    fn sheet_lists_exactly_the_keys_the_cinema_handles() {
        assert_eq!(
            handled(|app| app.route = Route::Player),
            listed(&[ANYWHERE, CINEMA, PANELS])
        );
    }

    #[test]
    fn sheet_lists_exactly_the_keys_browsing_handles() {
        let mut keys = handled(|app| {
            app.route = Route::Library("lib".into());
            let item = MediaItem {
                id: "m".into(),
                ..Default::default()
            };
            app.library_items.insert("lib".into(), vec![item]);
        });
        keys.extend(handled(|app| app.route = Route::Admin(AdminTab::Users)));
        let mut sheet = listed(&[ANYWHERE, BROWSE]);
        sheet.insert('g');
        assert_eq!(keys, sheet);
    }

    fn window(app: App, size: (f32, f32)) -> Runtime<App> {
        let spec = AppSpec {
            fonts: rune_ui::fonts::FONTS,
            families: rune_ui::fonts::FAMILIES,
            on_key: Some(crate::on_key),
            ..AppSpec::new("runefin-dialog-test", size, App::new, crate::view)
        };
        let mut rt = rune::App::new(spec).headless_runtime(size, Env::new(true, 1.0));
        rt.state = app;
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut Runtime<App>) {
        rt.update(|_, _| {});
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn enter(rt: &mut Runtime<App>, focus: &'static str) {
        rt.update(|_, tx| tx.focus(focus, true));
        settle(rt);
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        settle(rt);
    }

    #[test]
    fn enter_submits_from_either_user_field() {
        for field in ["new-user-name-input", "new-user-pass-input"] {
            let (mut app, requests) = fixture(Dialog::CreateUser);
            app.admin_forms.new_user_name = TextEdit::new("two words");
            app.admin_forms.new_user_password = TextEdit::new("secret").secure();
            let mut rt = window(app, (900.0, 700.0));
            enter(&mut rt, field);
            let f = &rt.state.admin_forms;
            assert!(f.new_user_error.is_some(), "{field}");
            assert_eq!(f.new_user_name.text, "two words");
            assert_eq!(f.new_user_password.text, "secret");
            rt.state.admin_forms.new_user_name = TextEdit::new("william");
            enter(&mut rt, field);
            assert!(rt.state.dialog.is_none(), "{field}");
            let created = requests
                .try_iter()
                .filter(|r| matches!(r, DaemonReq::AdminUserCreate { .. }))
                .count();
            assert_eq!(created, 1, "{field}");
        }
    }

    #[test]
    fn sheets_keep_their_height_and_fit_the_smallest_window() {
        let size = (760.0, 520.0);
        for (dialog, panel) in [
            (Dialog::CreateUser, "create-user-dlg"),
            (Dialog::CreateApiKey, "create-key-dlg"),
            (Dialog::TrackPicker, "track-dlg"),
            (Dialog::Shortcuts, "shortcuts-dlg"),
        ] {
            let (mut app, _requests) = playing();
            app.dialog = Some(dialog);
            let rt = window(app, size);
            let all = rt.elements();
            let rect = |key: &str| {
                all.iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("{key} is not mounted"))
                    .rect
            };
            let [x, y, w, h] = rect("runefin-dialog-carrier");
            assert!(h > 120.0, "{panel} collapsed to {h}");
            assert!(
                x >= 0.0 && y >= 0.0 && x + w <= size.0 && y + h <= size.1,
                "{panel}"
            );
            let [_, inner_y, _, inner_h] = rect(panel);
            assert!(
                inner_y + inner_h <= y + h + 0.5,
                "{panel} overflows its clip"
            );
        }
    }

    /// `(key, top, bottom)` of every shortcut line, and the viewport's own top and bottom.
    fn shortcut_lines(rt: &Runtime<App>) -> (Vec<(String, f32, f32)>, f32, f32) {
        let all = rt.elements();
        let span = |r: [f32; 4]| (r[1], r[1] + r[3]);
        let (top, bottom) = all
            .iter()
            .find(|e| e.key.as_deref() == Some("shortcuts-scroll"))
            .map(|e| span(e.rect))
            .expect("the list is mounted");
        let lines = all
            .iter()
            .filter_map(|e| {
                let key = e.key.as_deref()?;
                let line = ["shortcut-row-", "shortcut-title-"]
                    .iter()
                    .any(|prefix| key.starts_with(prefix));
                let (y0, y1) = span(e.rect);
                line.then(|| (key.to_owned(), y0, y1))
            })
            .collect();
        (lines, top, bottom)
    }

    fn shortcut_footer(rt: &Runtime<App>) -> String {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("shortcuts-footer"))
            .and_then(|e| e.text)
            .expect("the footer is mounted")
    }

    #[test]
    fn shortcuts_lead_with_the_route_and_never_slice_a_row() {
        let total: usize = [ANYWHERE, BROWSE, GO_TO, CINEMA, PANELS]
            .iter()
            .map(|entries| entries.len() + 1)
            .sum();
        for (route, first) in [
            (Route::Player, ["cinema", "cinema-panels"]),
            (Route::Home, ["browsing", "go-to"]),
        ] {
            for size in [(1440.0, 900.0), (760.0, 520.0)] {
                let (mut app, _requests) = playing();
                app.dialog = Some(Dialog::Shortcuts);
                app.route = route.clone();
                (app.win_w, app.win_h) = size;
                let mut rt = window(app, size);
                assert!(rt.duplicate_keys().is_empty(), "{:?}", rt.duplicate_keys());

                let (lines, top, _) = shortcut_lines(&rt);
                for slug in first {
                    let title = format!("shortcut-title-{slug}");
                    let y = lines.iter().find(|l| l.0 == title).expect("mounted").1;
                    assert!((y - top).abs() < 0.5, "{slug} opens at {y}, not {top}");
                }
                let roomy = size.1 > 800.0;
                assert_eq!(shortcut_footer(&rt).contains("Scroll for more"), !roomy);

                for offset in [0.0, 95.0, 10_000.0] {
                    rt.update(|_, tx| tx.scroll_to_y("shortcuts-scroll", offset));
                    settle(&mut rt);
                    let (lines, top, bottom) = shortcut_lines(&rt);
                    let whole = lines
                        .iter()
                        .filter(|(_, y0, y1)| *y0 >= top - 0.5 && *y1 <= bottom + 0.5)
                        .count();
                    for (key, y0, y1) in &lines {
                        let outside = *y1 <= top + 0.5 || *y0 >= bottom - 0.5;
                        let inside = *y0 >= top - 0.5 && *y1 <= bottom + 0.5;
                        assert!(inside || outside, "{key} is sliced at {offset} in {size:?}");
                    }
                    assert!(!roomy || whole == total, "{whole} of {total} lines show");
                }
                assert!(!shortcut_footer(&rt).contains("Scroll for more"));
            }
        }
    }

    /// Two focusable openers under the real overlay layer.
    fn openers(s: &App, cx: &mut rune::Cx<App>) -> El {
        cx.keyboard_focus_only();
        let p = crate::theme::paint_for(cx, s.theme, s.dark, s.density);
        let mut layer = Vec::new();
        mount(s, p, &mut layer);
        let opener = |key: &str| el().key(key.to_owned()).size(80.0, 30.0).focusable(true);
        let page = col()
            .child(opener("admin-new-user"))
            .child(opener("other-opener"));
        rune_kit::root(page, layer)
    }

    #[test]
    fn escape_returns_focus_to_new_user_and_other_sheets_to_their_opener() {
        for (dialog, expected) in [
            (Dialog::CreateUser, "admin-new-user"),
            (Dialog::CreateApiKey, "other-opener"),
            (Dialog::AudioOutput, "other-opener"),
            (Dialog::TrackPicker, "other-opener"),
            (Dialog::Shortcuts, "other-opener"),
        ] {
            let name = format!("{dialog:?}");
            let (mut app, _requests) = playing();
            app.dialog = None;
            let size = (900.0, 700.0);
            let spec = AppSpec {
                fonts: rune_ui::fonts::FONTS,
                families: rune_ui::fonts::FAMILIES,
                ..AppSpec::new("runefin-focus-test", size, App::new, openers)
            };
            let mut rt = rune::App::new(spec).headless_runtime(size, Env::new(true, 1.0));
            rt.state = app;
            settle(&mut rt);
            rt.update(|_, tx| tx.focus("other-opener", true));
            settle(&mut rt);
            rt.update(|app, _| app.dialog = Some(dialog));
            settle(&mut rt);
            rt.key(KeyEvent {
                key: Key::Escape,
                mods: Mods::default(),
            });
            settle(&mut rt);
            assert!(rt.state.dialog.is_none(), "{name} stayed open");
            let focused = rt.elements().into_iter().find(|e| e.focused);
            assert_eq!(
                focused.and_then(|e| e.key).as_deref(),
                Some(expected),
                "{name}"
            );
        }
    }
}
