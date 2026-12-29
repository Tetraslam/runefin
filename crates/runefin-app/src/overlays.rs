use std::collections::{BTreeMap, BTreeSet};

use rune::{
    Cursor, El, Key, KeyEvent, ScrollFade, ScrollSnapAlign, ScrollSnapType, ScrollSpec, Spring,
    SurfaceFit, TextEdit, Tx, TxHandler, col, el, icon, row, spacer, text,
};
use rune_ui::{
    Button, ButtonSize, ButtonTone, ListRow, MODAL, ModalPanel, ModalWidth, Paint, TextField,
    field_error, icons, modal, motion, ornament,
};

use runefin_core::TrackMap;
use runefin_core::models::{
    MediaItem, MediaStream, MpvTrack, PlaybackSnapshot, SeerrDetail, SeerrProfileOption,
    SeerrSeason,
};
use runefin_player::PlayerCmd;

use crate::client::DaemonReq;
use crate::state::{App, Dialog, Route, seerr_allowed_seasons};
use crate::theme::{SHEET_RADIUS, floating_sheet, hint_pair, keycap, num, sans, serif};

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
        Dialog::SeerrRequest { .. } => (seerr_request_panel(s, p), SEERR_WIDTH),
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

// ---- Seerr request sheet ----

const SEERR_WIDTH: f32 = 560.0;
const SEERR_HEADER_H: f32 = 104.0;
const SEERR_PROFILE_H: f32 = 64.0;
const SEERR_TOOLBAR_H: f32 = 40.0;
const SEERR_ROW_H: f32 = 48.0;
const SEERR_MESSAGE_H: f32 = 48.0;
const SEERR_FOOTER_H: f32 = 64.0;
const SEERR_CAP_DESKTOP: f32 = 640.0;
const SEERR_CAP_COMPACT: f32 = 472.0;

const KEY_CANCEL: &str = "seerr-cancel";
const KEY_SUBMIT: &str = "seerr-request-submit";
const KEY_BULK: &str = "seerr-bulk-toggle";
const KEY_DETAIL_RETRY: &str = "seerr-detail-retry";
const KEY_PROFILES_RETRY: &str = "seerr-profiles-retry";
const KEY_STATUS_RETRY: &str = "seerr-status-retry";
const KEY_SEASON_REFRESH: &str = "seerr-season-refresh";
const KEY_SEASONS_SCROLL: &str = "seerr-seasons-scroll";

fn set_seerr_focus(tx: &mut Tx, key: impl Into<String>, ring: bool) {
    let key = key.into();
    if ring {
        tx.scroll_into_view(key.clone());
    }
    tx.focus(key, ring);
}

fn sheet_kind(media_type: &str) -> Option<&'static str> {
    match media_type.trim().to_ascii_lowercase().as_str() {
        "movie" => Some("movie"),
        "tv" => Some("tv"),
        _ => None,
    }
}

fn sheet_dialog(s: &App) -> Option<(&'static str, i64)> {
    let Some(Dialog::SeerrRequest {
        media_type,
        tmdb_id,
    }) = &s.dialog
    else {
        return None;
    };
    if *tmdb_id <= 0 {
        return None;
    }
    sheet_kind(media_type).map(|kind| (kind, *tmdb_id))
}

fn sheet_detail(s: &App) -> Option<&SeerrDetail> {
    let (kind, tmdb_id) = sheet_dialog(s)?;
    s.seerr_sheet
        .detail
        .as_ref()
        .filter(|d| d.id == tmdb_id && sheet_kind(&d.media_type) == Some(kind))
}

fn profile_key(p: &SeerrProfileOption) -> String {
    format!("seerr-profile-{}-{}", p.server_id, p.profile_id)
}

fn season_key(n: i32) -> String {
    format!("seerr-season-{n}")
}

