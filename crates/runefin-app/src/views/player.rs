use std::f32::consts::PI;
use std::time::Duration;

use rune::tok::{TextStyle, motion};
use rune::{
    Color, Cursor, Drag, El, Icon, Phase, ScrollSpec, SurfaceFit, Tx, col, el, icon, row, spacer,
    text,
};

static ICON_ENTER_FULLSCREEN: Icon = Icon {
    name: "rf-enter-fullscreen",
    view: 24.0,
    body: r#"<path d="M4 9V5a1 1 0 0 1 1-1h4M20 9V5a1 1 0 0 0-1-1h-4M4 15v4a1 1 0 0 0 1 1h4M20 15v4a1 1 0 0 1-1 1h-4" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

static ICON_EXIT_FULLSCREEN: Icon = Icon {
    name: "rf-exit-fullscreen",
    view: 24.0,
    body: r#"<path d="M9 4v4a1 1 0 0 1-1 1H4M15 4v4a1 1 0 0 0 1 1h4M9 20v-4a1 1 0 0 0-1-1H4M15 20v-4a1 1 0 0 1 1-1h4" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

static ICON_PIP: Icon = Icon {
    name: "rf-pip",
    view: 24.0,
    body: r#"<rect x="3" y="5" width="18" height="14" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.8"/><rect x="12" y="11" width="6.5" height="5" rx="1.2" fill="currentColor"/>"#,
};

static ICON_STATS: Icon = Icon {
    name: "rf-stats",
    view: 24.0,
    body: r#"<path d="M4 18V12M9 18V7M14 18V11M19 18V5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/>"#,
};
use rune_ui::Paint;

use runefin_core::config::{ShaderPreset, ToneMapping};
use runefin_core::models::{AudioDeviceInfo, Chapter, MediaItem, format_duration};
use runefin_player::PlayerCmd;

use crate::client::DaemonReq;
use crate::state::{App, PlayerPopover, Route};
use crate::theme::{
    clean_display_title, glass_cta, glass_popover, hud_bottom_gradient, hud_top_gradient, keycap,
    mono, num, primary_cta, sans, serif,
};

// Warm archival cinema inks (always legible over dark video & dark frosted HUD glass,
// even when the app's browsing shell is toggled to light paper mode).
#[inline]
fn ivory() -> Color {
    Color::srgb(0xf4f0e8)
}
#[inline]
fn muted() -> Color {
    Color::srgba_u8(206, 201, 192, 224)
}
#[inline]
fn faint() -> Color {
    Color::srgba_u8(148, 143, 134, 212)
}
#[inline]
fn emerald() -> Color {
    Color::srgb(0x57d7a2)
}
#[inline]
fn amber() -> Color {
    Color::srgb(0xf0b254)
}
#[inline]
fn slate() -> Color {
    Color::srgb(0x8899b4)
}
#[inline]
fn crimson() -> Color {
    Color::srgb(0xe05a5a)
}
#[inline]
fn maybe_motion(el: El, p: Paint) -> El {
    if p.reduced_motion {
        el
    } else {
        el.motion(motion::SNAPPY)
    }
}

#[inline]
fn hud_fade(el: El, shown: bool, p: Paint) -> El {
    let el = if p.reduced_motion {
        el
    } else {
        el.motion(motion::SETTLE)
    }
    .opacity(if shown { 1.0 } else { 0.0 });
    if shown { el } else { el.inert() }
}

pub fn view_fullscreen(s: &App, p: Paint, full_screen: bool) -> El {
    let pb = &s.playback;
    let panel_open = s.player_popover != PlayerPopover::None;
    let hud_shown = s.hud_visible || pb.paused || panel_open || s.scrub_preview_secs.is_some();
    let hide_cursor = !hud_shown && !s.palette.is_open() && s.dialog.is_none();
    let surface_cursor = if hide_cursor {
        Cursor::Hidden
    } else {
        Cursor::Default
    };
    let overlay_bottom = if hud_shown { POPOVER_BOTTOM } else { 32.0 };

    let mut root = el()
        .key("cinema-root")
        .w_full()
        .h_full()
        .cursor(surface_cursor)
        .on_unmount(|_: &mut App, _| {
            TIMELINE_HOVER.set(None);
            PREVIEW_HOVER.set(None);
            PENDING_SEEK.set(None);
            VOLUME.set(None);
        })
        .fill(Color::BLACK)
        .on_hover(|app: &mut App| app.touch_hud())
        .on_pointer_move(|app: &mut App, _| {
            if !app.hud_visible || app.hud_last_touch.elapsed() >= Duration::from_millis(200) {
                app.touch_hud();
            }
        })
        .child(
            el().key("cinema-surface")
                .w_full()
                .h_full()
                .cursor(surface_cursor)
                .native_surface(&s.surface, SurfaceFit::Fit)
                .on_press(|app: &mut App| {
                    app.touch_hud();
                    if let Some(ref pl) = app.player {
                        pl.send(PlayerCmd::TogglePause);
                    }
                })
                .on_double_press(|app: &mut App, tx: &mut Tx| {
                    app.touch_hud();
                    tx.toggle_full_screen();
                }),
        );

    if s.stats_for_nerds {
        root = root.child(stats_card(s, p, hud_shown));
    }

    // The countdown survives HUD fade; never mount its buttons behind a panel.
    let next = if panel_open || s.scrub_preview_secs.is_some() {
        None
    } else {
        up_next_card(s, p, overlay_bottom)
    };
    let cue_right = if panel_open {
        480.0
    } else if next.is_some() {
        408.0
    } else {
        28.0
    };
    if let Some(card) = next {
        root = root.child(card);
    }

    let segment = s.active_segment_at(pb.position_secs);
    let skip_shown = segment.is_some() && !panel_open && (s.skip_pill_visible || hud_shown);
    if let Some(seg) = segment {
        let label = format!("Skip {}", seg.kind.to_ascii_lowercase());
        root = root.child(
            hud_fade(
                el().key("skip-segment-pill")
                    .pin(Some(28.0), None, None, Some(overlay_bottom)),
                skip_shown,
                p,
            )
            .child(
                primary_cta("skip-seg-btn", label, Some("S"), p)
                    .on_press(|app: &mut App, tx: &mut Tx| app.skip_active_segment(tx)),
            ),
        );
    }

    // Fleeting line-rewind (`a`) subtitle cue confirmation banner.
    if let Some((cue, _)) = &s.rewind_cue_banner {
        let clearance = if hud_shown {
            overlay_bottom.max(112.)
        } else {
            overlay_bottom
        };
        let bottom = clearance + if skip_shown { 54.0 } else { 0.0 };
        root = root.child(rewind_cue_pill(cue, bottom, cue_right, s.win_w, p));
    }

    // Top & bottom feathered HUD bars stay mounted so hiding fades smoothly out instead of
    // snapping off; `.inert()` lets clicks reach the video surface while hidden.
    root = root.child(hud_fade(build_top_hud(s, p), hud_shown, p));
    root = root.child(hud_fade(build_bottom_hud(s, p, full_screen), hud_shown, p));

    // A single outside press consumes the click, including over transport controls.
    // Keep this a sibling: padding, rows and the close button belong to the sheet.
    if panel_open {
        root = root
            .child(
                el().key("player-popover-dismiss")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .on_press(|app: &mut App, tx: &mut Tx| {
                        app.touch_hud();
                        app.player_popover = PlayerPopover::None;
                        tx.blur();
                    }),
            )
            .child(build_popover(s, p));
    }

    root
}

fn build_top_hud(s: &App, p: Paint) -> El {
    let pb = &s.playback;
    let raw_title = if !pb.title.is_empty() {
        pb.title.as_str()
    } else {
        s.active_item
            .as_ref()
            .map(|i| i.name.as_str())
            .unwrap_or("Now Playing")
    };
    let display_title = match &s.active_item {
        Some(item) if item.series_name.is_some() => crate::theme::clean_episode_title(
            raw_title,
            item.series_name.as_deref(),
            item.episode_number,
        ),
        _ => clean_display_title(raw_title),
    };

    let mut sub_parts = Vec::new();
    if !pb.subtitle_line.is_empty() {
        sub_parts.push(pb.subtitle_line.clone());
    } else if let Some(ref item) = s.active_item {
        if let Some(ref sn) = item.series_name {
            if let Some(code) = item.episode_code() {
                sub_parts.push(format!("{sn} · {code}"));
            } else {
                sub_parts.push(sn.clone());
            }
        } else if let Some(yr) = item.production_year {
            sub_parts.push(yr.to_string());
        }
    }
    if s.show_chapter_markers
        && let Some(ch) = active_chapter(s.active_item.as_ref(), pb.position_secs)
        && !ch.name.trim().is_empty()
    {
        sub_parts.push(ch.name.trim().to_string());
    }
    let subtitle_line = sub_parts.join(" · ");

    // Mounted but unpainted under a tall sheet: the title keeps its room and tools their nodes.
    let covered = sheet_covers_top_hud(s);
    let seen = if covered { 0.0 } else { 1.0 };
    let roomy = s.win_w >= 1120.0;
    let compact = s.win_w < 860.0;

    let back_btn = glass_cta("hud-back-pip", "← Back", roomy.then_some("Esc"))
        .h(34.0)
        .px(if compact { 10.0 } else { 13.0 })
        .label("Back")
        .on_press(|app: &mut App| app.go_back());

    let mut stats_btn = row()
        .key("hud-telemetry")
        .opacity(seen)
        .h(34.0)
        .px(if compact { 10.0 } else { 12.0 })
        .gap(7.0)
        .radius(8.0)
        .center_y()
        .backdrop_blur(if covered { 0.0 } else { 14.0 })
        .fill(if s.stats_for_nerds {
            Color::srgba_u8(212, 134, 62, 54)
        } else {
            Color::srgba_u8(18, 18, 22, 184)
        })
        .hover_fill(if s.stats_for_nerds {
            Color::srgba_u8(212, 134, 62, 76)
        } else {
            Color::srgba_u8(38, 36, 34, 218)
        })
        .border(
            p.hair,
            if s.stats_for_nerds {
                amber()
            } else {
                Color::WHITE.alpha(0.16)
            },
        )
        .focus_ring(2.0, 2.0, p.spec.accent)
        .cursor(Cursor::Pointer)
        .label("Stats for Nerds")
        .on_press(|app: &mut App| {
            app.stats_for_nerds = !app.stats_for_nerds;
            app.touch_hud();
        })
        .child(icon(&ICON_STATS, 14.0).color(if s.stats_for_nerds { amber() } else { ivory() }));
    if !compact {
        stats_btn = stats_btn.child(
            text("Stats")
                .font(sans(12.5, 500.0, 16.0))
                .color(if s.stats_for_nerds { amber() } else { ivory() }),
        );
    }
    if roomy {
        stats_btn = stats_btn.child(hud_keycap("I", p));
    }

    let mut pip_btn = row()
        .key("hud-pip")
        .opacity(seen)
        .h(34.0)
        .px(if compact { 10.0 } else { 12.0 })
        .gap(7.0)
        .radius(8.0)
        .center_y()
        .backdrop_blur(if covered { 0.0 } else { 14.0 })
        .fill(Color::srgba_u8(18, 18, 22, 184))
        .hover_fill(Color::srgba_u8(38, 36, 34, 218))
        .border(p.hair, Color::WHITE.alpha(0.16))
        .focus_ring(2.0, 2.0, p.spec.accent)
        .cursor(Cursor::Pointer)
        .label("Picture in picture")
        .on_press(|app: &mut App| app.enter_pip())
        .child(icon(&ICON_PIP, 14.0).color(ivory()));
    if !compact {
        pip_btn = pip_btn.child(text("PiP").font(sans(12.5, 500.0, 16.0)).color(ivory()));
    }
    if roomy {
        pip_btn = pip_btn.child(hud_keycap("P", p));
    }

    let stop_btn = maybe_motion(
        row()
            .key("hud-stop")
            .opacity(seen)
            .h(34.0)
            .px(12.0)
            .radius(8.0)
            .center_y()
            .backdrop_blur(if covered { 0.0 } else { 14.0 })
            .cursor(Cursor::Pointer)
            .fill(Color::srgba_u8(18, 18, 22, 184))
            .hover_fill(crimson().alpha(0.28))
            .border(p.hair, Color::WHITE.alpha(0.16))
            .hover_border(crimson().alpha(0.60))
            .focus_ring(2.0, 2.0, p.spec.accent)
            .child(text("Stop").font(sans(12.5, 500.0, 16.0)).color(ivory()))
            .on_press(|app: &mut App| app.stop_playback()),
        p,
    );

    let mut right_actions = row().key("hud-top-actions").gap(8.0).center_y();
    if pb.buffering {
        right_actions = right_actions.child(
            row()
                .key("hud-buffering")
                .opacity(seen)
                .h(34.0)
                .px(11.0)
                .radius(8.0)
                .center_y()
                .fill(Color::srgba_u8(240, 178, 84, 34))
                .border(p.hair, amber().alpha(0.45))
                .child(
                    text("Buffering…")
                        .font(mono(11.0, 600.0, 14.0))
                        .color(amber()),
                ),
        );
    }
    right_actions = right_actions
        .child(stats_btn)
        .child(pip_btn)
        .child(stop_btn);

    let title_col = col().key("hud-title").grow(1.0).min_w(0.0).gap(2.0).child(
        text(display_title)
            .font(serif(18.5, 600.0, 22.0))
            .color(ivory())
            .truncate(),
    );
    let title_col = if subtitle_line.is_empty() {
        title_col
    } else {
        title_col.child(
            text(subtitle_line)
                .key("hud-subtitle")
                .font(num(12.0, 450.0, 16.0))
                .color(muted())
                .truncate(),
        )
    };
    let mut title_slot = row().grow(1.).min_w(0.).center_y().child(title_col);
    if covered {
        // The sheet reaches about this far left of the pills.
        title_slot = title_slot.pr(200.0);
    }

    let ink = Color::srgb(0x070709);
    hud_top_gradient()
        .linear_gradient(
            PI,
            [
                (0., ink.alpha(0.92)),
                (0.58, ink.alpha(0.64)),
                (1., ink.alpha(0.)),
            ],
        )
        .key("hud-top")
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .h(112.)
        .on_press(|app: &mut App| app.touch_hud())
        .child(
            row()
                .w_full()
                .px(28.0)
                .pt(18.0)
                .gap(16.0)
                .center_y()
                .child(back_btn)
                .child(title_slot)
                .child(right_actions),
        )
}

/// `volume-max` measured on the deployed mpv; the engine does not raise it.
const VOLUME_MAX: f64 = 130.0;
/// How long a seek or volume change is shown before the engine's own value wins.
const SEEK_HOLD: Duration = Duration::from_millis(1500);
const VOLUME_HOLD: Duration = Duration::from_millis(800);

#[derive(Clone, Copy)]
struct PendingSeek {
    load_gen: u64,
    from: f64,
    target: f64,
    at: std::time::Instant,
}

#[derive(Clone, Copy)]
struct VolumeHold {
    load_gen: u64,
    value: f64,
    muted: bool,
    /// Mute state to restore on Escape. Set only while the slider is being dragged.
    before_drag: Option<bool>,
    at: std::time::Instant,
}

// Transient pointer state of the one fullscreen HUD on this UI thread.
thread_local! {
    static TIMELINE_HOVER: std::cell::Cell<Option<f32>> = const { std::cell::Cell::new(None) };
    /// Last requested (load generation, bucket in seconds).
    static PREVIEW_HOVER: std::cell::Cell<Option<(u64, u64)>> = const { std::cell::Cell::new(None) };
    static PENDING_SEEK: std::cell::Cell<Option<PendingSeek>> = const { std::cell::Cell::new(None) };
    static VOLUME: std::cell::Cell<Option<VolumeHold>> = const { std::cell::Cell::new(None) };
    /// Whether the open sheet has content below its fold, as its viewport last reported.
    static MORE_BELOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The item the engine is playing, once both sides agree on it.
fn playing_item(s: &App) -> Option<&MediaItem> {
    let id = s.playback.item_id.as_deref();
    s.active_item
        .as_ref()
        .filter(|item| id.is_none_or(|id| id == item.id))
}

/// Length to draw: the engine's, else the library's runtime while the file is still opening.
/// Seeking always needs the engine's own duration.
fn shown_duration(s: &App) -> Option<f64> {
    let known = |secs: &f64| secs.is_finite() && *secs > 0.5;
    Some(s.playback.duration_secs)
        .filter(known)
        .or_else(|| playing_item(s).map(|i| i.runtime_secs).filter(known))
}

/// Position to draw: the drag, then a seek the engine has not reached yet, then the engine.
fn shown_position(s: &App) -> f64 {
    if let Some(at) = s.scrub_preview_secs {
        return at;
    }
    let now = s.playback.position_secs;
    let Some(seek) = PENDING_SEEK.get() else {
        return now;
    };
    let left = (now - seek.target).abs();
    let arrived = left < 1.0 || left < (seek.from - seek.target).abs() * 0.5;
    if arrived || seek.load_gen != s.playback.load_gen || seek.at.elapsed() >= SEEK_HOLD {
        PENDING_SEEK.set(None);
        return now;
    }
    seek.target
}

/// Volume and mute to draw, ignoring telemetry that predates the latest change.
fn shown_volume(s: &App) -> (f64, bool) {
    match VOLUME.get() {
        Some(v)
            if v.load_gen == s.playback.load_gen
                && (v.before_drag.is_some() || v.at.elapsed() < VOLUME_HOLD) =>
        {
            (v.value, v.muted)
        }
        _ => (s.playback.volume, s.playback.muted),
    }
}

fn set_volume(app: &mut App, value: f64, muted: bool, before_drag: Option<bool>) {
    let (_, was_muted) = shown_volume(app);
    VOLUME.set(Some(VolumeHold {
        load_gen: app.playback.load_gen,
        value,
        muted,
        before_drag,
        at: std::time::Instant::now(),
    }));
    app.touch_hud();
    app.playback.volume = value;
    app.playback.muted = muted;
    if let Some(ref pl) = app.player {
        pl.send(PlayerCmd::SetVolume(value));
        if muted != was_muted {
            pl.send(PlayerCmd::SetMuted(muted));
        }
    }
}

fn volume_slider(s: &App, width: f32, p: Paint) -> El {
    use rune_kit::headless::SliderChangePhase;

    const KNOB: f32 = 12.0;
    let (volume, muted) = shown_volume(s);
    let volume = volume.clamp(0.0, VOLUME_MAX);
    let at = |v: f64| KNOB * 0.5 + (v / VOLUME_MAX) as f32 * (width - KNOB);
    let ink = if muted { faint() } else { ivory() };
    let bar = |key: &str, w: f32, color: Color| {
        el().key(key.to_string())
            .absolute(0.0, 12.0)
            .w(w)
            .h(4.0)
            .radius(2.0)
            .fill(color)
            .inert()
    };
    let visual = el()
        .w(width)
        .h(28.0)
        .cursor(Cursor::Pointer)
        .touch_drags_at_once()
        .focus_ring(2.0, 2.0, p.spec.accent)
        .child(bar("vol-rail", width, Color::WHITE.alpha(0.18)))
        .child(bar("vol-fill", at(volume), ink))
        // Notch at 100%: past it mpv amplifies.
        .child(
            el().key("vol-notch")
                .absolute(at(100.0) - 0.5, 9.0)
                .size(1.0, 10.0)
                .fill(Color::WHITE.alpha(0.45))
                .inert(),
        )
        .child(
            el().key("vol-knob")
                .absolute(at(volume) - KNOB * 0.5, 8.0)
                .size(KNOB, KNOB)
                .radius(KNOB * 0.5)
                .fill(ink)
                .shadow(0.0, 4.0, Color::BLACK.alpha(0.6))
                .inert(),
        );

    rune_kit::headless::Slider::new_f64("hud-volume", volume)
        .range_f64(0.0..=VOLUME_MAX)
        .step_f64(1.0)
        .keyboard_step_f64(5.0)
        .knob_size(KNOB)
        .label("Volume")
        .value_text(if muted {
            "Muted".to_string()
        } else {
            format!("{volume:.0}%")
        })
        .content(visual)
        .on_change_phase_f64_tx(|app: &mut App, value, phase, _tx: &mut Tx| {
            let dragging = VOLUME
                .get()
                .filter(|v| v.load_gen == app.playback.load_gen)
                .and_then(|v| v.before_drag);
            if app.player_popover != PlayerPopover::None && dragging.is_none() {
                return;
            }
            match phase {
                SliderChangePhase::Live => {
                    let before = dragging.unwrap_or_else(|| shown_volume(app).1);
                    set_volume(app, value, false, Some(before));
                }
                SliderChangePhase::Commit => set_volume(app, value, false, None),
                SliderChangePhase::Cancel => {
                    set_volume(app, value, dragging.unwrap_or(false), None);
                }
            }
        })
        .build()
}

/// Two fixed rows, 112 pt tall in total: labels shorten with the window, never the timeline.
fn build_bottom_hud(s: &App, p: Paint, full_screen: bool) -> El {
    let pb = &s.playback;
    let display_pos = shown_position(s);
    let remaining = shown_duration(s).map_or_else(
        || "--:--".to_string(),
        |total| format!("-{}", format_duration((total - display_pos).max(0.0))),
    );
    let roomy = s.win_w >= 1500.0;
    let clip_times = s.win_w >= 1650.0;
    let compact = s.win_w < 1180.0;
    let hint = |k: &'static str| roomy.then_some(k);
    let narrow = s.win_w < 840.0;
    let tool_px = if narrow {
        6.0
    } else if compact {
        8.0
    } else {
        11.0
    };

    let timeline_row = row()
        .key("hud-timeline-row")
        .w_full()
        .h(28.0)
        .gap(14.0)
        .center_y()
        .child(
            text(format_duration(display_pos))
                .font(mono(12.0, 500.0, 16.0))
                .color(ivory())
                .min_w(54.0),
        )
        .child(build_timeline(s, p))
        .child(
            row()
                .min_w(60.0)
                .justify_end()
                .child(text(remaining).font(mono(12.0, 500.0, 16.0)).color(muted())),
        );

    let play_label = match (pb.paused, compact) {
        (true, false) => "▶  Play",
        (false, false) => "❚❚  Pause",
        (true, true) => "▶",
        (false, true) => "❚❚",
    };
    let play_btn = primary_cta("hud-play-toggle", play_label, hint("Space"), p)
        .border(p.hair, Color::WHITE.alpha(0.32))
        .h(34.0)
        .px(if compact { 12.0 } else { 14.0 })
        .label(if pb.paused { "Play" } else { "Pause" })
        .on_press(|app: &mut App| {
            app.touch_hud();
            if let Some(ref pl) = app.player {
                pl.send(PlayerCmd::TogglePause);
            }
        });

    let line_rewind_btn = hud_tool_button(
        "hud-line-rewind",
        if compact { "↺" } else { "↺  Prev Line" },
        hint("A"),
        false,
        p,
    )
    .px(tool_px)
    .min_w(28.0)
    .justify_center()
    .label("Previous line")
    .on_press(|app: &mut App| app.trigger_line_rewind());

    let back_10_btn = hud_tool_button("hud-back-10", "-10s", None, false, p)
        .px(tool_px)
        .on_press(|app: &mut App| {
            app.touch_hud();
            if let Some(ref pl) = app.player {
                pl.send(PlayerCmd::SeekRelative(-10.0));
            }
        });

    let fwd_10_btn = hud_tool_button("hud-fwd-10", "+10s", None, false, p)
        .px(tool_px)
        .on_press(|app: &mut App| {
            app.touch_hud();
            if let Some(ref pl) = app.player {
                pl.send(PlayerCmd::SeekRelative(10.0));
            }
        });

    let (volume, is_muted) = shown_volume(s);
    let vol_label = match (is_muted, compact) {
        (true, true) => "Mute".to_string(),
        (true, false) => "Muted".to_string(),
        (false, true) => format!("{volume:.0}%"),
        (false, false) => format!("Vol {volume:.0}%"),
    };
    let mute_btn = hud_tool_button("hud-mute", vol_label, hint("M"), is_muted, p)
        .px(tool_px)
        // Fixed, so the slider beside it holds still while the number changes.
        .w(if compact {
            54.0
        } else if roomy {
            110.0
        } else {
            84.0
        })
        .justify_center()
        .label(if is_muted { "Unmute" } else { "Mute" })
        .on_press(|app: &mut App| {
            let (volume, muted) = shown_volume(app);
            set_volume(app, volume, !muted, None);
        });

    // Clip A-B: mark in, then mark out and share. Sharing again keeps the same range.
    let (clip_label, clip_sc, clip_active) = match (pb.clip_mark_in, pb.clip_mark_out) {
        (Some(_), Some(_)) if !clip_times => ("Share".to_string(), None, true),
        (Some(_), None) if !clip_times => ("Mark Out".to_string(), hint("]"), true),
        (Some(a), Some(b)) => (
            format!("Clip {}–{} → Share", format_duration(a), format_duration(b)),
            None,
            true,
        ),
        (Some(a), None) => (
            format!("In {} · Mark Out", format_duration(a)),
            hint("]"),
            true,
        ),
        _ => ("Clip".to_string(), hint("["), false),
    };
    let clip_btn = hud_tool_button("hud-clip", clip_label, clip_sc, clip_active, p)
        .px(tool_px)
        .on_press(|app: &mut App, tx: &mut Tx| {
            app.touch_hud();
            let now = shown_position(app);
            match (app.playback.clip_mark_in, app.playback.clip_mark_out) {
                (None, _) => {
                    app.playback.clip_mark_in = Some(now);
                    app.playback.clip_mark_out = None;
                    app.toast("clip start marked ([)", None, tx);
                }
                (Some(start), None) => {
                    // A bad out-point is not kept; the export says what is wrong with it.
                    app.playback.clip_mark_out = Some(now).filter(|at| *at > start + 0.2);
                    app.trigger_clip_export(true, tx);
                }
                (Some(_), Some(_)) => app.trigger_clip_export(true, tx),
            }
        });

    let chapter_count = s.active_item.as_ref().map_or(0, |i| i.chapters.len());
    let chapters_label = if roomy && chapter_count > 0 {
        format!("Chapters ({chapter_count})")
    } else {
        "Chapters".to_string()
    };
    let chapters_btn = hud_tool_button(
        "hud-chapters",
        chapters_label,
        hint("C"),
        s.player_popover == PlayerPopover::Chapters,
        p,
    )
    .px(tool_px)
    .on_press(|app: &mut App| toggle_popover(app, PlayerPopover::Chapters));

    let speed_active = s.player_popover == PlayerPopover::Speed || (pb.speed - 1.0).abs() > 0.03;
    let speed_btn = hud_tool_button(
        "hud-speed",
        format_speed(pb.speed),
        hint("R"),
        speed_active,
        p,
    )
    .px(tool_px)
    .on_press(|app: &mut App| toggle_popover(app, PlayerPopover::Speed));

    let video_btn = hud_tool_button(
        "hud-video",
        if s.win_w < 1090.0 { "FX" } else { "Video" },
        (s.win_w >= 1350.0).then_some("V"),
        s.player_popover == PlayerPopover::Video,
        p,
    )
    .px(tool_px)
    .label("Video & Shaders")
    .on_press(|app: &mut App| toggle_popover(app, PlayerPopover::Video));

    let audio_out_btn = hud_tool_button(
        "hud-audio-out",
        "Audio",
        hint("O"),
        s.player_popover == PlayerPopover::AudioOutput,
        p,
    )
    .px(tool_px)
    .on_press(|app: &mut App| toggle_popover(app, PlayerPopover::AudioOutput));

    let tracks_label = if pb.secondary_subtitle_index.is_some() && !compact {
        "Tracks · 2×Sub"
    } else {
        "Tracks"
    };
    let tracks_btn = hud_tool_button(
        "hud-tracks",
        tracks_label,
        hint("U"),
        s.player_popover == PlayerPopover::Tracks,
        p,
    )
    .px(tool_px)
    .on_press(|app: &mut App| toggle_popover(app, PlayerPopover::Tracks));

    let next_btn = hud_tool_button(
        "hud-next",
        if compact { "→" } else { "Next →" },
        None,
        false,
        p,
    )
    .px(tool_px)
    .min_w(28.0)
    .justify_center()
    .label("Next")
    .on_press(|app: &mut App| {
        app.touch_hud();
        app.send(DaemonReq::QueuePopAndPlay);
    });

    let mut controls_row = row()
        .key("hud-controls-row")
        .w_full()
        .h(34.0)
        .gap(if narrow {
            4.0
        } else if compact {
            6.0
        } else {
            8.0
        })
        .center_y()
        .child(play_btn)
        .child(line_rewind_btn)
        .child(back_10_btn)
        .child(fwd_10_btn)
        .child(mute_btn)
        .child(volume_slider(s, if compact { 64.0 } else { 88.0 }, p))
        .child(spacer())
        .child(clip_btn);

    if clip_active {
        controls_row = controls_row.child(
            hud_tool_button("hud-clip-clear", "✕", None, false, p)
                .px(8.0)
                .label("Clear clip marks")
                .on_press(|app: &mut App| {
                    app.touch_hud();
                    app.playback.clip_mark_in = None;
                    app.playback.clip_mark_out = None;
                }),
        );
    }

    if chapter_count > 0 || s.player_popover == PlayerPopover::Chapters {
        controls_row = controls_row.child(chapters_btn);
    }

    let fs_icon = if full_screen {
        &ICON_EXIT_FULLSCREEN
    } else {
        &ICON_ENTER_FULLSCREEN
    };
    let mut fs_btn = row()
        .key("hud-fullscreen")
        .h(32.0)
        .px(if compact { 8.0 } else { 10.0 })
        .gap(6.0)
        .radius(8.0)
        .center_y()
        .backdrop_blur(14.0)
        .fill(if full_screen {
            Color::srgba_u8(212, 134, 62, 54)
        } else {
            Color::srgba_u8(20, 20, 24, 180)
        })
        .hover_fill(if full_screen {
            Color::srgba_u8(212, 134, 62, 76)
        } else {
            Color::srgba_u8(38, 36, 34, 214)
        })
        .border(
            p.hair,
            if full_screen {
                amber()
            } else {
                Color::WHITE.alpha(0.18)
            },
        )
        .focus_ring(2.0, 2.0, p.spec.accent)
        .cursor(Cursor::Pointer)
        .label(if full_screen {
            "Exit fullscreen"
        } else {
            "Fullscreen"
        })
        .child(icon(fs_icon, 15.0).color(if full_screen { amber() } else { ivory() }))
        .on_press(|app: &mut App, tx: &mut Tx| {
            app.touch_hud();
            tx.toggle_full_screen();
        });
    if roomy {
        fs_btn = fs_btn.child(keycap("F", p));
    }

    controls_row = controls_row
        .child(speed_btn)
        .child(video_btn)
        .child(audio_out_btn)
        .child(tracks_btn)
        .child(next_btn)
        .child(fs_btn);

    hud_bottom_gradient()
        .key("hud-bottom")
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .pt(24.0)
        .on_press(|app: &mut App| app.touch_hud())
        .child(
            col()
                .w_full()
                .px(28.0)
                .pb(18.0)
                .gap(8.0)
                .child(timeline_row)
                .child(controls_row),
        )
}

/// Slate intro/recap, violet outro/preview, green sponsor, teal self-promo/interaction.
fn segment_color(kind: &str) -> Color {
    match kind {
        "Intro" | "Recap" => slate(),
        "Outro" | "Preview" => Color::srgb(0xa58be8),
        "Sponsor" => emerald(),
        "SelfPromo" | "Interaction" => Color::srgb(0x3fb8c4),
        _ => Color::srgb(0xb8b4ac),
    }
}

/// `[start, end]` as fractions of `duration`, or `None` when nothing of it can be drawn.
fn timeline_span(start: f64, end: f64, duration: f64) -> Option<(f32, f32)> {
    if !start.is_finite() || !end.is_finite() {
        return None;
    }
    let (a, b) = (start.clamp(0.0, duration), end.clamp(0.0, duration));
    (b > a).then(|| ((a / duration) as f32, (b / duration) as f32))
}

fn build_timeline(s: &App, p: Paint) -> El {
    const HIT_H: f32 = 28.0;

    let pb = &s.playback;
    let is_scrubbing = s.scrub_preview_secs.is_some();
    let display_pos = shown_position(s);
    let seekable = pb.duration_secs.is_finite() && pb.duration_secs > 0.5;
    let known = shown_duration(s);
    let duration = known.unwrap_or(0.0);
    let frac_at = |secs: f64| {
        if known.is_some() {
            (secs / duration).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    };
    let frac = frac_at(display_pos);
    // Where the pointer is, for the time pill. Hovering never moves the playhead.
    let preview = if !seekable || s.player_popover != PlayerPopover::None {
        None
    } else if is_scrubbing {
        Some(frac)
    } else {
        TIMELINE_HOVER.get()
    };

    let track_h = if preview.is_some() { 7.0 } else { 5.0 };
    let track_r = track_h * 0.5;
    let mut rail = maybe_motion(
        el().key("scrub-rail")
            .pin(Some(0.0), Some((HIT_H - track_h) * 0.5), Some(0.0), None)
            .h(track_h)
            .radius(track_r)
            .clip_rounded(track_r)
            .fill(Color::WHITE.alpha(0.16))
            .inert(),
        p,
    )
    .child(
        el().key("scrub-buf")
            .absolute(0.0, 0.0)
            .w_frac(frac_at(pb.position_secs + pb.cache_ahead_secs))
            .h_full()
            .fill(Color::srgba_u8(239, 234, 225, 72)),
    )
    .child(
        el().key("scrub-active")
            .absolute(0.0, 0.0)
            .w_frac(frac)
            .h_full()
            .fill(p.spec.accent),
    );

    let mut clip_span = None;
    if known.is_some() {
        // Segment bands. One that overlaps an earlier band takes the lower half of the rail.
        let mut drawn: Vec<(f32, f32)> = Vec::new();
        for (i, seg) in s.active_segments.iter().enumerate() {
            let Some((a, b)) = timeline_span(seg.start_secs, seg.end_secs, duration) else {
                continue;
            };
            let overlaps = drawn.iter().any(|(x, y)| a < *y && b > *x);
            drawn.push((a, b));
            let top = if overlaps { track_h * 0.5 } else { 0.0 };
            rail = rail.child(
                el().key(format!("seg-band-{i}"))
                    .pin(None, Some(top), None, Some(0.0))
                    .left_frac(a)
                    .w_frac((b - a).max(0.004))
                    .fill(segment_color(&seg.kind).alpha(0.82)),
            );
        }

        // Clip A-B range, open-ended up to the playhead until the out-point is set.
        clip_span = pb.clip_mark_in.map(|a| {
            let end = pb.clip_mark_out.unwrap_or(display_pos);
            (frac_at(a), timeline_span(a, end, duration))
        });
        if let Some((_, Some((a, b)))) = clip_span {
            rail = rail.child(
                el().key("scrub-clip-range")
                    .pin(None, Some(0.0), None, Some(0.0))
                    .left_frac(a)
                    .w_frac((b - a).max(0.004))
                    .fill(Color::srgba_u8(246, 224, 174, 120))
                    .border(1.0, Color::srgb(0xf6e0ae)),
            );
        }

        if s.show_chapter_markers {
            let chapters = s.active_item.iter().flat_map(|i| &i.chapters);
            for (i, ch) in chapters.enumerate() {
                if ch.start_secs > 1.0 && ch.start_secs < duration - 1.0 {
                    rail = rail.child(
                        el().key(format!("ch-tick-{i}"))
                            .pin(None, Some(0.0), None, Some(0.0))
                            .left_frac(frac_at(ch.start_secs))
                            .w(2.0)
                            .fill(Color::srgba_u8(8, 8, 10, 230)),
                    );
                }
            }
        }
    }

    let mut hit_target = el()
        .key("scrub-track")
        .grow(1.0)
        .min_w(0.0)
        .h(HIT_H)
        .child(rail);

    if seekable {
        hit_target = hit_target
            .cursor(Cursor::Pointer)
            .touch_drags_at_once()
            .on_pointer_move_local(|app: &mut App, at: rune::PointerEvent, _tx: &mut Tx| {
                app.touch_hud();
                let f = (at.x / at.w.max(1.0)).clamp(0.0, 1.0);
                TIMELINE_HOVER.set(Some(f));
                if app.player_popover == PlayerPopover::None
                    && let Some(duration) = shown_duration(app)
                {
                    let secs = f64::from(f) * duration;
                    let bucket = (app.playback.load_gen, app.preview_bucket_secs(secs));
                    if PREVIEW_HOVER.get() != Some(bucket) {
                        PREVIEW_HOVER.set(Some(bucket));
                        app.request_preview(secs);
                    }
                }
            })
            .on_hover_change(|_: &mut App, inside, _tx: &mut Tx| {
                if !inside {
                    TIMELINE_HOVER.set(None);
                    PREVIEW_HOVER.set(None);
                }
            })
            .on_unmount(|_: &mut App, _| {
                TIMELINE_HOVER.set(None);
                PREVIEW_HOVER.set(None);
            })
            .on_drag(scrub);
    }

    // Clip in/out brackets, taller than the rail.
    if let Some((mark_in, span)) = clip_span {
        let bracket = |key: &str, at: f32| {
            el().key(key.to_string())
                .pin(None, Some(7.0), None, None)
                .left_frac(at)
                .ml(-1.0)
                .size(2.5, 14.0)
                .radius(1.25)
                .fill(ivory())
                .shadow(0.0, 4.0, Color::BLACK.alpha(0.7))
                .inert()
        };
        hit_target = hit_target.child(bracket("clip-mark-in-tick", mark_in));
        if let (Some((_, mark_out)), true) = (span, pb.clip_mark_out.is_some()) {
            hit_target = hit_target.child(bracket("clip-mark-out-tick", mark_out));
        }
    }

    if seekable {
        let thumb = if is_scrubbing { 15.0 } else { 12.0 };
        hit_target = hit_target.child(maybe_motion(
            el().key("scrub-thumb")
                .pin(None, Some((HIT_H - thumb) * 0.5), None, None)
                .left_frac(frac)
                .ml(-thumb * 0.5)
                .size(thumb, thumb)
                .radius(thumb * 0.5)
                .fill(ivory())
                .border(2.0, p.spec.accent)
                .shadow(0.0, 4.0, Color::BLACK.alpha(0.65))
                .shadow(
                    0.0,
                    12.0,
                    p.spec.accent.alpha(if is_scrubbing { 0.72 } else { 0.36 }),
                )
                .inert(),
            p,
        ));
    }

    if let Some(at) = preview {
        hit_target = hit_target
            .child(
                el().key("scrub-preview-marker")
                    .pin(None, Some(5.0), None, None)
                    .left_frac(at)
                    .size(1.0, 18.0)
                    .fill(ivory().alpha(0.8))
                    .inert(),
            )
            .child(timeline_card(
                s,
                s.scrub_preview_secs.unwrap_or(f64::from(at) * duration),
            ));
    }

    hit_target
}

/// Drag handler of the timeline. Moves only preview; the release sends the one seek.
fn scrub(app: &mut App, drag: &mut Drag, _tx: &mut Tx) {
    app.touch_hud();
    let duration = app.playback.duration_secs;
    // Marks the gesture as ours, for this file only: a load mid-drag drops it.
    let ticket = (app.playback.load_gen % 1_000_000) as f32 + 1.0;
    if drag.phase == Phase::Down {
        // Under an open panel a press only dismisses it, even if the panel is gone by the first move.
        let blocked = app.player_popover != PlayerPopover::None;
        drag.data = if blocked { 0.0 } else { ticket };
    }
    if drag.data == 0.0 {
        return;
    }
    if drag.data != ticket || !duration.is_finite() || duration <= 0.5 {
        app.scrub_preview_secs = None;
        return;
    }
    let f = (drag.x / drag.w.max(1.0)).clamp(0.0, 1.0);
    let target = f64::from(f) * duration;
    if drag.phase != Phase::Up {
        TIMELINE_HOVER.set(Some(f));
        app.scrub_preview_secs = Some(target);
        app.request_preview(target);
        return;
    }
    app.scrub_preview_secs = None;
    if drag.cancelled() {
        TIMELINE_HOVER.set(None);
        return;
    }
    if let Some(ref pl) = app.player {
        pl.send(PlayerCmd::SeekAbsolute(target));
    }
    PENDING_SEEK.set(Some(PendingSeek {
        load_gen: app.playback.load_gen,
        from: app.playback.position_secs,
        target,
        at: std::time::Instant::now(),
    }));
}

/// Anchor the frame and caption as one unit. Only the inner layer clips its corners.
fn timeline_card(s: &App, secs: f64) -> El {
    let mut frame = row()
        .key("scrub-preview-card")
        .size(192.0, 108.0)
        .center()
        .fill(Color::srgb(0x121216));
    if let Some(img) = s.get_preview(secs) {
        frame = frame.child(
            el().key("scrub-preview-image")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .pixels_fit(img.pixels(), SurfaceFit::Fill)
                .inert(),
        );
    } else {
        frame = frame.child(
            el().key("scrub-preview-dot")
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(ivory().alpha(0.65))
                .inert(),
        );
    }
    let chapter = active_chapter(
        s.active_item.as_ref().filter(|_| s.show_chapter_markers),
        secs,
    )
    .map(|c| c.name.trim())
    .filter(|n| !n.is_empty());
    let segment = s
        .active_segments
        .iter()
        .find(|seg| seg.start_secs <= secs && secs < seg.end_secs);

    let mut pill = row().w_full().h(28.0).px(10.0).gap(6.0).center().child(
        text(format_duration(secs))
            .font(mono(12.0, 600.0, 15.0))
            .color(ivory()),
    );
    if let Some(name) = chapter {
        pill = pill
            .child(el().w(1.0).h(12.0).fill(Color::WHITE.alpha(0.14)))
            .child(
                text(name.to_string())
                    .key("scrub-preview-chapter")
                    .font(sans(11.5, 450.0, 14.0))
                    .color(muted())
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            );
    }
    if let Some(seg) = segment {
        let label = match seg.kind.as_str() {
            "SelfPromo" => "Self-promo",
            kind => kind,
        };
        pill = pill.child(
            text(label.to_string())
                .font(sans(11.5, 600.0, 14.0))
                .max_w(68.0)
                .truncate()
                .color(segment_color(&seg.kind)),
        );
    }
    col()
        .key("scrub-preview-pill")
        .anchored(
            "scrub-preview-marker",
            rune::Side::Top,
            rune::Align::Center,
            6.0,
        )
        .anchored_flip(false)
        .anchored_margin(28.0)
        .size(192.0, 136.0)
        .radius(9.0)
        .fill(Color::srgb(0x121216))
        .shadow(3.0, 16.0, Color::BLACK.alpha(0.70))
        .inert()
        .child(
            col()
                .w_full()
                .h_full()
                .clip_rounded(9.0)
                .child(frame)
                .child(pill),
        )
        .child(crate::theme::specular_rim(9.0, 1.0).inert())
}

fn rewind_cue_pill(cue: &str, bottom: f32, right: f32, width: f32, p: Paint) -> El {
    let display = cue.trim();
    let quote = if display.is_empty() || display == "previous line" {
        "Rewound to previous line".to_string()
    } else {
        format!("“{display}”")
    };

    maybe_motion(
        row()
            .key("rewind-cue-banner")
            .pin(Some(28.0), None, Some(right), Some(bottom))
            .justify_center(),
        p,
    )
    .inert()
    .child(
        glass_popover(p)
            .w_fit()
            .max_w((width - 28.0 - right).clamp(0.0, 680.0))
            .px(16.0)
            .py(10.0)
            .backdrop_blur(18.0)
            .child(
                row()
                    .gap(10.0)
                    .center_y()
                    .child(text("↺").font(sans(15.0, 600.0, 18.0)).color(amber()))
                    .child(
                        text(quote)
                            .min_w(0.0)
                            .font(serif(14.5, 500.0, 19.0))
                            .color(ivory())
                            .wrap()
                            .max_lines(2),
                    )
                    .child(hud_keycap("A", p)),
            ),
    )
}

// ---- Inline Floating Cinema Popovers ----

fn build_popover(s: &App, p: Paint) -> El {
    let content = match s.player_popover {
        PlayerPopover::None => return el(),
        PlayerPopover::Tracks => popover_tracks(s, p),
        PlayerPopover::AudioOutput => popover_audio_output(s, p),
        PlayerPopover::Speed => popover_speed(s, p),
        PlayerPopover::Chapters => popover_chapters(s, p),
        PlayerPopover::Video => popover_video(s, p),
    };

    maybe_motion(
        el().key("player-popover-anchor")
            .pin(None, None, Some(28.0), Some(POPOVER_BOTTOM)),
        p,
    )
    .child(content)
}

/// Clears the bottom HUD.
const POPOVER_BOTTOM: f32 = 126.0;
const POPOVER_HEADER_H: f32 = 44.0;
const POPOVER_FOOTER_H: f32 = 50.0;
/// Foot of the telemetry and Stop pills, with a little air.
const TOP_HUD_BOTTOM: f32 = 68.0;

/// Tallest a sheet may be: 380 pt or the room above the HUD.
fn popover_max_h(s: &App) -> f32 {
    (s.win_h - POPOVER_BOTTOM - 14.0).clamp(180.0, 380.0)
}

/// Whether the open sheet can reach up into the telemetry and Stop pills.
fn sheet_covers_top_hud(s: &App) -> bool {
    let sheet_h = match s.player_popover {
        PlayerPopover::None => return false,
        // Two preset rows, one row of steps and a note.
        PlayerPopover::Speed => popover_max_h(s).min(240.0),
        _ => popover_max_h(s),
    };
    s.win_h - POPOVER_BOTTOM - sheet_h < TOP_HUD_BOTTOM
}

/// A dark glass sheet with an opaque fixed header, a scrolling body and an optional fixed footer.
/// The body fades at a cut edge, and says so while there is more below.
fn popover_shell(
    s: &App,
    p: Paint,
    key: &str,
    (title, shortcut, meta): (&str, Option<&str>, Option<El>),
    width: f32,
    body: El,
    footer: Option<El>,
) -> El {
    let rule = || el().w_full().h(1.0).fill(Color::WHITE.alpha(0.08));
    let mut header = row()
        .w_full()
        .h(POPOVER_HEADER_H)
        .fill(Color::srgb(0x0e0e11))
        .pl(16.0)
        .pr(10.0)
        .gap(8.0)
        .center_y()
        .child(
            text(title.to_string())
                .font(sans(13.0, 600.0, 16.0))
                .color(ivory()),
        );
    if let Some(sc) = shortcut {
        header = header.child(hud_keycap(sc, p));
    }
    header = header.child(spacer());
    if let Some(meta) = meta {
        header = header.child(meta);
    }
    header = header.child(
        maybe_motion(row().key(format!("{key}-close")), p)
            .size(28.0, 28.0)
            .radius(6.0)
            .center()
            .cursor(Cursor::Pointer)
            .hover_fill(Color::WHITE.alpha(0.10))
            .label("Close")
            .child(text("✕").font(sans(11.0, 500.0, 14.0)).color(muted()))
            .on_press(|app: &mut App, tx: &mut Tx| {
                app.touch_hud();
                app.player_popover = PlayerPopover::None;
                tx.blur();
            }),
    );

    let max_h = popover_max_h(s);
    let footer_h = footer.as_ref().map_or(0.0, |_| POPOVER_FOOTER_H + 1.0);
    let mut viewport = col().w_full().child(
        col()
            .key(format!("{key}-scroll"))
            .w_full()
            .max_h(max_h - POPOVER_HEADER_H - 1.0 - footer_h)
            .scroll(ScrollSpec::default())
            .scroll_edge_fade(24.0)
            // A focused row stops clear of the fade and the hint.
            .scroll_margin(30.0)
            // The body's own bottom padding does not count as more.
            .on_scroll_tail_gap_if(12.0, |_: &mut App, more| MORE_BELOW.replace(more) != more)
            .child(body),
    );
    if MORE_BELOW.get() {
        viewport = viewport.child(
            row()
                .key(format!("{key}-more"))
                .pin(Some(0.0), None, Some(0.0), Some(5.0))
                .justify_center()
                .inert()
                .child(
                    row()
                        .h(20.0)
                        .px(9.0)
                        .radius(10.0)
                        .center_y()
                        .fill(Color::srgb(0x232227))
                        .border(1.0, Color::WHITE.alpha(0.14))
                        .child(
                            text("↓ Scroll for more")
                                .font(sans(10.5, 500.0, 13.0))
                                .color(muted()),
                        ),
                ),
        );
    }
    let mut content = col().w_full().child(header).child(rule()).child(viewport);
    if let Some(footer) = footer {
        content = content
            .child(rule())
            .child(footer.w_full().h(POPOVER_FOOTER_H).center_y());
    }

    crate::theme::shadow_carrier(p)
        .key(key.to_string())
        .w(width.min((s.win_w - 56.0).max(240.0)))
        .max_h(max_h)
        .fill(Color::srgba_u8(14, 14, 17, 214))
        .backdrop_blur(24.0)
        // Presses on the header and padding belong to the sheet, not to what is under it.
        .on_press(|app: &mut App| app.touch_hud())
        // A percentage basis lets the body size this auto-height sheet; grow defaults to zero basis.
        .child(
            crate::theme::clipped_content(crate::theme::SHEET_RADIUS, content).flex_basis_frac(1.0),
        )
        .child(crate::theme::specular_rim(crate::theme::SHEET_RADIUS, p.hair).inert())
}

fn popover_meta(label: String) -> El {
    text(label).font(mono(10.5, 500.0, 14.0)).color(faint())
}

fn popover_list() -> El {
    col().w_full().px(12.0).py(10.0).gap(3.0)
}

fn popover_note(note: impl Into<String>) -> El {
    el().w_full().px(10.0).py(8.0).child(
        text(note.into())
            .font(sans(12.0, 450.0, 16.0))
            .color(faint())
            .wrap(),
    )
}

/// The clickable shell of one choice. `active` must come from the engine's readback.
fn popover_row(key: String, active: bool, p: Paint) -> El {
    maybe_motion(row().key(key), p)
        .min_h(34.0)
        .px(10.0)
        .py(6.0)
        .gap(10.0)
        .radius(8.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .a11y_selected(active)
        .fill(if active {
            amber().alpha(0.14)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if active {
            amber().alpha(0.20)
        } else {
            Color::WHITE.alpha(0.08)
        })
        .border(
            1.0,
            if active {
                amber().alpha(0.45)
            } else {
                Color::TRANSPARENT
            },
        )
        .child(active_dot(active))
}

fn popover_row_title(title: &str, active: bool) -> El {
    text(title.to_string())
        .font(sans(12.5, if active { 600.0 } else { 450.0 }, 16.0))
        .color(if active { ivory() } else { muted() })
        .truncate()
}

fn popover_badge(label: &str) -> El {
    row()
        .h(16.0)
        .px(5.0)
        .radius(4.0)
        .center()
        .fill(Color::WHITE.alpha(0.08))
        .child(
            text(label.to_string())
                .font(mono(9.0, 600.0, 12.0))
                .color(muted()),
        )
}

fn popover_section_heading(label: &str, hint: Option<&str>) -> El {
    let mut r = row().w_full().px(4.0).pt(6.0).pb(2.0).center_y().child(
        text(label.to_ascii_uppercase())
            .font(TextStyle {
                tracking: 0.11,
                ..sans(10.0, 600.0, 13.0)
            })
            .color(faint()),
    );
    if let Some(h) = hint {
        r = r.child(spacer()).child(
            text(h.to_string())
                .font(sans(10.5, 450.0, 13.0))
                .color(faint()),
        );
    }
    r
}

/// Calls `save` once the engine has reported `held` for a quarter second without a break, and
/// never if the choice is refused, replaced by a quick second click, or the file changes.
fn save_when_confirmed(
    app: &App,
    tx: &mut Tx,
    held: impl Fn(&App) -> bool + 'static,
    save: impl FnOnce(&mut App) + 'static,
) {
    let give_up = std::time::Instant::now() + Duration::from_secs(2);
    let load = app.playback.load_gen;
    watch_confirmation(tx, load, give_up, None, Box::new(held), Box::new(save));
}

fn watch_confirmation(
    tx: &mut Tx,
    load: u64,
    give_up: std::time::Instant,
    since: Option<std::time::Instant>,
    held: Box<dyn Fn(&App) -> bool>,
    save: Box<dyn FnOnce(&mut App)>,
) {
    tx.wake_after(Duration::from_millis(60));
    // Rune defers nested layout reads to the next frame, so check fresh playback state there.
    tx.read_layout("cinema-root", move |app: &mut App, _, tx| {
        if !app.playback.active || app.playback.load_gen != load {
            return;
        }
        let now = std::time::Instant::now();
        let since = held(app).then(|| since.unwrap_or(now));
        match since {
            Some(at) if now - at >= Duration::from_millis(250) => save(app),
            _ if now >= give_up => {}
            _ => watch_confirmation(tx, load, give_up, since, held, save),
        }
    });
}

#[derive(Clone, Copy, PartialEq)]
enum TrackSlot {
    Audio,
    Sub,
    Second,
}

impl TrackSlot {
    fn kind(self) -> &'static str {
        if self == Self::Audio { "audio" } else { "sub" }
    }

    fn live(self, app: &App) -> Option<i32> {
        match self {
            Self::Audio => app.playback.audio_index,
            Self::Sub => app.playback.subtitle_index,
            Self::Second => app.playback.secondary_subtitle_index,
        }
    }

    /// Jellyfin index of the track this slot is confirmed to play. `None` when it is off, or
    /// when the track cannot be tied to exactly one Jellyfin stream.
    fn confirmed_jf(self, app: &App) -> Option<i32> {
        match self {
            Self::Audio => app.playback.active_audio_jf_index,
            Self::Sub => app.playback.active_sub_jf_index,
            // The engine publishes no index for this slot. Snapshots drop sidecar URLs, so only
            // embedded tracks can be bound here.
            Self::Second => {
                let item = app.active_item.as_ref()?;
                runefin_core::TrackMap::resolve(&item.streams, &app.playback.tracks, &[])
                    .jf_index("sub", self.live(app)?)
            }
        }
    }
}

/// Whether the engine's snapshot describes the title on screen and has its track list.
fn tracks_ready(app: &App) -> bool {
    !app.playback.tracks.is_empty()
        && app
            .active_item
            .as_ref()
            .is_some_and(|i| app.playback.item_id.as_deref() == Some(&i.id))
}

/// Switches a slot to live mpv track `id`, then remembers it once mpv confirms.
fn pick_track(app: &mut App, tx: &mut Tx, load: u64, slot: TrackSlot, id: Option<i32>) {
    app.touch_hud();
    // mpv ids are only meaningful for the file they were listed in.
    if app.playback.load_gen != load
        || !tracks_ready(app)
        || id.is_some_and(|id| {
            !app.playback
                .tracks
                .iter()
                .any(|t| t.kind == slot.kind() && t.id == id)
        })
    {
        return;
    }
    let Some(pl) = &app.player else { return };
    pl.send(match slot {
        TrackSlot::Audio => PlayerCmd::SetAudioTrack(id),
        TrackSlot::Sub => PlayerCmd::SetSubTrack(id),
        TrackSlot::Second => PlayerCmd::SetSecondarySubTrack(id),
    });
    save_when_confirmed(
        app,
        tx,
        move |app| {
            tracks_ready(app)
                && slot.live(app) == id
                // Primary Off also clears the second line.
                && (slot != TrackSlot::Sub
                    || id.is_some()
                    || app.playback.secondary_subtitle_index.is_none())
        },
        move |app| remember_track(app, slot, id.is_none()),
    );
}

/// Saves one confirmed slot. The others keep their remembered value even when they are not
/// playing, since a sidecar may still be loading and must not be saved as Off.
fn remember_track(app: &mut App, slot: TrackSlot, off: bool) {
    let picked = slot.confirmed_jf(app);
    let primary = app.playback.active_sub_jf_index;
    let Some(item_id) = app.playback.item_id.clone() else {
        return;
    };
    let Some(dec) = app
        .active_decision
        .as_mut()
        .filter(|d| d.item_id == item_id && (off || picked.is_some()))
    else {
        return;
    };
    match slot {
        TrackSlot::Audio => dec.audio_index = picked,
        TrackSlot::Sub => {
            dec.subtitle_index = picked;
            if off || dec.secondary_subtitle_index == picked {
                dec.secondary_subtitle_index = None;
            }
        }
        TrackSlot::Second => {
            if !off && dec.subtitle_index == picked {
                // The remembered primary just became the second line. Follow what replaced it.
                if primary.is_none() || primary == picked {
                    return;
                }
                dec.subtitle_index = primary;
            }
            dec.secondary_subtitle_index = picked;
        }
    }
    let req = DaemonReq::SaveTrackOverride {
        item_id,
        audio_index: dec.audio_index,
        subtitle_index: dec.subtitle_index,
        secondary_subtitle_index: dec.secondary_subtitle_index,
        series_wide: true,
    };
    app.send(req);
}

/// What to call a live track: its own title, else Jellyfin's, else its language.
fn track_title(
    t: &runefin_core::models::MpvTrack,
    stream: Option<&runefin_core::models::MediaStream>,
) -> String {
    let filled = |v: Option<&str>| {
        v.map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    filled(t.title.as_deref())
        .or_else(|| filled(stream.map(|st| st.display_title.as_str())))
        .or_else(|| filled(t.lang.as_deref()).map(|l| l.to_ascii_uppercase()))
        .unwrap_or_else(|| format!("Track {}", t.id))
}

fn popover_tracks(s: &App, p: Paint) -> El {
    let pb = &s.playback;
    let load = pb.load_gen;
    let head = ("Tracks & Subtitles", Some("U"), None);

    let Some(item) = s.active_item.as_ref().filter(|_| tracks_ready(s)) else {
        let note = if s.active_item.is_some() {
            "Reading tracks from the file…"
        } else {
            "Start playing a title to switch audio or subtitle tracks."
        };
        let body = popover_list().child(popover_note(note));
        return popover_shell(s, p, "pop-tracks", head, 400.0, body, None);
    };

    // Names only. Sidecars stay unbound here because snapshots omit their URLs.
    let map = runefin_core::TrackMap::resolve(&item.streams, &pb.tracks, &[]);
    let titled = |kind: &str| -> Vec<_> {
        let rows: Vec<_> = pb
            .tracks
            .iter()
            .filter(|t| t.kind == kind)
            .map(|t| {
                let jf = map.jf_index(kind, t.id);
                let stream = item.streams.iter().find(|st| Some(st.index) == jf);
                (t, stream, track_title(t, stream))
            })
            .collect();
        // Tell apart rows that would otherwise read the same.
        rows.iter()
            .map(|(t, stream, title)| {
                let twins = rows
                    .iter()
                    .filter(|(o, _, name)| name == title && o.codec == t.codec)
                    .count();
                let title = if twins > 1 {
                    format!("{title} #{}", t.id)
                } else {
                    title.clone()
                };
                (*t, *stream, title)
            })
            .collect()
    };
    let details = |t: &runefin_core::models::MpvTrack, title: &str| {
        let mut parts = Vec::new();
        let lang = t.lang.as_deref().unwrap_or_default().to_ascii_uppercase();
        // An untitled track is already named by its language.
        if !lang.is_empty() && !title.starts_with(&lang) {
            parts.push(lang);
        }
        if let Some(codec) = t.codec.as_deref().filter(|c| !c.is_empty()) {
            parts.push(match codec {
                "subrip" => "SRT".into(),
                "hdmv_pgs_subtitle" => "PGS".into(),
                "webvtt" => "VTT".into(),
                other => other.to_ascii_uppercase(),
            });
        }
        if let Some(n) = t.channels.filter(|n| *n > 0) {
            parts.push(format!("{n}ch"));
        }
        parts.join(" · ")
    };
    let track_row = |key: String, title: &str, tag: String, badges: Vec<&str>, active: bool| {
        let mut r = popover_row(key, active, p)
            .help(title.to_string())
            .child(popover_row_title(title, active).grow(1.0).min_w(0.0));
        for badge in badges {
            r = r.child(popover_badge(badge));
        }
        r.child(text(tag).font(mono(10.5, 500.0, 14.0)).color(if active {
            amber()
        } else {
            faint()
        }))
    };

    let scope = if item.series_id.is_some() {
        "Series preference"
    } else {
        "Title preference"
    };
    let mut list = popover_list().child(popover_section_heading("Audio", Some(scope)));

    let audio = titled("audio");
    if audio.is_empty() {
        list = list.child(popover_note("This file has no audio."));
    }
    for (t, _, title) in audio {
        let id = t.id;
        let active = pb.audio_index.map_or(t.selected, |selected| selected == id);
        let mut badges = Vec::new();
        if t.external {
            badges.push("EXT");
        }
        if active && pb.active_audio_jf_index.is_none() {
            badges.push("NOT SAVED");
        }
        list = list.child(
            track_row(
                format!("pop-aud-{id}"),
                &title,
                details(t, &title),
                badges,
                active,
            )
            .w_full()
            .on_press(move |app: &mut App, tx: &mut Tx| {
                pick_track(app, tx, load, TrackSlot::Audio, Some(id));
            }),
        );
    }

    list = list.child(popover_section_heading(
        "Subtitles",
        Some("2nd adds another line"),
    ));
    let primary = pb.subtitle_index.or_else(|| {
        pb.tracks
            .iter()
            .find(|t| t.kind == "sub" && t.selected && Some(t.id) != pb.secondary_subtitle_index)
            .map(|t| t.id)
    });
    let off = primary.is_none();
    list = list.child(
        popover_row("pop-sub-off".into(), off, p)
            .w_full()
            .child(popover_row_title("Off", off).grow(1.0))
            .on_press(move |app: &mut App, tx: &mut Tx| {
                pick_track(app, tx, load, TrackSlot::Sub, None);
            }),
    );

    let second_unsaved = TrackSlot::Second.confirmed_jf(s).is_none();
    for (t, stream, title) in titled("sub") {
        let id = t.id;
        let active = primary == Some(id);
        let second = pb.secondary_subtitle_index == Some(id);
        let mut badges = Vec::new();
        if t.external {
            badges.push("EXT");
        }
        if t.is_forced {
            badges.push("FORCED");
        }
        if stream.is_some_and(|st| st.is_hearing_impaired) {
            badges.push("SDH");
        }
        if active && pb.active_sub_jf_index.is_none() || second && second_unsaved {
            badges.push("NOT SAVED");
        }

        let mut second_btn = maybe_motion(row().key(format!("pop-sub-sec-{id}")), p)
            .h(34.0)
            .w(48.0)
            .radius(8.0)
            .center()
            .a11y_selected(second)
            .border(
                1.0,
                if second {
                    amber().alpha(0.65)
                } else {
                    Color::WHITE.alpha(0.10)
                },
            )
            .child(
                text(if second { "● 2nd" } else { "2nd" })
                    .font(mono(10.5, 600.0, 14.0))
                    .color(if second {
                        ivory()
                    } else if active {
                        faint().alpha(0.4)
                    } else {
                        muted()
                    }),
            );
        // One track cannot fill both lines.
        second_btn = if active {
            second_btn.disabled(true)
        } else {
            second_btn
                .cursor(Cursor::Pointer)
                .fill(if second {
                    amber().alpha(0.22)
                } else {
                    Color::WHITE.alpha(0.06)
                })
                .hover_fill(if second {
                    amber().alpha(0.30)
                } else {
                    Color::WHITE.alpha(0.14)
                })
                .on_press(move |app: &mut App, tx: &mut Tx| {
                    let on = app.playback.secondary_subtitle_index == Some(id);
                    pick_track(app, tx, load, TrackSlot::Second, (!on).then_some(id));
                })
        };

        list = list.child(
            row()
                .key(format!("pop-sub-line-{id}"))
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    track_row(
                        format!("pop-sub-{id}"),
                        &title,
                        details(t, &title),
                        badges,
                        active,
                    )
                    .grow(1.0)
                    .min_w(0.0)
                    .on_press(move |app: &mut App, tx: &mut Tx| {
                        pick_track(app, tx, load, TrackSlot::Sub, Some(id));
                    }),
                )
                .child(second_btn),
        );
    }

    let known = item
        .streams
        .iter()
        .filter(|st| st.is_external && st.stream_type == "Subtitle")
        .count();
    let attached = pb
        .tracks
        .iter()
        .filter(|t| t.external && t.kind == "sub")
        .count();
    if known > attached {
        list = list.child(popover_note(format!(
            "{} external subtitle{} still loading or unavailable",
            known - attached,
            if known - attached == 1 { "" } else { "s" }
        )));
    }

    popover_shell(
        s,
        p,
        "pop-tracks",
        head,
        400.0,
        list,
        Some(sub_delay_bar(s, p)),
    )
}

fn sub_delay_bar(s: &App, p: Paint) -> El {
    let delay = s.playback.sub_delay_secs;
    let shifted = delay.abs() > 0.005;
    let button = |key: &str, label: &str, shortcut: Option<&str>| {
        hud_tool_button(key, label, shortcut, false, p)
            .h(30.0)
            .px(9.0)
    };
    row()
        .px(14.0)
        .gap(8.0)
        .fill(Color::WHITE.alpha(0.03))
        .child(
            col()
                .gap(1.0)
                .child(
                    text("Subtitle delay")
                        .font(sans(11.5, 500.0, 14.0))
                        .color(muted()),
                )
                .child(
                    text(format!("{delay:+.1}s"))
                        .font(mono(12.0, 600.0, 15.0))
                        .color(if shifted { amber() } else { ivory() }),
                ),
        )
        .child(spacer())
        .child(
            button("pop-delay-minus", "-0.1s", Some("Z"))
                .on_press(|app: &mut App, tx: &mut Tx| step_sub_delay(app, tx, Some(-0.1))),
        )
        // Always mounted, so the buttons beside it never move under the pointer.
        .child(
            button("pop-delay-reset", "0s", None)
                .on_press(|app: &mut App, tx: &mut Tx| step_sub_delay(app, tx, None)),
        )
        .child(
            button("pop-delay-plus", "+0.1s", Some("X"))
                .on_press(|app: &mut App, tx: &mut Tx| step_sub_delay(app, tx, Some(0.1))),
        )
}

/// Shifts both subtitle lines by `by`, or resets them with `None`.
fn step_sub_delay(app: &mut App, tx: &mut Tx, by: Option<f64>) {
    app.touch_hud();
    let Some(item_id) = app.playback.item_id.clone() else {
        return;
    };
    let next = by.map_or(0.0, |by| {
        ((app.playback.sub_delay_secs + by) * 10.0).round() / 10.0
    });
    // Like the Z and X keys: the next step starts here even if telemetry has not caught up.
    app.playback.sub_delay_secs = next;
    if let Some(ref pl) = app.player {
        pl.send(PlayerCmd::SetSubDelay(next));
    }
    save_when_confirmed(
        app,
        tx,
        move |app| (app.playback.sub_delay_secs - next).abs() < 0.005,
        move |app| {
            app.send(DaemonReq::SaveSubDelay {
                item_id,
                delay_secs: next,
            });
        },
    );
}

/// ALSA plugins mpv lists beside real outputs. They resample or remix; nothing is plugged in there.
const ALSA_CONVERTERS: [&str; 6] = [
    "alsa/lavrate",
    "alsa/samplerate",
    "alsa/speexrate",
    "alsa/speex",
    "alsa/upmix",
    "alsa/vdownmix",
];

/// The PipeWire sink behind an mpv device name. mpv lists each sink once per API.
fn sink_identity(name: &str) -> &str {
    name.strip_prefix("pipewire/")
        .or_else(|| name.strip_prefix("pulse/"))
        .unwrap_or(name)
}

/// One row per sink: the active name if it is one of the duplicates, else the native PipeWire one.
fn distinct_audio_devices(devs: &[AudioDeviceInfo], current: &str) -> Vec<AudioDeviceInfo> {
    let label = |d: &AudioDeviceInfo| {
        d.description
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let sound_server =
        |d: &AudioDeviceInfo| d.name.starts_with("pipewire/") || d.name.starts_with("pulse/");
    let mut out: Vec<AudioDeviceInfo> = Vec::new();
    for d in devs {
        let active = d.name == current;
        if !active && ALSA_CONVERTERS.contains(&d.name.as_str()) {
            continue;
        }
        let description = label(d);
        let twin = out.iter_mut().find(|kept| {
            sink_identity(&kept.name) == sink_identity(&d.name)
                || (sound_server(kept)
                    && sound_server(d)
                    && !description.is_empty()
                    && label(kept) == description)
        });
        match twin {
            None => out.push(d.clone()),
            Some(kept) => {
                let native = |name: &str| name.starts_with("pipewire/");
                if kept.name != current && (active || native(&d.name) && !native(&kept.name)) {
                    *kept = d.clone();
                }
            }
        }
    }
    out
}

fn popover_audio_output(s: &App, p: Paint) -> El {
    let current = match s.playback.audio_device.as_str() {
        "" => "auto",
        name => name,
    };
    let mut devs: Vec<(AudioDeviceInfo, bool)> = distinct_audio_devices(&s.audio_devices, current)
        .into_iter()
        .map(|d| (d, true))
        .collect();
    if !devs.iter().any(|(d, _)| d.name == "auto") {
        let auto = AudioDeviceInfo {
            name: "auto".into(),
            description: "System default".into(),
        };
        devs.insert(0, (auto, true));
    }
    // Selected but unplugged: show it rather than leaving every row unselected.
    if !devs.iter().any(|(d, _)| d.name == current) {
        let gone = AudioDeviceInfo {
            name: current.to_string(),
            description: "Disconnected device".into(),
        };
        devs.insert(1, (gone, false));
    }

    let mut list = popover_list();
    for (d, present) in devs {
        let active = current == d.name;
        let label = if d.description.trim().is_empty() {
            &d.name
        } else {
            &d.description
        };
        let mut r = popover_row(format!("pop-adev-{}", d.name), active, p)
            .w_full()
            .help(label.clone())
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(popover_row_title(label, active))
                    .child(
                        text(d.name.clone())
                            .font(mono(10.0, 450.0, 13.0))
                            .color(faint())
                            .truncate(),
                    ),
            );
        r = if present {
            r.on_press(move |app: &mut App, tx: &mut Tx| pick_audio_device(app, tx, &d.name))
        } else {
            r.cursor(Cursor::Default).disabled(true)
        };
        list = list.child(r);
    }

    popover_shell(
        s,
        p,
        "pop-audio",
        ("Audio Output", Some("O"), None),
        380.0,
        list,
        None,
    )
}

fn pick_audio_device(app: &mut App, tx: &mut Tx, name: &str) {
    app.touch_hud();
    if let Some(ref pl) = app.player {
        pl.send(PlayerCmd::SetAudioDevice(name.to_string()));
    }
    let (wanted, name) = (name.to_string(), name.to_string());
    save_when_confirmed(
        app,
        tx,
        move |app| app.playback.audio_device == wanted,
        move |app| {
            app.config.playback.audio_device = Some(name);
            app.send(DaemonReq::SaveConfig(app.config.clone()));
        },
    );
}

fn popover_video(s: &App, p: Paint) -> El {
    let gpu_us = s.playback.gpu_pass_us;
    let meta = (gpu_us > 0).then(|| popover_meta(format!("GPU {:.2} ms", gpu_us as f64 / 1000.0)));

    let mut list = popover_list()
        .py(7.0)
        .child(popover_section_heading("Shader Preset", None));
    let current_shader = s.playback.shader_preset;
    for (idx, preset) in ShaderPreset::ALL.into_iter().enumerate() {
        let active = current_shader == preset;
        let note = match preset {
            ShaderPreset::Reference => "Native Spline36 · 10-bit",
            ShaderPreset::Anime4kA => "Restore + Upscale · crispest for anime",
            ShaderPreset::Anime4kB => "Soft restore + Upscale · 720p/soft encodes",
            ShaderPreset::Anime4kC => "Upscale only · keeps original grain",
        };
        let mut r = popover_row(format!("pop-shader-{idx}"), active, p)
            .w_full()
            .py(3.0)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(popover_row_title(preset.label(), active))
                    .child(
                        text(note.to_string())
                            .font(sans(10.5, 450.0, 14.0))
                            .color(faint())
                            .truncate(),
                    ),
            )
            .on_press(move |app: &mut App| {
                app.touch_hud();
                app.set_shader_preset(preset);
            });
        if active {
            r = r.child(text("✓").font(sans(12.0, 600.0, 14.0)).color(amber()));
        }
        list = list.child(r);
    }

    list = list.child(popover_section_heading("HDR Tone-Mapping", None));
    let current_tm = s.playback.hdr_tone_mapping;
    let mut pills = el().w_full().px(4.0).equal_columns(5).gap(6.0);
    for (idx, tm) in ToneMapping::ALL.into_iter().enumerate() {
        let active = current_tm == tm;
        pills = pills.child(
            popover_tile(
                format!("pop-tonemap-{idx}"),
                tm.label().into(),
                active,
                10.5,
                p,
            )
            .h(32.0)
            .on_press(move |app: &mut App| {
                app.touch_hud();
                app.set_tone_mapping(tm);
            }),
        );
    }
    list = list.child(pills);

    list = list
        .child(popover_section_heading("Timeline", None))
        .child(chapter_markers_toggle(s.show_chapter_markers, p));

    popover_shell(
        s,
        p,
        "pop-video",
        ("Video & Shaders", Some("V"), meta),
        420.0,
        list,
        None,
    )
}

fn chapter_markers_toggle(on: bool, p: Paint) -> El {
    let mut track = row()
        .w(34.0)
        .h(20.0)
        .radius(10.0)
        .px(3.0)
        .center_y()
        .fill(if on {
            amber().alpha(0.75)
        } else {
            Color::WHITE.alpha(0.14)
        });
    if on {
        track = track.child(spacer());
    }
    track = track.child(
        el().size(14.0, 14.0)
            .radius(7.0)
            .fill(if on { ivory() } else { muted() }),
    );
    if !on {
        track = track.child(spacer());
    }

    maybe_motion(row().key("pop-video-chapter-markers"), p)
        .w_full()
        .min_h(34.0)
        .px(10.0)
        .py(6.0)
        .gap(10.0)
        .radius(8.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .a11y_selected(on)
        .fill(if on {
            amber().alpha(0.10)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(Color::WHITE.alpha(0.08))
        .border(
            1.0,
            if on {
                amber().alpha(0.35)
            } else {
                Color::TRANSPARENT
            },
        )
        .child(
            text("Chapter markers on timeline")
                .font(sans(12.5, 500.0, 16.0))
                .color(ivory())
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            text(if on { "On" } else { "Off" })
                .font(mono(10.5, 600.0, 14.0))
                .color(if on { amber() } else { faint() }),
        )
        .child(track)
        .on_press(|app: &mut App| {
            app.touch_hud();
            app.toggle_chapter_markers();
        })
}

fn popover_tile(key: String, label: String, active: bool, size: f32, p: Paint) -> El {
    maybe_motion(row().key(key), p)
        .radius(8.0)
        .center()
        .cursor(Cursor::Pointer)
        .a11y_selected(active)
        .fill(if active {
            amber().alpha(0.20)
        } else {
            Color::WHITE.alpha(0.06)
        })
        .hover_fill(if active {
            amber().alpha(0.28)
        } else {
            Color::WHITE.alpha(0.14)
        })
        .border(
            1.0,
            if active {
                amber().alpha(0.75)
            } else {
                Color::WHITE.alpha(0.10)
            },
        )
        .child(
            text(label)
                .font(mono(size, if active { 600.0 } else { 500.0 }, 16.0))
                .color(if active { ivory() } else { muted() }),
        )
}

fn popover_speed(s: &App, p: Paint) -> El {
    let scope = if s.active_item.as_ref().is_some_and(|i| i.is_youtube) {
        "YouTube"
    } else {
        "films and shows"
    };
    let speed = s.playback.speed;
    let tile = |key, label, active| popover_tile(key, label, active, 13.0, p).h(38.0);

    let mut presets = el().w_full().equal_columns(3).gap(8.0);
    for (idx, sp) in [0.75_f64, 1.0, 1.25, 1.5, 1.75, 2.0]
        .into_iter()
        .enumerate()
    {
        let active = (speed - sp).abs() < 0.005;
        presets = presets.child(
            tile(format!("pop-speed-{idx}"), format_speed(sp), active)
                .on_press(move |app: &mut App, tx: &mut Tx| pick_speed(app, tx, sp)),
        );
    }
    let steps = el()
        .w_full()
        .equal_columns(3)
        .gap(8.0)
        .child(
            tile("pop-speed-minus".into(), "-0.05".into(), false).on_press(
                |app: &mut App, tx: &mut Tx| {
                    let next = app.playback.speed - 0.05;
                    pick_speed(app, tx, next);
                },
            ),
        )
        .child(
            tile("pop-speed-reset".into(), "Reset".into(), false)
                .on_press(|app: &mut App, tx: &mut Tx| pick_speed(app, tx, 1.0)),
        )
        .child(
            tile("pop-speed-plus".into(), "+0.05".into(), false).on_press(
                |app: &mut App, tx: &mut Tx| {
                    let next = app.playback.speed + 0.05;
                    pick_speed(app, tx, next);
                },
            ),
        );

    let body = col()
        .w_full()
        .px(14.0)
        .py(14.0)
        .gap(10.0)
        .child(presets)
        .child(steps)
        .child(
            text(format!("Remembered for {scope}"))
                .font(sans(11.0, 450.0, 14.0))
                .color(faint()),
        );
    let meta = Some(popover_meta(format!("{speed:.2}x")));
    popover_shell(
        s,
        p,
        "pop-speed",
        ("Playback Speed", Some("R"), meta),
        288.0,
        body,
        None,
    )
}

fn pick_speed(app: &mut App, tx: &mut Tx, speed: f64) {
    app.touch_hud();
    let next = ((speed * 100.0).round() / 100.0).clamp(0.25, 4.0);
    app.playback.speed = next;
    if let Some(ref pl) = app.player {
        pl.send(PlayerCmd::SetSpeed(next));
    }
    let library_key = if app.active_item.as_ref().is_some_and(|i| i.is_youtube) {
        "youtube"
    } else {
        "cinema"
    };
    save_when_confirmed(
        app,
        tx,
        move |app| (app.playback.speed - next).abs() < 0.005,
        move |app| {
            app.send(DaemonReq::SaveLibrarySpeed {
                library_key: library_key.into(),
                speed: next,
            });
        },
    );
}

fn popover_chapters(s: &App, p: Paint) -> El {
    let mut chapters: Vec<&Chapter> = s
        .active_item
        .iter()
        .flat_map(|i| &i.chapters)
        .filter(|ch| ch.start_secs.is_finite() && ch.start_secs >= 0.0)
        .collect();
    chapters.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    let current = chapters
        .iter()
        .rposition(|ch| ch.start_secs <= s.playback.position_secs);

    let mut list = popover_list();
    if chapters.is_empty() {
        list = list.child(popover_note("This title has no chapters."));
    }
    for (idx, ch) in chapters.iter().enumerate() {
        let active = current == Some(idx);
        let start = ch.start_secs;
        let name = match ch.name.trim() {
            "" => format!("Chapter {}", idx + 1),
            name => name.to_string(),
        };
        let key = format!("pop-ch-{idx}");
        let mut line = popover_row(key.clone(), active, p)
            .w_full()
            .help(name.clone())
            .child(
                text(format_duration(start))
                    .font(mono(11.5, 500.0, 15.0))
                    .color(if active { amber() } else { faint() })
                    .w(58.0),
            )
            .child(popover_row_title(&name, active).grow(1.0).min_w(0.0))
            .on_press(move |app: &mut App| {
                app.touch_hud();
                if let Some(ref pl) = app.player {
                    pl.send(PlayerCmd::SeekAbsolute(start));
                }
            });
        if active {
            // Runs as the sheet opens, not when playback crosses into the next chapter.
            line = line.on_mount(move |_: &mut App, tx: &mut Tx| {
                tx.scroll_into_view_in("pop-chapters-scroll", key.clone());
            });
        }
        list = list.child(line);
    }

    let markers = s.show_chapter_markers;
    let mut tools = row().gap(10.0).center_y();
    if !chapters.is_empty() {
        tools = tools.child(popover_meta(chapters.len().to_string()));
    }
    tools = tools.child(
        hud_tool_button(
            "pop-chapters-markers-toggle",
            if markers {
                "Markers: On"
            } else {
                "Markers: Off"
            },
            None,
            markers,
            p,
        )
        .h(26.0)
        .radius(13.0)
        .px(10.0)
        .on_press(|app: &mut App| app.toggle_chapter_markers()),
    );
    popover_shell(
        s,
        p,
        "pop-chapters",
        ("Chapters", Some("C"), Some(tools)),
        380.0,
        list,
        None,
    )
}

// ---- Stats and Up Next ----

/// Until mpv describes a frame: what the library knows about the file, labelled as such.
fn waiting_stats(s: &App) -> Vec<(&'static str, String)> {
    let pb = &s.playback;
    let audio_only = !pb.tracks.is_empty() && pb.tracks.iter().all(|t| t.kind != "video");
    let status = if audio_only {
        "No video track"
    } else {
        "Waiting for first frame…"
    };
    let mut rows = vec![("Status", status.to_string())];
    let source = playing_item(s)
        .and_then(|item| item.streams.iter().find(|st| st.stream_type == "Video"))
        .filter(|_| !audio_only);
    if let Some(v) = source {
        let mut format = Vec::new();
        if !v.codec.trim().is_empty() {
            format.push(v.codec.trim().to_ascii_uppercase());
        }
        if let Some(bits) = v.bit_depth.filter(|bits| *bits > 0) {
            format.push(format!("{bits}-bit"));
        }
        if let Some(range) = v.video_range_type.as_deref().filter(|r| !r.is_empty()) {
            format.push(range.to_string());
        }
        if !format.is_empty() {
            rows.push(("Source", format.join(" · ")));
        }
        if let (Some(w @ 1..), Some(h @ 1..)) = (v.width, v.height) {
            rows.push(("Size", format!("{w}×{h}")));
        }
        if let Some(rate) = v.bit_rate.filter(|rate| *rate > 0) {
            rows.push(("Bitrate", format!("{:.2} Mb/s", rate as f64 / 1e6)));
        }
    }
    if pb.cache_ahead_secs > 0.0 {
        rows.push(("Cache", format!("{:.1}s ahead", pb.cache_ahead_secs)));
    }
    rows
}

fn measured_stats(s: &App) -> Vec<(&'static str, String)> {
    let st = &s.playback.stats;
    let text_or_na = |v: &str| {
        let v = v.trim();
        if v.is_empty() { "n/a" } else { v }.to_string()
    };
    let decoder = match st.hwdec.trim() {
        "" => "n/a".to_string(),
        "no" => "software".to_string(),
        hw if hw.ends_with("-copy") => format!("{hw} (copy-back)"),
        hw => hw.to_string(),
    };
    // Zero means mpv has no measurement, except for drops, which really can be zero.
    let measured = |known: bool, v: String| if known { v } else { "n/a".to_string() };
    vec![
        ("Video", text_or_na(&st.video_codec)),
        ("Size", text_or_na(&st.video_dims)),
        ("FPS", measured(st.fps > 0.0, format!("{:.3}", st.fps))),
        (
            "Bitrate",
            measured(
                st.bitrate_kbps > 0,
                format!("{:.2} Mb/s", st.bitrate_kbps as f64 / 1000.0),
            ),
        ),
        ("Dropped", st.dropped_frames.to_string()),
        ("Decoder", decoder),
        ("DMA-BUF", text_or_na(&st.dmabuf_format)),
        (
            "GPU",
            measured(st.gpu_pass_us > 0, format!("{} µs", st.gpu_pass_us)),
        ),
        (
            "Cache",
            format!(
                "{} · {:.1}s ahead",
                measured(st.cache_mib > 0.0, format!("{:.1} MiB", st.cache_mib)),
                s.playback.cache_ahead_secs.max(0.0)
            ),
        ),
    ]
}

/// Playback numbers, top left. Takes no input, so presses reach the video under it.
fn stats_card(s: &App, p: Paint, hud_shown: bool) -> El {
    let st = &s.playback.stats;
    let rows = if st.video_codec.trim().is_empty() && st.video_dims.trim().is_empty() {
        waiting_stats(s)
    } else {
        measured_stats(s)
    };

    let mut body = col().w_full().px(14.0).py(12.0).gap(6.0).child(
        row()
            .w_full()
            .pb(4.0)
            .center_y()
            .child(
                text("STATS FOR NERDS")
                    .font(TextStyle {
                        tracking: 0.11,
                        ..mono(10.0, 600.0, 14.0)
                    })
                    .color(amber()),
            )
            .child(spacer())
            .child(hud_keycap("I", p)),
    );
    for (label, value) in rows {
        body = body.child(
            row()
                .w_full()
                .gap(12.0)
                .child(
                    text(label)
                        .font(mono(10.5, 500.0, 15.0))
                        .color(faint())
                        .w(64.0),
                )
                .child(
                    text(value)
                        .font(mono(10.5, 500.0, 15.0))
                        .color(ivory())
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap()
                        .max_lines(2),
                ),
        );
    }

    maybe_motion(
        glass_popover(p)
            .key("player-stats")
            .pin(
                Some(28.0),
                Some(if hud_shown { 76.0 } else { 28.0 }),
                None,
                None,
            )
            .w(320.0)
            .fill(Color::srgba_u8(14, 14, 17, 212))
            .backdrop_blur(24.0)
            .inert()
            .child(body),
        p,
    )
}

/// The next episode, bottom right. Hidden while a popover occupies the same corner.
fn up_next_card(s: &App, p: Paint, bottom: f32) -> Option<El> {
    // Short windows get a smaller card, so it stays clear of the title bar.
    let w: f32 = if s.win_h < 580.0 { 280.0 } else { 320.0 };

    let (next, left, auto) = s.up_next_countdown.as_ref()?;
    let pb = &s.playback;
    let status = if *auto {
        format!("playing in {:.0}s", left.max(0.0).ceil())
    } else if pb.syncplay_group_id.is_some() {
        "waiting for you".to_string()
    } else if pb.paused && !pb.eof_reached {
        "paused".to_string()
    } else if pb.buffering && !pb.eof_reached {
        "buffering".to_string()
    } else if s.scrub_preview_secs.is_some() || s.dialog.is_some() || s.palette.is_open() {
        "on hold".to_string()
    } else {
        "loading…".to_string()
    };

    let (art_id, kind, width) = super::card_art_spec(next, true);
    let mut still = el()
        .key(format!("up-next-still-{}", next.id))
        .w_full()
        .h(w * 9.0 / 16.0)
        .fill(Color::srgb(0x1b1a1d));
    if let Some(img) = s.get_artwork(art_id, kind, width) {
        still = still.child(
            el().w_full()
                .h_full()
                .pixels_fit(img.pixels(), SurfaceFit::Fill),
        );
    } else {
        let art_id = art_id.to_owned();
        still = still.on_visible(move |app: &mut App, visible, _| {
            if visible {
                app.request_artwork(&art_id, kind, width);
            }
        });
    }

    let title = crate::theme::clean_episode_title(
        &next.name,
        next.series_name.as_deref(),
        next.episode_number,
    );
    let place = [next.series_name.clone(), next.episode_code()]
        .into_iter()
        .flatten()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" · ");

    let mut details = col().w_full().px(14.0).pt(11.0).pb(14.0).gap(4.0).child(
        row()
            .w_full()
            .center_y()
            .child(
                text("UP NEXT")
                    .font(TextStyle {
                        tracking: 0.11,
                        ..sans(10.5, 650.0, 14.0)
                    })
                    .color(amber()),
            )
            .child(spacer())
            .child(text(status).font(mono(11.0, 500.0, 14.0)).color(muted())),
    );
    if !place.is_empty() {
        details = details.child(
            text(place)
                .font(num(11.5, 450.0, 15.0))
                .color(muted())
                .truncate(),
        );
    }
    details = details
        .child(
            text(title)
                .font(serif(16.0, 600.0, 20.0))
                .color(ivory())
                .wrap()
                .max_lines(2),
        )
        .child(
            row()
                .w_full()
                .pt(6.0)
                .gap(8.0)
                .child(
                    primary_cta("hud-up-next-play", "Play Now", Some("Enter"), p)
                        .border(p.hair, Color::WHITE.alpha(0.32))
                        .px(10.0)
                        .h(34.0)
                        .grow(1.0)
                        .justify_center()
                        .on_press(|app: &mut App| {
                            app.play_up_next();
                        }),
                )
                .child(
                    glass_cta("hud-up-next-cancel", "Cancel", Some("Esc"))
                        .px(10.0)
                        .h(34.0)
                        .on_press(|app: &mut App| {
                            app.dismiss_up_next();
                        }),
                ),
        );

    Some(
        glass_popover(p)
            .key("up-next-card")
            .pin(None, None, Some(28.0), Some(bottom))
            .w(w)
            .fill(Color::srgba_u8(14, 14, 17, 214))
            .backdrop_blur(24.0)
            // Swallows presses on the card body, which would otherwise pause the video.
            .on_press(|_app: &mut App| {})
            .child(
                crate::theme::clipped_content(
                    crate::theme::SHEET_RADIUS,
                    col().w_full().child(still).child(details),
                )
                .flex_basis_frac(1.0),
            )
            .child(crate::theme::specular_rim(crate::theme::SHEET_RADIUS, p.hair).inert()),
    )
}

// ---- Silky Corner PiP Mini-Player (328 × 224) ----

pub fn pip_overlay(s: &App, p: Paint) -> Option<El> {
    if !s.pip_mode || !s.playback.active || s.route == Route::Player {
        return None;
    }

    let pb = &s.playback;
    let w = 328.0;
    let h = 224.0;
    let duration = shown_duration(s);
    let frac = duration.map_or(0.0, |total| {
        (pb.position_secs / total).clamp(0.0, 1.0) as f32
    });

    let display_title = clean_display_title(if !pb.title.is_empty() {
        pb.title.as_str()
    } else {
        s.active_item
            .as_ref()
            .map(|i| i.name.as_str())
            .unwrap_or("Now Playing")
    });
    let timecode = if let Some(total) = duration {
        format!(
            "{} / {}",
            format_duration(pb.position_secs),
            format_duration(total)
        )
    } else {
        format_duration(pb.position_secs)
    };

    let footer_gradient = col()
        .key("pip-footer")
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .w_full()
        .pt(22.0)
        .pb(9.0)
        .px(10.0)
        .linear_gradient(
            PI,
            [
                (0.00, Color::srgb(0x09090b).alpha(0.00)),
                (0.36, Color::srgb(0x09090b).alpha(0.76)),
                (1.00, Color::srgb(0x09090b).alpha(0.95)),
            ],
        )
        .on_press(|_app: &mut App| {})
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    col()
                        .key("pip-title-expand")
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(1.0)
                        .cursor(Cursor::Pointer)
                        .on_press(|app: &mut App| app.navigate(Route::Player))
                        .child(
                            text(display_title)
                                .font(sans(12.0, 600.0, 15.0))
                                .color(ivory())
                                .truncate(),
                        )
                        .child(
                            text(timecode)
                                .font(mono(10.5, 500.0, 13.0))
                                .color(muted())
                                .truncate(),
                        ),
                )
                .child(
                    pip_icon_btn("pip-rewind", "↺", false)
                        .on_press(|app: &mut App| app.trigger_line_rewind()),
                )
                .child(
                    pip_icon_btn("pip-toggle", if pb.paused { "▶" } else { "❚❚" }, false).on_press(
                        |app: &mut App| {
                            if let Some(ref pl) = app.player {
                                pl.send(PlayerCmd::TogglePause);
                            }
                        },
                    ),
                )
                .child(
                    pip_icon_btn("pip-expand", "⤢", false)
                        .on_press(|app: &mut App| app.navigate(Route::Player)),
                )
                .child(
                    pip_icon_btn("pip-stop", "✕", true)
                        .on_press(|app: &mut App| app.stop_playback()),
                ),
        );

    let progress_hairline = el()
        .key("pip-progress-rail")
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .h(2.5)
        .fill(Color::WHITE.alpha(0.14))
        .inert()
        .child(
            el().absolute(0.0, 0.0)
                .w_frac(frac)
                .h_full()
                .fill(p.spec.accent),
        );

    Some(
        crate::theme::shadow_carrier(p)
            .key("pip-dock")
            .size(w, h)
            .fill(Color::BLACK)
            .motion(motion::SNAPPY)
            .child(crate::theme::clipped_content(
                crate::theme::SHEET_RADIUS,
                el().size(w, h)
                    .child(
                        el().key("pip-surface")
                            .w_full()
                            .h_full()
                            .fill(Color::BLACK)
                            .cursor(Cursor::Pointer)
                            .native_surface(&s.surface, SurfaceFit::Fit)
                            .on_press(|app: &mut App| app.navigate(Route::Player)),
                    )
                    .child(footer_gradient)
                    .child(progress_hairline),
            ))
            // Above the video, so the rim is not covered by it.
            .child(crate::theme::specular_rim(crate::theme::SHEET_RADIUS, p.hair).inert()),
    )
}

// ---- Local Helpers ----

fn toggle_popover(app: &mut App, target: PlayerPopover) {
    app.touch_hud();
    app.player_popover = if app.player_popover == target {
        PlayerPopover::None
    } else {
        target
    };
}

fn hud_keycap(label: &str, p: Paint) -> El {
    if p.dark() {
        return keycap(label, p);
    }
    row()
        .h(18.0)
        .min_w(18.0)
        .px(5.0)
        .radius(5.0)
        .fill(Color::WHITE.alpha(0.09))
        .border(1.0, Color::WHITE.alpha(0.16))
        .center_y()
        .justify_center()
        .child(
            text(label.to_string())
                .font(mono(10.5, 500.0, 14.0))
                .color(muted()),
        )
}

fn hud_tool_button(
    key: impl Into<String>,
    label: impl Into<String>,
    shortcut: Option<&str>,
    active: bool,
    p: Paint,
) -> El {
    let mut r = row()
        .key(key.into())
        .h(32.0)
        .px(11.0)
        .gap(7.0)
        .radius(8.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .motion(motion::SNAPPY)
        .fill(if active {
            p.spec.accent.alpha(0.18)
        } else {
            Color::WHITE.alpha(0.07)
        })
        .hover_fill(if active {
            p.spec.accent.alpha(0.26)
        } else {
            Color::WHITE.alpha(0.15)
        })
        .border(
            1.0,
            if active {
                p.spec.accent.alpha(0.55)
            } else {
                Color::WHITE.alpha(0.10)
            },
        )
        .child(
            text(label.into())
                .font(sans(12.5, if active { 600.0 } else { 500.0 }, 16.0))
                .color(if active { ivory() } else { muted() }),
        );
    if let Some(sc) = shortcut {
        r = r.child(hud_keycap(sc, p));
    }
    r
}

fn pip_icon_btn(key: &str, glyph: &str, danger: bool) -> El {
    row()
        .key(key.to_string())
        .size(26.0, 26.0)
        .radius(6.0)
        .center()
        .cursor(Cursor::Pointer)
        .motion(motion::SNAPPY)
        .fill(Color::WHITE.alpha(0.10))
        .hover_fill(if danger {
            crimson().alpha(0.32)
        } else {
            Color::WHITE.alpha(0.22)
        })
        .border(1.0, Color::WHITE.alpha(0.12))
        .child(
            text(glyph.to_string())
                .font(sans(11.5, 600.0, 14.0))
                .color(ivory()),
        )
}

fn active_dot(active: bool) -> El {
    if active {
        el().size(6.0, 6.0)
            .radius(3.0)
            .fill(amber())
            .shadow(0.0, 6.0, amber().alpha(0.75))
    } else {
        el().size(6.0, 6.0)
            .radius(3.0)
            .border(1.0, Color::WHITE.alpha(0.18))
    }
}

fn active_chapter(item: Option<&MediaItem>, pos_secs: f64) -> Option<&Chapter> {
    let chapters = &item?.chapters;
    chapters
        .iter()
        .filter(|ch| ch.start_secs >= 0.0 && ch.start_secs <= pos_secs)
        .max_by(|a, b| a.start_secs.total_cmp(&b.start_secs))
}

fn format_speed(sp: f64) -> String {
    let rounded = (sp * 100.0).round() as i32;
    if rounded % 10 == 0 {
        format!("{sp:.1}x")
    } else {
        format!("{sp:.2}x")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cinema() -> rune::Runtime<App> {
        cinema_at(760.0, 520.0)
    }

    fn cinema_at(w: f32, h: f32) -> rune::Runtime<App> {
        let mut app = App::new();
        app.route = Route::Player;
        app.playback.active = true;
        app.playback.duration_secs = 120.0;
        app.active_item = Some(MediaItem::default());
        app.win_w = w;
        app.win_h = h;
        let size = (app.win_w, app.win_h);
        let spec = rune::AppSpec {
            fonts: crate::fonts::FONTS,
            families: crate::fonts::FAMILIES,
            ..rune::AppSpec::new("cinema-test", size, App::new, crate::view)
        };
        let mut rt = rune::App::new(spec).headless_runtime(size, rune::Env::new(true, 1.0));
        rt.state = app;
        rt.update(|_, _| {});
        rt
    }

    fn bounds(rt: &rune::Runtime<App>, key: &str) -> [f32; 4] {
        let [x, y, w, h] = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
            .target;
        assert!(
            x >= 0.0 && y >= 0.0 && w >= 24.0 && h >= 24.0,
            "{key}: {x} {y} {w} {h}"
        );
        assert!(
            x + w <= rt.state.win_w && y + h <= rt.state.win_h,
            "{key}: {x} {y} {w} {h}"
        );
        [x, y, w, h]
    }

    #[test]
    fn compact_hud_keeps_title_and_rewind_clear_of_controls() {
        let mut rt = cinema();
        rt.update(|s, _| {
            s.playback.title = "Episode 1".into();
            s.playback.subtitle_line = "Nichijou: My Ordinary Life · S01E01 · Chapitre 1".into();
            s.rewind_cue_banner = Some((
                "What are you talking about?".into(),
                std::time::Instant::now(),
            ));
        });
        rt.frame(1. / 60.);
        assert_eq!(bounds(&rt, "hud-top")[3], 112.);
        let [x, _, w, h] = bounds(&rt, "hud-title");
        assert!(h >= 38. && x + w <= bounds(&rt, "hud-telemetry")[0]);
        let [_, y, _, h] = bounds(&rt, "rewind-cue-banner");
        assert!(y + h <= rt.state.win_h - 112.);
        assert!(y + h < bounds(&rt, "scrub-track")[1]);
    }

    #[test]
    fn hover_preview_card_clamps_at_both_edges_and_shows_cached_frame() {
        use rune::ImageCache;
        use std::sync::Arc;

        let mut rt = cinema();
        rt.frame(1.0 / 60.0);
        let [tx, ty, tw, th] = bounds(&rt, "scrub-track");
        let y = ty + th / 2.0;
        let margin = 28.0;

        // With no frame cached yet, the card keeps its shape, clamps at the left edge and draws
        // the fallback dot.
        rt.pointer_move(tx + 1.0, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.preview_inflight.contains(&(String::new(), 0)));
        let [lx, ly, lw, lh] = bounds(&rt, "scrub-preview-card");
        assert!(
            (lw - 192.0).abs() < 0.5 && (lh - 108.0).abs() < 0.5,
            "card {lw}x{lh}"
        );
        assert!(
            lx >= margin - 0.5 && lx + lw <= rt.state.win_w - margin + 0.5,
            "left edge x={lx} w={lw}"
        );
        assert!(ly >= margin - 0.5, "card top {ly}");
        assert!(rt.find("scrub-preview-dot").is_some());
        assert!(rt.find("scrub-preview-image").is_none());

        // Cached frames for both ends of the 120 s timeline.
        rt.update(|s, _| {
            let cache = ImageCache::new(Arc::new(|| {}));
            let frame = |pixel: [u8; 4]| cache.rgba(192, 108, pixel.repeat(192 * 108));
            let item = s.active_item.as_mut().unwrap();
            item.chapters.push(Chapter {
                name: "Opening credits".into(),
                start_secs: 0.0,
            });
            s.show_chapter_markers = true;
            let id = item.id.clone();
            s.preview_thumbs
                .insert((id.clone(), 0), frame([255, 0, 0, 255]));
            s.preview_thumbs.insert((id, 120), frame([0, 255, 0, 255]));
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.find("scrub-preview-image").is_some());
        assert!(rt.find("scrub-preview-dot").is_none());
        assert!(rt.find("scrub-preview-pill").is_some());
        assert!(rt.find("scrub-preview-chapter").is_some());
        rt.update(|s, _| s.toggle_chapter_markers());

        // The right edge clamps the other way and still shows its cached frame.
        rt.pointer_move(tx + tw - 1.0, y);
        rt.frame(1.0 / 60.0);
        let [rx, ry, rw, rh] = bounds(&rt, "scrub-preview-card");
        assert!(
            (rw - 192.0).abs() < 0.5 && (rh - 108.0).abs() < 0.5,
            "card {rw}x{rh}"
        );
        assert!(
            rx >= margin - 0.5 && rx + rw <= rt.state.win_w - margin + 0.5,
            "right edge x={rx} w={rw}"
        );
        assert!(ry >= margin - 0.5, "card top {ry}");
        assert!(rx > lx, "card follows the pointer across the track");
        assert!(rt.find("scrub-preview-chapter").is_none());
        assert!(rt.find("scrub-preview-image").is_some());
        assert!(rt.find("scrub-preview-dot").is_none());
    }

    #[test]
    fn minimum_width_keeps_transport_targets_inside_the_window() {
        for width in [760.0, 840.0, 1090.0, 1180.0, 1350.0, 1500.0, 1650.0] {
            let mut rt = cinema_at(width, 520.0);
            rt.update(|s, _| {
                s.playback.position_secs = 5_000.0;
                s.playback.duration_secs = 10_000.0;
                s.playback.volume = 100.0;
                s.playback.speed = 1.25;
                s.playback.secondary_subtitle_index = Some(2);
                s.playback.clip_mark_in = Some(4_000.0);
                s.active_item.as_mut().unwrap().chapters.push(Chapter {
                    name: "Opening credits".into(),
                    ..Default::default()
                });
            });
            for mark_out in [None, Some(4_030.0)] {
                rt.update(|s, _| s.playback.clip_mark_out = mark_out);
                rt.frame(1.0 / 60.0);
                let mut right = 0.0;
                for key in [
                    "hud-play-toggle",
                    "hud-line-rewind",
                    "hud-back-10",
                    "hud-fwd-10",
                    "hud-mute",
                    "hud-volume",
                    "hud-clip",
                    "hud-clip-clear",
                    "hud-chapters",
                    "hud-speed",
                    "hud-video",
                    "hud-audio-out",
                    "hud-tracks",
                    "hud-next",
                    "hud-fullscreen",
                ] {
                    let [x, _, w, _] = bounds(&rt, key);
                    assert!(x >= right, "{key} overlaps at {width}");
                    right = x + w;
                }
            }
        }
    }

    #[test]
    fn cursor_hides_when_hud_fades_and_returns_on_move() {
        let mut rt = cinema();
        rt.pointer_move(300.0, 200.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.cursor(), Cursor::Default);

        rt.update(|s, _| {
            s.playback.paused = false;
            s.hud_visible = false;
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.cursor(), Cursor::Hidden);

        rt.pointer_move(305.0, 200.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.cursor(), Cursor::Default);
    }

    #[test]
    fn hover_and_drag_preview_without_moving_playback_or_clip_marks() {
        let mut rt = cinema();
        rt.update(|s, _| {
            s.playback.clip_mark_in = Some(5.0);
            s.playback.clip_mark_out = Some(15.0);
        });
        rt.frame(1.0 / 60.0);
        let [x, y, w, h] = bounds(&rt, "scrub-track");
        let y = y + h / 2.0;
        rt.pointer_move(x + w / 4.0, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("scrub-preview-pill").is_some());
        assert_eq!(rt.state.scrub_preview_secs, None);
        rt.pointer_down(x + w / 4.0, y);
        rt.pointer_move(x + w * 0.75, y);
        rt.frame(1.0 / 60.0);
        assert!((rt.state.scrub_preview_secs.unwrap() - 90.0).abs() < 0.1);
        assert!(rt.state.preview_inflight.contains(&(String::new(), 90)));
        assert_eq!(rt.state.playback.position_secs, 0.0);
        rt.pointer_up(x + w * 0.75, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.scrub_preview_secs, None);
        rt.click("hud-clip");
        assert_eq!(rt.state.playback.clip_mark_out, Some(15.0));
    }

    #[test]
    fn stats_and_countdown_fit_with_hidden_hud() {
        let mut rt = cinema();
        rt.update(|s, _| {
            s.hud_visible = false;
            s.stats_for_nerds = true;
            s.up_next_countdown = Some((MediaItem::default(), 7.0, true));
        });
        settle(&mut rt);
        let elements = rt.elements();
        let top = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("hud-top"))
            .expect("hud-top stays mounted for fade-out");
        assert!(top.opacity < 0.02, "hud-top should fade to 0.0 when hidden");
        let [x, _, w, _] = bounds(&rt, "player-stats");
        assert!(x + w < bounds(&rt, "up-next-card")[0]);
        rt.update(|s, _| s.touch_hud());
        settle(&mut rt);
        bounds(&rt, "hud-up-next-play");
        bounds(&rt, "hud-up-next-cancel");
        rt.click("hud-up-next-cancel");
        assert!(rt.state.up_next_countdown.is_none());
    }

    #[test]
    fn skip_pill_fades_when_idle_and_reappears_on_hud_touch() {
        let mut rt = cinema();
        rt.update(|s, _| {
            s.active_segments.push(runefin_core::models::MediaSegment {
                id: "intro-1".into(),
                kind: "Intro".into(),
                start_secs: 0.0,
                end_secs: 90.0,
                source: "jellyfin".into(),
            });
            s.playback.position_secs = 20.0;
            s.playback.paused = false;
            s.hud_visible = false;
            s.skip_pill_segment = Some((
                "Intro:0.0".into(),
                std::time::Instant::now() - Duration::from_secs(6),
            ));
            s.skip_pill_visible = false;
        });
        settle(&mut rt);
        let pill_hidden = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("skip-segment-pill"))
            .expect("skip pill mounted while inside intro");
        assert!(pill_hidden.opacity < 0.02, "skip pill fades out after 5s");

        rt.update(|s, _| s.touch_hud());
        settle(&mut rt);
        let pill_shown = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("skip-segment-pill"))
            .expect("skip pill mounted");
        assert!(
            pill_shown.opacity > 0.98,
            "skip pill returns on cursor/HUD activity"
        );
    }

    #[test]
    fn live_sidecar_and_secondary_targets_stay_mounted() {
        let mut rt = cinema();
        rt.update(|s, _| {
            s.playback.item_id = Some("episode".into());
            s.active_item.as_mut().unwrap().id = "episode".into();
            s.playback.load_gen = 7;
            s.playback.tracks = vec![runefin_core::MpvTrack {
                id: 42,
                kind: "sub".into(),
                title: Some("English".into()),
                codec: Some("srt".into()),
                external: true,
                is_forced: true,
                ..Default::default()
            }];
        });
        rt.click("hud-tracks");
        for key in [
            "pop-sub-42",
            "pop-sub-sec-42",
            "pop-sub-off",
            "pop-delay-reset",
        ] {
            rt.click(key);
            assert_eq!(rt.state.player_popover, PlayerPopover::Tracks, "{key}");
        }
        assert!(rt.state.playback.subtitle_index.is_none());
        assert!(rt.state.active_decision.is_none());
    }

    #[test]
    fn outside_press_dismisses_without_activating_the_control_below() {
        let mut rt = cinema();
        rt.click("hud-speed");
        assert_eq!(rt.state.player_popover, PlayerPopover::Speed);
        rt.click("pop-speed-0");
        assert_eq!(rt.state.player_popover, PlayerPopover::Speed);
        rt.click("hud-telemetry");
        assert_eq!(rt.state.player_popover, PlayerPopover::None);
        assert!(!rt.state.stats_for_nerds);
        rt.click("hud-telemetry");
        assert!(rt.state.stats_for_nerds);
    }

    const PANELS: [(PlayerPopover, &str, &str); 5] = [
        (PlayerPopover::Tracks, "hud-tracks", "pop-tracks"),
        (PlayerPopover::AudioOutput, "hud-audio-out", "pop-audio"),
        (PlayerPopover::Speed, "hud-speed", "pop-speed"),
        (PlayerPopover::Chapters, "hud-chapters", "pop-chapters"),
        (PlayerPopover::Video, "hud-video", "pop-video"),
    ];

    fn add_chapters(rt: &mut rune::Runtime<App>, count: usize) {
        rt.update(|s, _| {
            s.active_item.as_mut().unwrap().chapters = (0..count)
                .map(|i| Chapter {
                    start_secs: i as f64 * 5.0,
                    name: String::new(),
                })
                .collect();
        });
        settle(rt);
    }

    fn settle(rt: &mut rune::Runtime<App>) {
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn tap_at(rt: &mut rune::Runtime<App>, x: f32, y: f32) {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn video_sheet_applies_live_settings_and_keeps_playing() {
        let mut rt = cinema();
        rt.update(|s, _| {
            s.playback.paused = false;
            s.playback.gpu_pass_us = 2_500;
            s.show_chapter_markers = true;
        });
        rt.click("hud-video");
        settle(&mut rt);
        assert_eq!(rt.state.player_popover, PlayerPopover::Video);
        for (i, preset) in ShaderPreset::ALL.into_iter().enumerate().rev() {
            rt.click(&format!("pop-shader-{i}"));
            assert_eq!(rt.state.playback.shader_preset, preset);
        }
        let [x, y, w, h] = bounds(&rt, "pop-video");
        rt.wheel(x + w / 2.0, y + h / 2.0, -500.0);
        settle(&mut rt);
        for (i, mode) in ToneMapping::ALL.into_iter().enumerate().rev() {
            rt.click(&format!("pop-tonemap-{i}"));
            assert_eq!(rt.state.playback.hdr_tone_mapping, mode);
        }
        rt.click("pop-video-chapter-markers");
        assert!(!rt.state.show_chapter_markers);
        assert_eq!(rt.state.player_popover, PlayerPopover::Video);
        tap_at(&mut rt, 80.0, 240.0);
        assert_eq!(rt.state.player_popover, PlayerPopover::None);
        assert!(!rt.state.playback.paused);
    }

    #[test]
    fn hiding_chapter_markers_keeps_segments_and_chapter_navigation() {
        let mut rt = cinema();
        rt.update(|s, _| {
            s.show_chapter_markers = true;
            s.playback.position_secs = 20.0;
            s.active_item.as_mut().unwrap().chapters.push(Chapter {
                start_secs: 10.0,
                name: "Opening credits".into(),
            });
            s.active_segments.push(runefin_core::models::MediaSegment {
                id: "intro".into(),
                kind: "Intro".into(),
                start_secs: 10.0,
                end_secs: 40.0,
                source: "jellyfin".into(),
            });
        });
        settle(&mut rt);
        assert!(rt.find("ch-tick-0").is_some());
        assert!(rt.find("hud-subtitle").is_some());
        rt.click("hud-chapters");
        settle(&mut rt);
        rt.click("pop-chapters-markers-toggle");
        settle(&mut rt);
        assert!(!rt.state.show_chapter_markers);
        assert!(rt.find("ch-tick-0").is_none());
        assert!(rt.find("hud-subtitle").is_none());
        assert!(rt.find("seg-band-0").is_some());
        bounds(&rt, "pop-ch-0");
        rt.click("pop-ch-0");
        assert_eq!(rt.state.player_popover, PlayerPopover::Chapters);
        rt.click("pop-chapters-markers-toggle");
        settle(&mut rt);
        assert!(rt.state.show_chapter_markers);
        assert!(rt.find("ch-tick-0").is_some());
        assert!(rt.find("hud-subtitle").is_some());
    }

    /// No engine runs here, so a leaked play/pause press is not observable. Every other control
    /// under the backdrop would change the state checked below.
    #[test]
    fn every_sheet_keeps_inside_presses_and_consumes_outside_ones() {
        for (w, h) in [(800.0, 600.0), (1360.0, 860.0)] {
            let mut rt = cinema_at(w, h);
            add_chapters(&mut rt, 3);
            for (panel, button, sheet) in PANELS {
                let at = format!("{sheet} at {w}x{h}");
                rt.click(button);
                settle(&mut rt);
                assert_eq!(rt.state.player_popover, panel, "{at}");
                let [x, y, _, sheet_h] = bounds(&rt, sheet);
                for (px, py) in [(x + 60.0, y + 22.0), (x + 5.0, y + sheet_h / 2.0)] {
                    tap_at(&mut rt, px, py);
                    assert_eq!(rt.state.player_popover, panel, "inside {at}");
                }
                rt.click(&format!("{sheet}-close"));
                assert_eq!(rt.state.player_popover, PlayerPopover::None, "{at}");

                for outside in [
                    "video",
                    button,
                    "hud-telemetry",
                    "hud-stop",
                    "hud-play-toggle",
                    "hud-mute",
                    "hud-clip",
                    "scrub-track",
                ] {
                    rt.click(button);
                    rt.frame(1.0 / 60.0);
                    assert_eq!(rt.state.player_popover, panel, "{at}");
                    if outside == "video" {
                        tap_at(&mut rt, w * 0.2, h * 0.42);
                    } else {
                        rt.click(outside);
                    }
                    let s = &rt.state;
                    assert_eq!(s.player_popover, PlayerPopover::None, "{outside}, {at}");
                    assert!(s.playback.active && s.active_item.is_some(), "{at}");
                    assert_eq!(s.route, Route::Player, "{outside}, {at}");
                    assert!(!s.stats_for_nerds, "{outside}, {at}");
                    assert!(!s.playback.muted, "{outside}, {at}");
                    assert_eq!(s.playback.clip_mark_in, None, "{outside}, {at}");
                    assert_eq!(s.scrub_preview_secs, None, "{outside}, {at}");
                    assert!(PENDING_SEEK.get().is_none(), "{outside}, {at}");
                }
            }
        }
    }

    #[test]
    fn a_tall_sheet_unpaints_the_pills_it_covers_but_keeps_them_mounted() {
        for (size, shown) in [((760.0, 520.0), 0.0), ((800.0, 600.0), 1.0)] {
            let mut rt = cinema_at(size.0, size.1);
            rt.click("hud-tracks");
            settle(&mut rt);
            for key in ["hud-telemetry", "hud-stop"] {
                let elements = rt.elements();
                let pill = elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key}"));
                assert!((pill.opacity - shown).abs() < 0.02, "{key} at {size:?}");
            }
        }
    }

    #[test]
    fn chapters_hint_shows_only_while_rows_are_hidden_below() {
        let mut rt = cinema();
        add_chapters(&mut rt, 3);
        rt.click("hud-chapters");
        settle(&mut rt);
        assert!(rt.find("pop-chapters-more").is_none());

        add_chapters(&mut rt, 24);
        assert!(rt.find("pop-chapters-more").is_some());
        let [x, y, w, h] = bounds(&rt, "pop-chapters");
        rt.wheel(x + w / 2.0, y + h / 2.0, -5_000.0);
        settle(&mut rt);
        assert!(rt.find("pop-chapters-more").is_none());
        // The layout target is unscrolled. Check the painted row.
        let last = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("pop-ch-23"))
            .unwrap()
            .rect;
        assert!(
            last[1] >= y + POPOVER_HEADER_H && last[1] + last[3] <= y + h,
            "{last:?}"
        );
    }

    #[test]
    fn library_runtime_fills_in_until_the_engine_knows_the_duration() {
        let mut app = App::new();
        app.playback.item_id = Some("film".into());
        app.playback.duration_secs = 0.0;
        assert_eq!(shown_duration(&app), None);
        app.active_item = Some(MediaItem {
            id: "film".into(),
            runtime_secs: 5_940.0,
            ..Default::default()
        });
        assert_eq!(shown_duration(&app), Some(5_940.0));
        app.playback.duration_secs = 5_932.5;
        assert_eq!(shown_duration(&app), Some(5_932.5));
        app.playback.duration_secs = 0.0;
        app.playback.item_id = Some("another".into());
        assert_eq!(shown_duration(&app), None);
    }

    #[test]
    fn stats_wait_for_a_frame_with_library_metadata() {
        let mut app = App::new();
        app.active_item = Some(MediaItem {
            streams: vec![runefin_core::models::MediaStream {
                stream_type: "Video".into(),
                codec: "hevc".into(),
                bit_depth: Some(10),
                width: Some(1920),
                height: Some(804),
                ..Default::default()
            }],
            ..Default::default()
        });
        let rows = waiting_stats(&app);
        assert_eq!(rows[0].1, "Waiting for first frame…");
        assert!(rows.contains(&("Source", "HEVC · 10-bit".into())));
        assert!(rows.contains(&("Size", "1920×804".into())));
        assert!(rows.iter().all(|(_, value)| value != "n/a"));
    }

    #[test]
    fn audio_sinks_are_listed_once_and_keep_the_active_name() {
        let devs: Vec<_> = [
            "auto",
            "pulse/usb-dac",
            "pipewire/usb-dac",
            "pipewire/usb-dac.2",
            "alsa/speex",
        ]
        .map(|name| AudioDeviceInfo {
            name: name.into(),
            description: match name {
                "auto" => "System default",
                "pipewire/usb-dac.2" => "  usb   DAC ",
                _ => "USB DAC",
            }
            .into(),
        })
        .into();
        let names = |current: &str| -> Vec<String> {
            distinct_audio_devices(&devs, current)
                .into_iter()
                .map(|d| d.name)
                .collect()
        };
        assert_eq!(names("auto"), ["auto", "pipewire/usb-dac"]);
        assert_eq!(names("pulse/usb-dac"), ["auto", "pulse/usb-dac"]);
        assert_eq!(names("pipewire/usb-dac.2"), ["auto", "pipewire/usb-dac.2"]);
        assert!(names("alsa/speex").contains(&"alsa/speex".to_string()));
    }
}