fn initial_profile_key(s: &App) -> Option<String> {
    let sheet = &s.seerr_sheet;
    sheet
        .profile()
        .or_else(|| sheet.profiles.first())
        .map(profile_key)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PillTone {
    Emerald,
    Amber,
    Muted,
    Danger,
}

/// Opaque stock and ink from the documented Seerr status pairs, so pills stay legible over paper
/// and obsidian regardless of the poster behind them.
fn pill_colors(p: Paint, tone: PillTone) -> (rune::Color, rune::Color) {
    let (ink, stock) = match tone {
        PillTone::Emerald => (0x82d9ae, 0x18644a),
        PillTone::Amber => (0xe5a95e, 0x9f4d18),
        PillTone::Muted => (0x9e9a91, 0x5a554d),
        PillTone::Danger => (0xffaca0, 0x953728),
    };
    let (ink, stock) = if p.dark() {
        (ink, 0x222226)
    } else {
        (stock, 0xf4f1ea)
    };
    (rune::Color::srgb(ink), rune::Color::srgb(stock))
}

fn seerr_badge(p: Paint, key: impl Into<String>, label: &str, tone: PillTone) -> El {
    let key = key.into();
    let (ink, stock) = pill_colors(p, tone);
    let text_key = format!("{key}-text");
    row()
        .key(key)
        .h(18.0)
        .px(6.0)
        .radius(5.0)
        .center_y()
        .fill(stock)
        .border(p.hair, p.spec.border)
        .role("status")
        .label(label.to_owned())
        .child(
            text(label.to_owned())
                .key(text_key)
                .font(num(10.5, 600.0, 14.0))
                .color(ink),
        )
}

fn detail_status(detail: &SeerrDetail) -> (&'static str, PillTone) {
    if !matches!(detail.media_status, None | Some(1..=5))
        || detail
            .requests
            .iter()
            .any(|r| !(1..=5).contains(&r.request_status))
        || (detail.media_type.eq_ignore_ascii_case("tv") && show_uncertain(detail))
    {
        return ("Status unavailable", PillTone::Danger);
    }
    let pending = detail.requests.iter().any(|r| r.request_status == 1);
    let approved = detail.requests.iter().any(|r| r.request_status == 2);
    let completed = detail.requests.iter().any(|r| r.request_status == 5);
    let declined = detail.requests.iter().any(|r| r.request_status == 3);
    let failed = detail.requests.iter().any(|r| r.request_status == 4);
    match detail.media_status {
        Some(5) => ("Available", PillTone::Emerald),
        Some(4) => ("Partially available", PillTone::Amber),
        Some(3) => ("Processing", PillTone::Amber),
        Some(2) => ("Pending", PillTone::Amber),
        Some(1) | None => {
            if pending && approved {
                return ("Status unavailable", PillTone::Danger);
            }
            if approved {
                return ("Requested", PillTone::Amber);
            }
            if pending {
                return ("Pending approval", PillTone::Amber);
            }
            if completed {
                return ("Status unavailable", PillTone::Danger);
            }
            let series = detail.media_type.eq_ignore_ascii_case("tv");
            if series {
                let regular: Vec<_> = detail
                    .seasons
                    .iter()
                    .filter(|s| s.season_number >= 1)
                    .collect();
                if !regular.is_empty() && regular.iter().all(|s| s.media_status == Some(5)) {
                    return ("Available", PillTone::Emerald);
                }
                if regular.iter().any(|s| s.media_status == Some(5)) {
                    return ("Partially available", PillTone::Amber);
                }
            }
            if detail.jellyfin_media_id.is_some() && !series {
                return ("Available", PillTone::Emerald);
            }
            if declined {
                ("Declined", PillTone::Danger)
            } else if failed {
                ("Failed", PillTone::Danger)
            } else {
                ("Not requested", PillTone::Muted)
            }
        }
        Some(_) => ("Status unavailable", PillTone::Danger),
    }
}

struct StatusIssue {
    text: &'static str,
    strong: bool,
}

/// What the account/status read says about submitting. Unknown or errored status keeps a Retry
/// beside the header rather than leaving the sheet as a dead end.
fn status_issue(s: &App) -> Option<StatusIssue> {
    if s.discover.status_error.is_some() {
        return Some(StatusIssue {
            text: "Could not read Seerr status.",
            strong: true,
        });
    }
    match &s.discover.status {
        None => Some(StatusIssue {
            text: "Checking Seerr status…",
            strong: false,
        }),
        Some(st) if !st.active && !st.configured => Some(StatusIssue {
            text: "Seerr is not configured.",
            strong: true,
        }),
        Some(st) if !st.active => Some(StatusIssue {
            text: "Seerr is unavailable.",
            strong: true,
        }),
        Some(st) if st.seerr_user_id.is_none() => Some(StatusIssue {
            text: "Link your Jellyfin user to a Seerr account to request this title.",
            strong: true,
        }),
        Some(_) => None,
    }
}

fn show_uncertain(detail: &SeerrDetail) -> bool {
    !matches!(detail.media_status, None | Some(1..=5))
        || detail
            .requests
            .iter()
            .any(|r| !(1..=5).contains(&r.request_status))
        || detail
            .requests
            .iter()
            .any(|r| matches!(r.request_status, 1 | 2) && r.seasons.is_empty())
        || (matches!(detail.media_status, Some(2 | 3 | 5))
            && detail
                .seasons
                .iter()
                .all(|s| s.season_number < 1 || s.media_status.is_none())
            && !detail
                .requests
                .iter()
                .any(|r| matches!(r.request_status, 1 | 2)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowStatus {
    Available,
    Processing,
    Pending,
    Partial,
    Missing,
    Unavailable,
}

impl RowStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Available => "Available",
            Self::Processing => "Processing",
            Self::Pending => "Pending",
            Self::Partial => "Partially available",
            Self::Missing => "Not requested",
            Self::Unavailable => "Status unavailable",
        }
    }

    fn tone(self) -> PillTone {
        match self {
            Self::Available => PillTone::Emerald,
            Self::Processing | Self::Pending | Self::Partial => PillTone::Amber,
            Self::Missing => PillTone::Muted,
            Self::Unavailable => PillTone::Danger,
        }
    }
}

struct SeasonRow {
    number: i32,
    status: RowStatus,
    line: String,
}

fn season_year(raw: Option<&str>) -> Option<String> {
    let value = raw?.trim();
    let head = value.get(..4)?;
    if !head.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i32 = head.parse().ok()?;
    (1888..=2100).contains(&year).then(|| head.to_owned())
}

fn season_line(season: &SeerrSeason) -> String {
    let mut parts = vec![format!("Season {}", season.season_number)];
    if season.episode_count > 0 {
        parts.push(format!("{} eps", season.episode_count));
    }
    if let Some(year) = season_year(season.air_date.as_deref()) {
        parts.push(year);
    }
    parts.join(" · ")
}

fn classify_season(
    detail: &SeerrDetail,
    season: &SeerrSeason,
    number: i32,
    duplicate: bool,
    global_uncertain: bool,
) -> RowStatus {
    if global_uncertain || duplicate {
        return RowStatus::Unavailable;
    }
    let media = season.media_status;
    if !matches!(media, None | Some(1..=5)) {
        return RowStatus::Unavailable;
    }
    let pending = detail
        .requests
        .iter()
        .any(|r| r.request_status == 1 && r.seasons.contains(&number));
    let approved = detail
        .requests
        .iter()
        .any(|r| r.request_status == 2 && r.seasons.contains(&number));
    let completed = detail
        .requests
        .iter()
        .any(|r| r.request_status == 5 && r.seasons.contains(&number));
    if media == Some(5) {
        return RowStatus::Available;
    }
    if pending && approved {
        return RowStatus::Unavailable;
    }
    if media == Some(3) || approved {
        return RowStatus::Processing;
    }
    if media == Some(2) || pending {
        return RowStatus::Pending;
    }
    if media == Some(4) {
        return RowStatus::Partial;
    }
    if completed {
        return RowStatus::Unavailable;
    }
    RowStatus::Missing
}

fn season_rows(detail: &SeerrDetail) -> Vec<SeasonRow> {
    let allowed = seerr_allowed_seasons(detail);
    let global_uncertain = show_uncertain(detail);
    let mut numbers = BTreeMap::new();
    for season in &detail.seasons {
        if season.season_number >= 1 {
            numbers
                .entry(season.season_number)
                .and_modify(|(_, duplicate)| *duplicate = true)
                .or_insert((season, false));
        }
    }
    numbers
        .into_iter()
        .map(|(number, (season, duplicate))| {
            let mut status = classify_season(detail, season, number, duplicate, global_uncertain);
            if allowed.contains(&number) {
                status = RowStatus::Missing;
            } else if status == RowStatus::Missing {
                status = RowStatus::Unavailable;
            }
            SeasonRow {
                number,
                status,
                line: season_line(season),
            }
        })
        .collect()
}

fn sheet_in_flight(s: &App) -> bool {
    let Some((kind, tmdb_id)) = sheet_dialog(s) else {
        return false;
    };
    s.seerr_sheet.submitting
        || s.discover
            .pending_requests
            .contains(&(kind.to_string(), tmdb_id))
}

fn bulk_enabled(s: &App) -> bool {
    sheet_dialog(s).is_some_and(|(kind, _)| kind == "tv")
        && !sheet_in_flight(s)
        && sheet_detail(s).is_some()
        && !s.seerr_sheet.allowed_seasons().is_empty()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MsgTone {
    Muted,
    Warning,
    Danger,
}

struct SheetMessage {
    text: String,
    tone: MsgTone,
    retry: Option<(&'static str, &'static str)>,
}

fn sheet_message(s: &App) -> Option<SheetMessage> {
    let (kind, _) = sheet_dialog(s)?;
    let sheet = &s.seerr_sheet;
    let detail = sheet_detail(s);
    let Some(detail) = detail else {
        let issue = status_issue(s)?;
        return if issue.strong {
            Some(SheetMessage {
                text: issue.text.into(),
                tone: MsgTone::Warning,
                retry: None,
            })
        } else {
            None
        };
    };
    if let Some(error) = &sheet.error {
        return Some(SheetMessage {
            text: error.clone(),
            tone: MsgTone::Danger,
            retry: None,
        });
    }
    if let Some(issue) = status_issue(s)
        && issue.strong
    {
        return Some(SheetMessage {
            text: issue.text.into(),
            tone: MsgTone::Warning,
            retry: None,
        });
    }
    if let Some(error) = sheet
        .profiles_error
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        return Some(SheetMessage {
            text: format!("Quality profiles are unavailable. {error}"),
            tone: MsgTone::Warning,
            retry: Some((KEY_PROFILES_RETRY, "Retry")),
        });
    }
    if sheet.profiles.is_empty() {
        return Some(SheetMessage {
            text: "No quality profiles are available.".into(),
            tone: MsgTone::Warning,
            retry: Some((KEY_PROFILES_RETRY, "Retry")),
        });
    }
    if sheet.profile().is_none() {
        return Some(SheetMessage {
            text: "Choose a quality profile.".into(),
            tone: MsgTone::Muted,
            retry: None,
        });
    }
    if kind == "movie" {
        if detail.media_status == Some(5) || detail.jellyfin_media_id.is_some() {
            return Some(SheetMessage {
                text: "This movie is already available.".into(),
                tone: MsgTone::Muted,
                retry: None,
            });
        }
        if !matches!(detail.media_status, None | Some(1))
            || detail
                .requests
                .iter()
                .any(|r| !matches!(r.request_status, 3..=5))
        {
            return Some(SheetMessage {
                text: "This movie is already requested.".into(),
                tone: MsgTone::Muted,
                retry: None,
            });
        }
        return None;
    }

    let allowed = sheet.allowed_seasons();
    let rows = season_rows(detail);
    if rows.is_empty() {
        return Some(SheetMessage {
            text: "No regular seasons are listed for this series.".into(),
            tone: MsgTone::Muted,
            retry: None,
        });
    }
    let uncertain = rows.iter().any(|row| row.status == RowStatus::Unavailable);
    if allowed.is_empty() && (uncertain || show_uncertain(detail)) {
        return Some(SheetMessage {
            text: "Season availability is uncertain. Refresh before requesting.".into(),
            tone: MsgTone::Warning,
            retry: Some((KEY_SEASON_REFRESH, "Refresh")),
        });
    }
    if allowed.is_empty() {
        return Some(SheetMessage {
            text: "All regular seasons are already in your library or requested".into(),
            tone: MsgTone::Muted,
            retry: None,
        });
    }
    let chosen: BTreeSet<i32> = sheet
        .selected_seasons
        .iter()
        .copied()
        .filter(|n| *n > 0 && allowed.contains(n))
        .collect();
    if chosen.len() != sheet.selected_seasons.len() {
        return Some(SheetMessage {
            text: "Some selected seasons are no longer available.".into(),
            tone: MsgTone::Warning,
            retry: Some((KEY_SEASON_REFRESH, "Refresh")),
        });
    }
    if chosen.is_empty() {
        return Some(SheetMessage {
            text: "Select a season".into(),
            tone: MsgTone::Muted,
            retry: None,
        });
    }
    None
}

fn message_retry_key(s: &App) -> Option<&'static str> {
    sheet_message(s).and_then(|m| m.retry.map(|(key, _)| key))
}

fn detail_retry_visible(s: &App) -> bool {
    sheet_detail(s).is_none() && s.seerr_sheet.error.is_some()
}

fn can_submit(s: &App) -> bool {
    let Some((kind, _)) = sheet_dialog(s) else {
        return false;
    };
    let sheet = &s.seerr_sheet;
    if sheet_in_flight(s) {
        return false;
    }
    let Some(detail) = sheet_detail(s) else {
        return false;
    };
    if sheet.profiles_error.is_some()
        || sheet
            .profile()
            .filter(|p| p.server_id >= 0 && p.profile_id > 0)
            .is_none()
    {
        return false;
    }
    if status_issue(s).is_some() {
        return false;
    }
    if kind == "movie" {
        if detail.media_status == Some(5) || detail.jellyfin_media_id.is_some() {
            return false;
        }
        if !matches!(detail.media_status, None | Some(1))
            || detail
                .requests
                .iter()
                .any(|r| !matches!(r.request_status, 3..=5))
        {
            return false;
        }
        true
    } else {
        let allowed = seerr_allowed_seasons(detail);
        let chosen: BTreeSet<i32> = sheet
            .selected_seasons
            .iter()
            .copied()
            .filter(|n| *n > 0 && allowed.contains(n))
            .collect();
        !chosen.is_empty() && chosen.len() == sheet.selected_seasons.len()
    }
}

fn focus_order(s: &App) -> Vec<String> {
    let mut order = Vec::new();
    if let Some(detail) = sheet_detail(s) {
        for profile in &s.seerr_sheet.profiles {
            order.push(profile_key(profile));
        }
        if sheet_dialog(s).is_some_and(|(kind, _)| kind == "tv") {
            if bulk_enabled(s) {
                order.push(KEY_BULK.into());
            }
            for row in season_rows(detail) {
                order.push(season_key(row.number));
            }
        }
    }
    if detail_retry_visible(s) {
        order.push(KEY_DETAIL_RETRY.into());
    }
    if status_issue(s).is_some() {
        order.push(KEY_STATUS_RETRY.into());
    }
    if let Some(key) = message_retry_key(s) {
        order.push(key.into());
    }
    order.push(KEY_CANCEL.into());
    if can_submit(s) {
        order.push(KEY_SUBMIT.into());
    }
    order
}

fn initial_focus_key(s: &App) -> String {
    if let Some(key) = initial_profile_key(s) {
        return key;
    }
    if detail_retry_visible(s) {
        return KEY_DETAIL_RETRY.into();
    }
    if let Some(key) = message_retry_key(s) {
        return key.into();
    }
    KEY_CANCEL.into()
}

fn retry_sheet(app: &mut App, tx: &mut Tx, key: &'static str) {
    match key {
        KEY_DETAIL_RETRY => {
            app.seerr_sheet.error = None;
            app.refresh_seerr_sheet_detail();
            set_seerr_focus(tx, KEY_CANCEL, true);
        }
        KEY_PROFILES_RETRY => {
            app.refresh_seerr_sheet_detail();
            set_seerr_focus(tx, KEY_PROFILES_RETRY, true);
        }
        KEY_STATUS_RETRY => {
            // A previous linked status may be stale. Only a successful read clears the error.
            app.send(DaemonReq::FetchSeerrStatus);
            let key = initial_profile_key(app).unwrap_or_else(|| KEY_CANCEL.into());
            set_seerr_focus(tx, key, true);
        }
        KEY_SEASON_REFRESH => {
            app.refresh_seerr_sheet_detail();
            set_seerr_focus(tx, KEY_SEASON_REFRESH, true);
        }
        _ => {}
    }
}

fn submit_sheet(app: &mut App, tx: &mut Tx) {
    if can_submit(app) {
        app.submit_seerr_request(tx);
    }
}

fn bulk_toggle(app: &mut App, tx: &mut Tx) {
    if sheet_in_flight(app) || !bulk_enabled(app) {
        return;
    }
    let allowed = app.seerr_sheet.allowed_seasons();
    if allowed.is_empty() {
        return;
    }
    if allowed
        .iter()
        .all(|n| app.seerr_sheet.selected_seasons.contains(n))
    {
        app.seerr_sheet.selected_seasons.clear();
    } else {
        app.seerr_sheet.selected_seasons = allowed;
    }
    set_seerr_focus(tx, KEY_BULK, tx.by_keys());
}

/// Matches `Ctrl+Enter` / `Cmd+Enter` across Linux (where Rune sets both `ctrl` and `cmd`)
/// and macOS (`cmd` alone), rejecting shifted or alt-modified chords.
pub(crate) fn is_seerr_submit_chord(ev: &KeyEvent) -> bool {
    ev.key == Key::Enter && (ev.mods.ctrl || ev.mods.cmd) && !ev.mods.alt && !ev.mods.shift
}

pub(crate) fn submit_seerr_sheet(app: &mut App, tx: &mut Tx) {
    submit_sheet(app, tx);
}

fn sheet_key_event(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if is_seerr_submit_chord(ev) {
        if !tx.key_repeat() {
            submit_sheet(app, tx);
        }
        return true;
    }
    let plain = !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt;
    if !plain || ev.key == Key::Escape {
        return false;
    }
    let letter = match &ev.key {
        Key::Text(t) => {
            let mut chars = t.chars();
            match chars.next() {
                Some(c) if chars.next().is_none() => Some(if ev.mods.shift {
                    c
                } else {
                    c.to_ascii_lowercase()
                }),
                _ => None,
            }
        }
        _ => None,
    };
    let directional = matches!(ev.key, Key::Up | Key::Down | Key::Left | Key::Right)
        || matches!(letter, Some('h' | 'j' | 'k' | 'l'));
    if tx.key_repeat() && !directional {
        return true;
    }
    let current = tx.focused().map(str::to_owned);

    if ev.key == Key::Tab {
        let order = focus_order(app);
        if order.is_empty() {
            return true;
        }
        let index = current.and_then(|key| order.iter().position(|k| *k == key));
        let next = match index {
            Some(i) if ev.mods.shift => (i + order.len() - 1) % order.len(),
            Some(i) => (i + 1) % order.len(),
            None if ev.mods.shift => order.len() - 1,
            None => 0,
        };
        set_seerr_focus(tx, order[next].clone(), true);
        return true;
    }

    let is_up = ev.key == Key::Up || letter == Some('k');
    let is_down = ev.key == Key::Down || letter == Some('j');
    let is_left = ev.key == Key::Left || letter == Some('h');
    let is_right = ev.key == Key::Right || letter == Some('l');

    let profiles: Vec<(String, i32, i32)> = app
        .seerr_sheet
        .profiles
        .iter()
        .map(|p| (profile_key(p), p.server_id, p.profile_id))
        .collect();
    let rows = sheet_detail(app).map(season_rows).unwrap_or_default();
    let season_number = current
        .as_deref()
        .and_then(|key| key.strip_prefix("seerr-season-"))
        .and_then(|n| n.parse::<i32>().ok());

    if is_left || is_right {
        let Some(key) = current.as_deref() else {
            return true;
        };
        let Some(index) = profiles.iter().position(|p| p.0 == key) else {
            return true;
        };
        let next = if is_left {
            index.saturating_sub(1)
        } else {
            (index + 1).min(profiles.len() - 1)
        };
        if next != index && !sheet_in_flight(app) {
            let (key, server_id, profile_id) = profiles[next].clone();
            app.seerr_sheet.select_profile(server_id, profile_id);
            set_seerr_focus(tx, key, true);
        }
        return true;
    }

    if is_up || is_down {
        let Some(number) = season_number else {
            if is_down && let Some(first) = rows.first() {
                let key = season_key(first.number);
                set_seerr_focus(tx, key, true);
            }
            return true;
        };
        let Some(index) = rows.iter().position(|row| row.number == number) else {
            return true;
        };
        let next = if is_up {
            index.saturating_sub(1)
        } else {
            (index + 1).min(rows.len() - 1)
        };
        if next != index {
            let key = season_key(rows[next].number);
            set_seerr_focus(tx, key, true);
        }
        return true;
    }

    let is_space = letter == Some(' ');
    let is_enter = ev.key == Key::Enter;
    if !is_space && !is_enter {
        return false;
    }

    let Some(key) = current else {
        return true;
    };
    if key == KEY_CANCEL {
        close_dialog(app);
        return true;
    }
    if matches!(
        key.as_str(),
        KEY_DETAIL_RETRY | KEY_PROFILES_RETRY | KEY_STATUS_RETRY | KEY_SEASON_REFRESH
    ) {
        let retry = match key.as_str() {
            KEY_DETAIL_RETRY => KEY_DETAIL_RETRY,
            KEY_PROFILES_RETRY => KEY_PROFILES_RETRY,
            KEY_STATUS_RETRY => KEY_STATUS_RETRY,
            _ => KEY_SEASON_REFRESH,
        };
        retry_sheet(app, tx, retry);
        return true;
    }
    if key == KEY_SUBMIT {
        submit_sheet(app, tx);
        return true;
    }
    if key == KEY_BULK {
        bulk_toggle(app, tx);
    } else if let Some(number) = season_number {
        let allowed = app.seerr_sheet.allowed_seasons();
        if allowed.contains(&number) && !sheet_in_flight(app) {
            app.seerr_sheet.toggle_season(number);
        }
    } else if let Some((_, server_id, profile_id)) = profiles.iter().find(|p| p.0 == key)
        && !sheet_in_flight(app)
    {
        app.seerr_sheet.select_profile(*server_id, *profile_id);
    }
    true
}

fn seerr_request_panel(s: &App, p: Paint) -> El {
    let Some((kind, tmdb_id)) = sheet_dialog(s) else {
        return col().key("seerr-request-dlg");
    };
    let tv = kind == "tv";
    let detail = sheet_detail(s);
    let compact = s.win_h < 620.0;
    let cap = if compact {
        SEERR_CAP_COMPACT
    } else {
        SEERR_CAP_DESKTOP
    };
    let max_h = (cap - 2.0 * p.hair).max(0.0);
    let full_title = detail
        .map(|d| d.title.trim().to_owned())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| {
            if tv {
                "Series request".into()
            } else {
                "Movie request".into()
            }
        });
    let identity_key = format!("seerr-sheet-{kind}-{tmdb_id}");
    let marker = el()
        .key(identity_key)
        .absolute(0.0, 0.0)
        .size(0.0, 0.0)
        .a11y_hidden()
        .on_mount(|app: &mut App, tx: &mut Tx| set_seerr_focus(tx, initial_focus_key(app), true));

    let mut panel = col()
        .key("seerr-request-dlg")
        .role("dialog")
        .label(full_title)
        .w_full()
        .max_h(max_h)
        .min_h(0.0)
        .shrink()
        .preserve_focus_on_press(true)
        .on_key(sheet_key_event)
        .child(marker)
        .child(seerr_header(s, p, kind, detail));

    let message = sheet_message(s);
    if let Some(det) = detail {
        panel = panel.child(seerr_profile_section(s, p));
        if tv {
            let rows = season_rows(det);
            let visible = if compact { 3 } else { 6 };
            panel = panel.child(seerr_seasons_toolbar(s, p, rows.len()));
            if !rows.is_empty() {
                let viewport_h = rows.len().min(visible) as f32 * SEERR_ROW_H;
                panel = panel.child(seerr_seasons_viewport(s, p, &rows, viewport_h));
                let mut notes = Vec::new();
                if rows.len() > visible {
                    notes.push("↑ ↓ Scroll seasons");
                }
                if rows.len() > s.seerr_sheet.allowed_seasons().len() {
                    notes.push("Available, partial and in-progress seasons are locked.");
                }
                if !notes.is_empty() && message.is_none() {
                    panel = panel.child(
                        row().w_full().h(28.).px(20.).center_y().child(
                            text(notes.join("    ·    "))
                                .font(sans(11.5, 450., 16.))
                                .color(p.muted()),
                        ),
                    );
                }
            }
        }
    } else {
        panel = panel.child(seerr_detail_state_body(s, p));
    }
    if let Some(message) = message {
        panel = panel.child(seerr_message_slot(message, p));
    }
    panel.child(seerr_footer(s, p))
}

fn seerr_poster(s: &App, p: Paint, detail: Option<&SeerrDetail>) -> El {
    let frame = col()
        .key("seerr-poster")
        .w(48.0)
        .h(72.0)
        .min_w(48.0)
        .radius(6.0)
        .fill(p.spec.bg_card)
        .border(p.hair, p.spec.border);
    if let Some(detail) = detail {
        let raw = detail.poster_path.as_deref();
        if let Some(img) = s
            .get_seerr_art(raw, "w185")
            .or_else(|| s.get_seerr_art(raw, "w342"))
        {
            return frame.clip_rounded(6.0).child(
                el().absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .clip_rounded(6.0)
                    .child(
                        el().absolute(0.0, 0.0)
                            .w_full()
                            .h_full()
                            .pixels_fit(img.pixels(), SurfaceFit::Fill),
                    ),
            );
        }
    }
    let initial = detail
        .and_then(|d| d.title.trim().chars().next())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "S".into());
    frame.child(
        col().w_full().h_full().center().child(
            text(initial)
                .font(serif(20.0, 600.0, 24.0))
                .color(p.muted()),
        ),
    )
}

fn seerr_header(s: &App, p: Paint, kind: &'static str, detail: Option<&SeerrDetail>) -> El {
    let fallback = if s.seerr_sheet.error.is_some() {
        "Request via Seerr"
    } else {
        "Loading title…"
    };
    let title = detail
        .map(|d| d.title.trim().to_owned())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| fallback.into());
    let mut facts_row = row().w_full().gap(8.0).center_y().flex_wrap();
    if let Some(detail) = detail {
        let mut facts = Vec::new();
        if let Some(year) = detail
            .year
            .as_deref()
            .map(str::trim)
            .filter(|year| !year.is_empty())
        {
            facts.push(year.to_owned());
        }
        facts.push(if kind == "tv" { "Series" } else { "Movie" }.into());
        if let Some(rating) = detail.vote_average.filter(|r| r.is_finite() && *r > 0.0) {
            facts.push(format!("★ {rating:.1}"));
        }
        facts_row = facts_row
            .child(
                text(facts.join(" · "))
                    .key("seerr-facts")
                    .font(num(12.5, 500.0, 17.0))
                    .color(p.muted()),
            )
            .child({
                let (label, tone) = detail_status(detail);
                seerr_badge(p, "seerr-status-pill", label, tone)
            });
    }
    if status_issue(s).is_some() {
        facts_row = facts_row.child(
            Button::new("Retry")
                .key(KEY_STATUS_RETRY)
                .label("Retry Seerr status")
                .size(ButtonSize::Small)
                .on_press(|app: &mut App, tx: &mut Tx| retry_sheet(app, tx, KEY_STATUS_RETRY))
                .build(p),
        );
    }
    row()
        .key("seerr-header")
        .w_full()
        .h(SEERR_HEADER_H)
        .px(20.0)
        .gap(14.0)
        .center_y()
        .child(seerr_poster(s, p, detail))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(6.0)
                .child(
                    text(title)
                        .key("seerr-title")
                        .font(serif(20.0, 600.0, 25.0))
                        .color(p.text())
                        .wrap()
                        .max_lines(2),
                )
                .child(facts_row),
        )
}

fn seerr_profile_section(s: &App, p: Paint) -> El {
    let sheet = &s.seerr_sheet;
    let mut label = row().w_full().gap(12.).center_y().child(
        text("Quality profile")
            .key("seerr-profile-label")
            .font(sans(11.5, 500.0, 15.0))
            .color(p.text()),
    );
    let mut hints = Vec::new();
    for profile in &sheet.profiles {
        let name = profile.name.trim();
        if name.eq_ignore_ascii_case("Standard") {
            hints.push(if profile.is_default {
                "Standard: 1080p (default)"
            } else {
                "Standard: 1080p"
            });
        } else if name.eq_ignore_ascii_case("Cinema") {
            hints.push("Cinema: 4K / remux");
        }
    }
    hints.dedup();
    if !hints.is_empty() {
        label = label.child(
            text(hints.join("  ·  "))
                .font(sans(11.5, 450., 15.))
                .color(p.muted())
                .truncate(),
        );
    }
    let section = || {
        col()
            .key("seerr-profile-section")
            .w_full()
            .h(SEERR_PROFILE_H)
            .px(20.0)
            .gap(4.0)
            .center_y()
    };
    if sheet.profiles.is_empty() {
        let copy = if sheet.profiles_error.is_some() {
            "Profiles unavailable"
        } else {
            "No quality profiles available"
        };
        return section().child(label).child(
            text(copy)
                .key("seerr-profiles-empty")
                .font(sans(12.5, 500.0, 17.0))
                .color(p.muted()),
        );
    }
    let marker = el()
        .key("seerr-profile-focus-init")
        .absolute(0.0, 0.0)
        .size(0.0, 0.0)
        .a11y_hidden()
        .on_mount(|app: &mut App, tx: &mut Tx| {
            if let Some(key) = initial_profile_key(app) {
                set_seerr_focus(tx, key, true);
            }
        });
    let mut pills = row().h(34.0).gap(8.0).center_y();
    for profile in &sheet.profiles {
        let selected = sheet.server_id == Some(profile.server_id)
            && sheet.profile_id == Some(profile.profile_id);
        let key = profile_key(profile);
        let name = {
            let trimmed = profile.name.trim();
            if trimmed.is_empty() {
                "Unnamed profile".to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        let said = format!(
            "{name}{}{}",
            if profile.is_default {
                " · default"
            } else {
                ""
            },
            if selected { ", selected" } else { "" }
        );
        let server_id = profile.server_id;
        let profile_id = profile.profile_id;
        let is_default = profile.is_default;
        let press_key = key.clone();
        let mut pill = row()
            .key(key)
            .h(28.0)
            .px(11.0)
            .gap(6.0)
            .radius(14.0)
            .center_y()
            .role("radio")
            .label(said)
            .checked(selected)
            .a11y_selected(selected)
            .focusable(true)
            .keyboard_focus_only()
            .cursor(Cursor::Pointer)
            .focus_ring(2.0, -2.0, p.spec.accent)
            .fill(if selected {
                p.spec.accent.alpha(if p.dark() { 0.18 } else { 0.12 })
            } else {
                rune::Color::TRANSPARENT
            })
            .border(
                1.0,
                if selected {
                    p.spec.accent
                } else {
                    p.spec.border
                },
            )
            .hover_fill(p.spec.ink.alpha(0.06))
            .child(text(name).font(sans(12.5, 550.0, 16.0)).color(p.text()));
        if is_default {
            pill = pill.child(
                text("default")
                    .font(num(10.0, 600.0, 13.0))
                    .color(p.muted()),
            );
        }
        let pill = pill.on_press(move |app: &mut App, tx: &mut Tx| {
            if !sheet_in_flight(app) {
                app.seerr_sheet.select_profile(server_id, profile_id);
            }
            set_seerr_focus(tx, press_key.clone(), tx.by_keys());
        });
        pills = pills.child(pill);
    }
    section().child(marker).child(label).child(
        el().key("seerr-profile-scroll")
            .w_full()
            .h(34.0)
            .scroll_x()
            .scroll_x_wheel(true)
            .child(pills),
    )
}

fn seerr_seasons_toolbar(s: &App, p: Paint, total: usize) -> El {
    let sheet = &s.seerr_sheet;
    let allowed = sheet.allowed_seasons();
    let eligible = allowed.len();
    let selected = sheet
        .selected_seasons
        .iter()
        .filter(|n| allowed.contains(n))
        .count();
    let all_selected = eligible > 0 && allowed.iter().all(|n| sheet.selected_seasons.contains(n));
    let label = if all_selected {
        "Clear"
    } else {
        "Select all missing"
    };
    let button = Button::new(label)
        .key(KEY_BULK)
        .size(ButtonSize::Small)
        .disabled(!bulk_enabled(s))
        .on_press(bulk_toggle)
        .build(p);
    row()
        .key("seerr-seasons-toolbar")
        .w_full()
        .h(SEERR_TOOLBAR_H)
        .px(20.0)
        .gap(10.0)
        .center_y()
        .child(p.section_label("Seasons").key("seerr-seasons-label"))
        .child(
            text(if total > eligible {
                format!("{selected} missing selected · {total} total")
            } else {
                format!("{selected} of {eligible} selected")
            })
            .key("seerr-selected-count")
            .font(num(11.5, 500.0, 15.0))
            .color(p.muted()),
        )
        .child(spacer())
        .child(button)
}

fn seerr_seasons_viewport(s: &App, p: Paint, rows: &[SeasonRow], viewport_h: f32) -> El {
    let sheet = &s.seerr_sheet;
    let allowed = sheet.allowed_seasons();
    let mut list = col().key("seerr-seasons-list").w_full().px(12.0);
    for row in rows {
        let selectable = row.status == RowStatus::Missing && allowed.contains(&row.number);
        let selected = selectable && sheet.selected_seasons.contains(&row.number);
        list = list.child(seerr_season_row(p, row, selectable, selected));
    }
    col()
        .key(KEY_SEASONS_SCROLL)
        .w_full()
        .h(viewport_h)
        .scroll(ScrollSpec::default())
        .scroll_fade(ScrollFade::strength(3.0).linear())
        .child(list)
}

fn seerr_season_row(p: Paint, info: &SeasonRow, selectable: bool, selected: bool) -> El {
    let key = season_key(info.number);
    let number = info.number;
    let press_key = key.clone();
    let status = info.status;
    let line = info.line.clone();
    let (emerald_ink, _) = pill_colors(p, PillTone::Emerald);
    let indicator = if selectable {
        let mut checked = row()
            .key(format!("{key}-check"))
            .size(18.0, 18.0)
            .radius(4.0)
            .center()
            .border(1.5, if selected { p.spec.accent } else { p.muted() })
            .fill(if selected {
                p.spec.accent
            } else {
                rune::Color::TRANSPARENT
            });
        if selected {
            checked = checked.child(icon(&icons::CHECK, 12.0).color(p.accent_on()).a11y_hidden());
        }
        checked
    } else if status == RowStatus::Available {
        row()
            .key(format!("{key}-check"))
            .size(18.0, 18.0)
            .radius(4.0)
            .center()
            .border(1.5, emerald_ink)
            .child(icon(&icons::CHECK, 12.0).color(emerald_ink).a11y_hidden())
    } else {
        row()
            .key(format!("{key}-lock"))
            .size(18.0, 18.0)
            .center()
            .child(icon(&icons::LOCK, 12.0).color(p.muted()).a11y_hidden())
    };
    let mut el = row()
        .key(key)
        .w_full()
        .h(SEERR_ROW_H)
        .px(10.0)
        .gap(10.0)
        .center_y()
        .radius(6.0)
        .role(if selectable { "checkbox" } else { "listitem" })
        .label(format!("{line} · {}", status.label()))
        .focusable(true)
        .keyboard_focus_only()
        .focus_ring(2.0, -2.0, p.spec.accent)
        .hover_fill(p.spec.ink.alpha(0.055))
        .on_press(move |app: &mut App, tx: &mut Tx| {
            if selectable && !sheet_in_flight(app) {
                app.seerr_sheet.toggle_season(number);
            }
            set_seerr_focus(tx, press_key.clone(), tx.by_keys());
        })
        .child(indicator)
        .child(
            text(line)
                .key(format!("{}-label", season_key(number)))
                .font(sans(13.0, 550.0, 18.0))
                .color(p.text())
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(seerr_badge(
            p,
            format!("{}-status", season_key(number)),
            status.label(),
            status.tone(),
        ));
    if selectable {
        el = el.checked(selected).a11y_selected(selected);
    }
    el
}

fn seerr_detail_state_body(s: &App, p: Paint) -> El {
    if let Some(error) = &s.seerr_sheet.error {
        col()
            .key("seerr-detail-error")
            .w_full()
            .h(180.0)
            .px(20.0)
            .gap(10.0)
            .center_y()
            .child(
                text("Could not load title details.")
                    .font(sans(13.5, 600.0, 19.0))
                    .color(p.text()),
            )
            .child(
                text(error.clone())
                    .key("seerr-error-copy")
                    .font(sans(12.5, 450.0, 17.0))
                    .color(p.danger())
                    .wrap()
                    .max_lines(2),
            )
            .child(
                Button::new("Retry")
                    .key(KEY_DETAIL_RETRY)
                    .label("Retry loading title details")
                    .size(ButtonSize::Small)
                    .on_press(|app: &mut App, tx: &mut Tx| retry_sheet(app, tx, KEY_DETAIL_RETRY))
                    .build(p),
            )
    } else {
        col()
            .key("seerr-detail-loading")
            .w_full()
            .h(180.0)
            .px(20.0)
            .center_y()
            .child(
                text("Loading title details…")
                    .key("seerr-loading-copy")
                    .font(sans(13.0, 500.0, 19.0))
                    .color(p.muted()),
            )
    }
}

fn seerr_message_slot(message: SheetMessage, p: Paint) -> El {
    let mut slot = row()
        .key("seerr-message")
        .w_full()
        .h(SEERR_MESSAGE_H)
        .px(20.0)
        .gap(10.0)
        .center_y();
    let ink = match message.tone {
        MsgTone::Muted => p.muted(),
        MsgTone::Warning => p.warning(),
        MsgTone::Danger => p.danger(),
    };
    slot = slot.child(
        text(message.text)
            .key("seerr-message-text")
            .font(sans(12.5, 500.0, 17.0))
            .color(ink)
            .grow(1.0)
            .min_w(0.0)
            .wrap()
            .max_lines(2),
    );
    if let Some((key, label)) = message.retry {
        let say = match key {
            KEY_PROFILES_RETRY => "Retry loading quality profiles",
            KEY_SEASON_REFRESH => "Refresh season availability",
            KEY_DETAIL_RETRY => "Retry loading title details",
            KEY_STATUS_RETRY => "Retry Seerr status",
            _ => label,
        };
        slot = slot.child(
            Button::new(label)
                .key(key)
                .label(say)
                .size(ButtonSize::Small)
                .on_press(move |app: &mut App, tx: &mut Tx| retry_sheet(app, tx, key))
                .build(p),
        );
    }
    slot
}

fn seerr_footer(s: &App, p: Paint) -> El {
    let sheet = &s.seerr_sheet;
    let kind = sheet_dialog(s).map(|(kind, _)| kind).unwrap_or("movie");
    let in_flight = sheet_in_flight(s);
    let label = if in_flight {
        "Requesting…".to_owned()
    } else if kind == "movie" {
        "Request movie".to_owned()
    } else {
        let allowed = sheet.allowed_seasons();
        let count = sheet
            .selected_seasons
            .iter()
            .filter(|n| allowed.contains(n))
            .count();
        if count == 1 {
            "Request 1 season".to_owned()
        } else {
            format!("Request {count} seasons")
        }
    };
    let submit = Button::new(label)
        .key(KEY_SUBMIT)
        .tone(ButtonTone::Primary)
        .disabled(in_flight || !can_submit(s))
        .on_press(submit_sheet)
        .build(p);
    let cancel = Button::new("Cancel")
        .key(KEY_CANCEL)
        .on_press(close_dialog)
        .build(p);
    col()
        .key("seerr-footer")
        .w_full()
        .h(SEERR_FOOTER_H)
        .child(p.divider())
        .child(
            row()
                .w_full()
                .grow(1.0)
                .px(20.0)
                .gap(10.0)
                .center_y()
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(8.0)
                        .center_y()
                        .child(hint_pair("Space", "toggle", p))
                        .child(hint_pair("Ctrl+Enter", "request", p)),
                )
                .child(cancel)
                .child(submit),
        )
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
    ("/", "Filter a library, or search Discover"),
    ("?", "This sheet"),
    ("T", "Light / dark"),
    ("Esc Backspace", "Back one step"),
];
const BROWSE: &[Shortcut] = &[
    ("H J K L", "Move, as do the arrows"),
    ("H L", "Choose a hero or detail button"),
    ("Enter", "Open, or run the chosen button"),
    ("Space", "Play the selection, or pause"),
    ("V", "Show or hide Peek in Library or Discover"),
    ("F", "Toggle favorite"),
    ("L H", "Enter Peek from the grid's edge, and leave"),
    ("D", "Download"),
    ("Q", "Add to queue"),
    ("[ ]", "Switch season or tab"),
    ("P", "Return to the player"),
    (",", "Settings"),
    ("Ctrl+B Ctrl+\\", "Show or hide the sidebar"),
];
const GO_TO: &[Shortcut] = &[
    ("G H", "Home"),
    ("G R", "Discover"),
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
    ("Backspace", "Undo the last skip"),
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
    ("V", "Video settings"),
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

fn shortcut_column(p: Paint, sections: &[Section], discover: bool) -> El {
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
            let (keys, label) = match (discover, *title, *keys) {
                (true, "Browsing", "Space") => ("Space", "Play or review a request"),
                (true, "Browsing", "D") => ("PgUp PgDn", "Scroll Peek"),
                (true, "Browsing", "Q") => ("Esc", "Back from Peek"),
                (true, "Browsing", "L H") => ("L H", "Choose an action"),
                _ => (*keys, *label),
            };
            let caps = keys.split_whitespace().map(|key| keycap(key, p));
            column = column.child(
                line(format!("shortcut-row-{slug}-{i}"))
                    .gap(8.)
                    .child(
                        text(label)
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
                .children(
                    columns
                        .iter()
                        .map(|c| shortcut_column(p, c, s.route == Route::Discover)),
                ),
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

    use runefin_core::models::{SeerrRequestSummary, SeerrStatus};

    fn seerr_profile(
        server_id: i32,
        profile_id: i32,
        name: &str,
        is_default: bool,
    ) -> SeerrProfileOption {
        SeerrProfileOption {
            server_id,
            profile_id,
            name: name.into(),
            is_default,
            ..Default::default()
        }
    }

    fn seerr_season(n: i32, status: Option<i32>) -> SeerrSeason {
        SeerrSeason {
            season_number: n,
            name: format!("Season {n}"),
            episode_count: 8,
            air_date: Some("2022-02-18".into()),
            media_status: status,
        }
    }

    fn seerr_request_summary(id: i64, status: i32, seasons: Vec<i32>) -> SeerrRequestSummary {
        SeerrRequestSummary {
            id,
            request_status: status,
            seasons,
            ..Default::default()
        }
    }

    fn seerr_sheet_app(
        kind: &str,
        tmdb_id: i64,
        detail: SeerrDetail,
        profiles: Vec<SeerrProfileOption>,
        selected: BTreeSet<i32>,
    ) -> (App, mpsc::Receiver<DaemonReq>) {
        let (mut app, requests) = fixture(Dialog::SeerrRequest {
            media_type: kind.into(),
            tmdb_id,
        });
        app.discover.status = Some(SeerrStatus {
            configured: true,
            active: true,
            seerr_user_id: Some(1),
            ..Default::default()
        });
        let sheet = &mut app.seerr_sheet;
        sheet.open = true;
        sheet.seeded = true;
        sheet.detail = Some(detail);
        sheet.profiles = profiles;
        let defaults: Vec<_> = sheet.profiles.iter().filter(|p| p.is_default).collect();
        if defaults.len() == 1 {
            sheet.server_id = Some(defaults[0].server_id);
            sheet.profile_id = Some(defaults[0].profile_id);
        }
        sheet.selected_seasons = selected;
        (app, requests)
    }

    fn movie_detail(id: i64) -> SeerrDetail {
        SeerrDetail {
            id,
            media_type: "movie".into(),
            title: "Dune".into(),
            year: Some("2021".into()),
            vote_average: Some(8.0),
            media_status: Some(1),
            ..Default::default()
        }
    }

    fn movie_profiles() -> Vec<SeerrProfileOption> {
        vec![
            seerr_profile(0, 8, "Standard", true),
            seerr_profile(0, 9, "Cinema", false),
        ]
    }

    fn mixed_tv_detail() -> SeerrDetail {
        SeerrDetail {
            id: 1399,
            media_type: "tv".into(),
            title: "Severance".into(),
            year: Some("2022".into()),
            vote_average: Some(8.7),
            media_status: Some(4),
            seasons: vec![
                seerr_season(0, Some(5)),
                seerr_season(1, Some(5)),
                seerr_season(2, Some(1)),
                seerr_season(3, Some(1)),
                seerr_season(4, Some(1)),
                seerr_season(5, None),
                seerr_season(6, Some(4)),
                seerr_season(7, Some(1)),
            ],
            requests: vec![
                seerr_request_summary(2, 2, vec![2]),
                seerr_request_summary(1, 1, vec![3]),
                seerr_request_summary(3, 3, vec![7]),
            ],
            ..Default::default()
        }
    }

    fn long_tv_detail(id: i64) -> SeerrDetail {
        SeerrDetail {
            id,
            media_type: "tv".into(),
            title: "The Long Archive".into(),
            year: Some("2024".into()),
            media_status: None,
            seasons: (1..=12).map(|n| seerr_season(n, Some(1))).collect(),
            ..Default::default()
        }
    }

    fn text_of(rt: &Runtime<App>, key: &str) -> String {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.text.or(e.label))
            .unwrap_or_else(|| panic!("{key} is not mounted"))
    }

    fn label_of(rt: &Runtime<App>, key: &str) -> String {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.label)
            .unwrap_or_else(|| panic!("{key} is not mounted"))
    }

    fn focused_key(rt: &Runtime<App>) -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.focused)
            .and_then(|e| e.key)
    }

    fn press(rt: &mut Runtime<App>, key: Key) {
        rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        settle(rt);
    }

    #[test]
    fn seerr_movie_sheet_starts_on_the_default_profile_and_uses_the_chosen_one() {
        let (mut app, requests) = seerr_sheet_app(
            "movie",
            11,
            movie_detail(11),
            movie_profiles(),
            BTreeSet::new(),
        );
        (app.win_w, app.win_h) = (900.0, 700.0);
        let mut rt = window(app, (900.0, 700.0));
        assert!(rt.duplicate_keys().is_empty(), "{:?}", rt.duplicate_keys());
        assert_eq!(label_of(&rt, "seerr-request-dlg"), "Dune");
        assert_eq!(text_of(&rt, "seerr-title"), "Dune");
        assert!(text_of(&rt, "seerr-facts").contains("2021 · Movie · ★ 8.0"));
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("seerr-profile-0-8"),
            "starts on the default profile"
        );
        assert_eq!(label_of(&rt, "seerr-request-submit"), "Request movie");
        assert!(
            !rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("seerr-message"))
        );

        press(&mut rt, Key::Right);
        assert_eq!(rt.state.seerr_sheet.server_id, Some(0));
        assert_eq!(rt.state.seerr_sheet.profile_id, Some(9));
        assert_eq!(focused_key(&rt).as_deref(), Some("seerr-profile-0-9"));

        press(&mut rt, Key::Enter);
        assert!(!rt.state.seerr_sheet.submitting);
        press(&mut rt, Key::Tab);
        press(&mut rt, Key::Tab);
        assert_eq!(focused_key(&rt).as_deref(), Some(KEY_SUBMIT));
        press(&mut rt, Key::Enter);
        let posted: Vec<_> = requests
            .try_iter()
            .filter_map(|req| match req {
                DaemonReq::SeerrSubmitRequest { req, .. } => Some(req),
                _ => None,
            })
            .collect();
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0].media_type, "movie");
        assert_eq!(posted[0].tmdb_id, 11);
        assert_eq!(posted[0].seasons, None);
        assert_eq!(posted[0].profile_id, Some(9));
        assert_eq!(posted[0].server_id, Some(0));
        assert!(rt.state.seerr_sheet.submitting);
        assert_eq!(label_of(&rt, "seerr-request-submit"), "Requesting…");
    }

    #[test]
    fn seerr_tv_sheet_excludes_specials_and_marks_partial_seasons() {
        let allowed = BTreeSet::from([4, 5, 7]);
        let (mut app, _requests) = seerr_sheet_app(
            "tv",
            1399,
            mixed_tv_detail(),
            vec![seerr_profile(0, 8, "Standard", true)],
            allowed.clone(),
        );
        (app.win_w, app.win_h) = (900.0, 700.0);
        let mut rt = window(app, (900.0, 700.0));
        assert!(rt.duplicate_keys().is_empty(), "{:?}", rt.duplicate_keys());
        assert!(
            !rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("seerr-season-0")),
            "specials never become a row"
        );
        assert_eq!(text_of(&rt, "seerr-season-1-status-text"), "Available");
        assert_eq!(text_of(&rt, "seerr-season-2-status-text"), "Processing");
        assert_eq!(text_of(&rt, "seerr-season-3-status-text"), "Pending");
        assert_eq!(
            text_of(&rt, "seerr-season-6-status-text"),
            "Partially available"
        );
        assert_eq!(text_of(&rt, "seerr-season-4-status-text"), "Not requested");
        assert_eq!(text_of(&rt, "seerr-season-7-status-text"), "Not requested");
        assert_eq!(
            text_of(&rt, "seerr-season-4-label"),
            "Season 4 · 8 eps · 2022"
        );
        assert_eq!(label_of(&rt, "seerr-request-submit"), "Request 3 seasons");
        assert_eq!(
            text_of(&rt, "seerr-selected-count"),
            "3 missing selected · 7 total"
        );
        assert_eq!(text_of(&rt, "seerr-bulk-toggle"), "Clear");

        rt.click("seerr-bulk-toggle");
        settle(&mut rt);
        assert!(rt.state.seerr_sheet.selected_seasons.is_empty());
        assert_eq!(label_of(&rt, "seerr-request-submit"), "Request 0 seasons");
        assert!(
            rt.elements()
                .iter()
                .find(|e| e.key.as_deref() == Some("seerr-request-submit"))
                .is_some_and(|e| e.disabled)
        );
        assert_eq!(text_of(&rt, "seerr-message-text"), "Select a season");
        assert_eq!(text_of(&rt, "seerr-bulk-toggle"), "Select all missing");

        rt.click("seerr-bulk-toggle");
        settle(&mut rt);
        assert_eq!(rt.state.seerr_sheet.selected_seasons, allowed);
        assert_eq!(label_of(&rt, "seerr-request-submit"), "Request 3 seasons");

        // Locked rows stay readable but do not toggle.
        rt.click("seerr-season-1");
        settle(&mut rt);
        assert_eq!(rt.state.seerr_sheet.selected_seasons, allowed);
        rt.click("seerr-season-4");
        settle(&mut rt);
        assert_eq!(
            rt.state.seerr_sheet.selected_seasons,
            BTreeSet::from([5, 7])
        );
        assert_eq!(label_of(&rt, "seerr-request-submit"), "Request 2 seasons");
    }

    #[test]
    fn seerr_tv_twelve_seasons_fit_and_reveal_the_focused_row() {
        let profiles = vec![seerr_profile(0, 8, "Standard", true)];
        let selected: BTreeSet<i32> = (1..=12).collect();
        for (size, visible_rows, cap) in
            [((760.0, 520.0), 3.0, 472.0), ((1440.0, 900.0), 6.0, 640.0)]
        {
            let (mut app, _requests) = seerr_sheet_app(
                "tv",
                55,
                long_tv_detail(55),
                profiles.clone(),
                selected.clone(),
            );
            (app.win_w, app.win_h) = size;
            let mut rt = window(app, size);
            assert!(rt.duplicate_keys().is_empty(), "{:?}", rt.duplicate_keys());
            let rect = |rt: &Runtime<App>, key: &str| {
                rt.elements()
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("{key} is not mounted"))
                    .rect
            };
            let [x, y, w, h] = rect(&rt, "runefin-dialog-carrier");
            assert!(x >= 0.0 && y >= 0.0 && x + w <= size.0 && y + h <= size.1);
            assert!(h <= cap + 0.5, "carrier {h} exceeds cap {cap} at {size:?}");
            let [_, panel_y, _, panel_h] = rect(&rt, "seerr-request-dlg");
            assert!(
                panel_y + panel_h <= y + h + 0.5,
                "panel overflows its clip at {size:?}"
            );
            let [_, _, _, footer_h] = rect(&rt, "seerr-footer");
            assert!((footer_h - 64.0).abs() <= 0.5, "footer {footer_h}");
            let [_, _, _, submit_h] = rect(&rt, "seerr-request-submit");
            assert!(submit_h > 0.0);
            let vp = rect(&rt, "seerr-seasons-scroll");
            assert!(
                (vp[3] - visible_rows * 48.0).abs() <= 1.0,
                "viewport {vp:?} at {size:?}"
            );
            let first = rect(&rt, "seerr-season-1");
            assert!((first[3] - 48.0).abs() <= 0.5, "row height {}", first[3]);
            assert!(first[1] >= vp[1] - 0.5);
            assert!(first[1] + first[3] <= vp[1] + vp[3] + 0.5);
            let last = rect(&rt, "seerr-season-12");
            assert!(
                last[1] >= vp[1] + vp[3] - 0.5,
                "last row should start below the fold at {size:?}"
            );

            assert_eq!(focused_key(&rt).as_deref(), Some("seerr-profile-0-8"));
            press(&mut rt, Key::Tab);
            assert_eq!(focused_key(&rt).as_deref(), Some(KEY_BULK));
            press(&mut rt, Key::Tab);
            assert_eq!(focused_key(&rt).as_deref(), Some("seerr-season-1"));
            for _ in 0..11 {
                rt.key(KeyEvent {
                    key: Key::Down,
                    mods: Mods::default(),
                });
            }
            settle(&mut rt);
            assert_eq!(focused_key(&rt).as_deref(), Some("seerr-season-12"));
            let last = rect(&rt, "seerr-season-12");
            assert!(
                last[1] >= vp[1] - 0.5 && last[1] + last[3] <= vp[1] + vp[3] + 0.5,
                "focused row {last:?} is not visible in {vp:?} at {size:?}"
            );
            let [_, _, _, panel_h] = rect(&rt, "seerr-request-dlg");
            assert!(panel_h <= h + 0.5);
            press(&mut rt, Key::Enter);
            assert!(!rt.state.seerr_sheet.selected_seasons.contains(&12));
            assert!(!rt.state.seerr_sheet.submitting);
        }
    }

    #[test]
    fn seerr_sheet_retries_reads_without_posting_or_losing_the_draft() {
        let (mut app, requests) = seerr_sheet_app(
            "tv",
            1399,
            mixed_tv_detail(),
            movie_profiles(),
            BTreeSet::from([7]),
        );
        app.seerr_sheet.select_profile(0, 9);
        app.seerr_sheet.profiles_error = Some("Could not reach Seerr".into());
        let mut rt = window(app, (760., 520.));
        assert!(!can_submit(&rt.state));
        rt.click(KEY_PROFILES_RETRY);
        settle(&mut rt);
        assert!(matches!(
            requests.try_recv(),
            Ok(DaemonReq::FetchSeerrDetail { tmdb_id: 1399, .. })
        ));
        rt.update(|app, _| {
            app.seerr_sheet.profiles_error = None;
            app.discover.status_error = Some("Offline".into());
        });
        settle(&mut rt);
        rt.click(KEY_STATUS_RETRY);
        settle(&mut rt);
        assert!(matches!(
            requests.try_recv(),
            Ok(DaemonReq::FetchSeerrStatus)
        ));
        assert!(!can_submit(&rt.state));
        rt.update(|app, _| {
            app.discover.status_error = None;
            app.seerr_sheet.error = Some("409 Conflict".into());
        });
        settle(&mut rt);
        assert_eq!(text_of(&rt, "seerr-message-text"), "409 Conflict");
        assert_eq!(rt.state.seerr_sheet.selected_seasons, BTreeSet::from([7]));
        assert_eq!(rt.state.seerr_sheet.profile_id, Some(9));
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn seerr_sheet_single_flights_enter_and_click_while_pending_or_submitting() {
        let (mut app, requests) = seerr_sheet_app(
            "movie",
            11,
            movie_detail(11),
            movie_profiles(),
            BTreeSet::new(),
        );
        (app.win_w, app.win_h) = (900.0, 700.0);
        let mut rt = window(app, (900.0, 700.0));
        let posted = |requests: &mpsc::Receiver<DaemonReq>| {
            requests
                .try_iter()
                .filter(|r| matches!(r, DaemonReq::SeerrSubmitRequest { .. }))
                .count()
        };

        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods {
                ctrl: true,
                ..Default::default()
            },
        });
        settle(&mut rt);
        assert_eq!(posted(&requests), 1);
        assert!(rt.state.seerr_sheet.submitting);
        assert!(
            rt.elements()
                .iter()
                .find(|e| e.key.as_deref() == Some("seerr-request-submit"))
                .is_some_and(|e| e.disabled)
        );
        assert_eq!(label_of(&rt, "seerr-request-submit"), "Requesting…");

        // Held Enter and pointer clicks while submitting dispatch nothing.
        press(&mut rt, Key::Enter);
        assert_eq!(posted(&requests), 0);
        rt.click("seerr-request-submit");
        settle(&mut rt);
        assert_eq!(posted(&requests), 0);

        // A reopened sheet with only the reservation (no local submitting flag) still blocks.
        rt.update(|app, _| app.seerr_sheet.submitting = false);
        settle(&mut rt);
        assert!(
            rt.state
                .discover
                .pending_requests
                .contains(&("movie".into(), 11))
        );
        assert_eq!(label_of(&rt, "seerr-request-submit"), "Requesting…");
        press(&mut rt, Key::Enter);
        assert_eq!(posted(&requests), 0);
        rt.click("seerr-request-submit");
        settle(&mut rt);
        assert_eq!(posted(&requests), 0);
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

        // TV with a long season list: the tallest sheet must still fit the compact window.
        let selected: BTreeSet<i32> = (1..=12).collect();
        let (mut app, _requests) = seerr_sheet_app(
            "tv",
            55,
            long_tv_detail(55),
            vec![seerr_profile(0, 8, "Standard", true)],
            selected,
        );
        (app.win_w, app.win_h) = size;
        let rt = window(app, size);
        let all = rt.elements();
        let rect = |key: &str| {
            all.iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("{key} is not mounted"))
                .rect
        };
        let [x, y, w, h] = rect("runefin-dialog-carrier");
        assert!(h > 120.0, "seerr-request-dlg collapsed to {h}");
        assert!(x >= 0.0 && y >= 0.0 && x + w <= size.0 && y + h <= size.1);
        let [_, inner_y, _, inner_h] = rect("seerr-request-dlg");
        assert!(inner_y + inner_h <= y + h + 0.5);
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
            (
                Dialog::SeerrRequest {
                    media_type: "movie".into(),
                    tmdb_id: 11,
                },
                "other-opener",
            ),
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

    #[test]
    fn seerr_sheet_linux_ctrl_enter_submits_from_focused_profile() {
        let (mut app, requests) = fixture(Dialog::SeerrRequest {
            media_type: "movie".into(),
            tmdb_id: 149,
        });
        app.discover.status = Some(SeerrStatus {
            configured: true,
            active: true,
            version: Some("3.4.1".into()),
            source: Some(runefin_core::models::SeerrAuthSource::JellyfinEnhanced),
            seerr_user_id: Some(1),
            error: None,
        });
        app.seerr_sheet.open = true;
        app.seerr_sheet.detail = Some(runefin_core::models::SeerrDetail {
            id: 149,
            media_type: "movie".into(),
            title: "Akira".into(),
            year: Some("1988".into()),
            media_status: Some(1),
            ..Default::default()
        });
        app.seerr_sheet.profiles = vec![runefin_core::models::SeerrProfileOption {
            server_id: 0,
            profile_id: 8,
            name: "Standard".into(),
            root_folder: None,
            is_default: true,
            is_4k: false,
        }];
        app.seerr_sheet.server_id = Some(0);
        app.seerr_sheet.profile_id = Some(8);
        app.seerr_sheet.seeded = true;

        let mut rt = window(app, (960.0, 700.0));
        // Real Linux Ctrl+Enter in Rune sets both `ctrl` and `cmd`.
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods {
                ctrl: true,
                cmd: true,
                ..Mods::default()
            },
        });
        settle(&mut rt);

        let submitted = requests.try_iter().any(|r| {
            matches!(
                r,
                DaemonReq::SeerrSubmitRequest { req, .. }
                    if req.media_type == "movie" && req.tmdb_id == 149 && req.profile_id == Some(8)
            )
        });
        assert!(
            submitted,
            "Linux Ctrl+Enter (ctrl+cmd) must submit the Seerr request sheet"
        );
    }
}
