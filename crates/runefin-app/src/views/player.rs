use std::f32::consts::PI;
use std::time::Duration;

use rune::tok::{TextStyle, motion};
use rune::{
    Color, Cursor, Drag, El, Phase, ScrollSpec, SurfaceFit, Tx, col, el, row, spacer, text,
};
use rune_ui::Paint;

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

pub fn view_fullscreen(s: &App, p: Paint) -> El {
    let pb = &s.playback;
    let hud_shown = s.hud_visible || pb.paused || s.player_popover != PlayerPopover::None;

    let mut root = el()
        .key("cinema-root")
        .w_full()
        .h_full()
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
                .native_surface(&s.surface, SurfaceFit::Fit)
                .on_press(|app: &mut App| {
                    app.touch_hud();
                    if app.player_popover != PlayerPopover::None {
                        app.player_popover = PlayerPopover::None;
                        return;
                    }
                    if let Some(ref pl) = app.player {
                        pl.send(PlayerCmd::TogglePause);
                    }
                }),
        );

    // Floating Skip Intro / Outro / SponsorBlock prompt — stays accessible even when HUD fades.
    if let Some(seg) = s.active_segment_at(pb.position_secs) {
        let label = format!("Skip {}", seg.kind.to_ascii_lowercase());
        let skip_bottom = if hud_shown { 126.0 } else { 32.0 };
        root = root.child(
            maybe_motion(
                el().key("skip-segment-pill")
                    .pin(Some(28.0), None, None, Some(skip_bottom)),
                p,
            )
            .child(
                primary_cta("skip-seg-btn", label, Some("S"), p)
                    .on_press(|app: &mut App, tx: &mut Tx| app.skip_active_segment(tx)),
            ),
        );
    }

    // Fleeting line-rewind (`a`) subtitle cue confirmation banner.
    if let Some((ref cue, _)) = s.rewind_cue_banner {
        let cue_bottom = if hud_shown { 130.0 } else { 36.0 };
        root = root.child(rewind_cue_pill(cue, cue_bottom, p));
    }

    if !hud_shown {
        return root;
    }

    // Top feathered HUD bar
    root = root.child(build_top_hud(s, p));

    // Bottom feathered HUD bar (timeline + transport + cinema tools)
    root = root.child(build_bottom_hud(s, p));

    // Inline floating popover anchored cleanly above the bottom HUD right cluster
    if s.player_popover != PlayerPopover::None {
        root = root.child(build_popover(s, p));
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
    let display_title = clean_display_title(raw_title);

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
    if let Some(ch) = active_chapter(s.active_item.as_ref(), pb.position_secs)
        && !ch.name.trim().is_empty()
    {
        sub_parts.push(ch.name.trim().to_string());
    }
    let subtitle_line = sub_parts.join(" · ");

    let telemetry = build_telemetry_text(s);
    let dot_color = if pb.buffering { amber() } else { emerald() };

    let telemetry_pill = row()
        .key("hud-telemetry")
        .h(32.0)
        .px(12.0)
        .gap(8.0)
        .radius(8.0)
        .center_y()
        .backdrop_blur(14.0)
        .fill(Color::srgba_u8(12, 12, 15, 176))
        .border(1.0, Color::WHITE.alpha(0.10))
        .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color).shadow(
            0.0,
            6.0,
            dot_color.alpha(0.70),
        ))
        .child(
            text(telemetry)
                .font(mono(11.0, 500.0, 14.0))
                .color(if pb.buffering { amber() } else { muted() }),
        );

    let stop_btn = maybe_motion(
        row()
            .key("hud-stop")
            .h(32.0)
            .px(12.0)
            .radius(8.0)
            .center_y()
            .cursor(Cursor::Pointer)
            .fill(Color::WHITE.alpha(0.07))
            .hover_fill(crimson().alpha(0.24))
            .border(1.0, Color::WHITE.alpha(0.11))
            .hover_border(crimson().alpha(0.55))
            .child(text("Stop").font(sans(12.5, 500.0, 16.0)).color(ivory()))
            .on_press(|app: &mut App| app.stop_playback()),
        p,
    );

    let mut title_col = col().grow(1.0).min_w(0.0).gap(2.0).child(
        text(display_title)
            .font(serif(19.0, 600.0, 23.0))
            .color(ivory())
            .truncate(),
    );
    if !subtitle_line.is_empty() {
        title_col = title_col.child(
            text(subtitle_line)
                .font(num(12.0, 450.0, 16.0))
                .color(muted())
                .truncate(),
        );
    }

    hud_top_gradient()
        .key("hud-top")
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .pb(36.0)
        .on_press(|app: &mut App| {
            app.touch_hud();
            if app.player_popover != PlayerPopover::None {
                app.player_popover = PlayerPopover::None;
            }
        })
        .child(
            row()
                .w_full()
                .px(28.0)
                .pt(20.0)
                .gap(16.0)
                .center_y()
                .child(
                    glass_cta("hud-back-pip", "← Library", Some("Esc")).on_press(
                        |app: &mut App| {
                            let prev = app.prev_route.clone();
                            app.navigate(prev);
                        },
                    ),
                )
                .child(title_col)
                .child(telemetry_pill)
                .child(stop_btn),
        )
}

fn build_bottom_hud(s: &App, p: Paint) -> El {
    let pb = &s.playback;
    let display_pos = s.scrub_preview_secs.unwrap_or(pb.position_secs);
    let duration = pb.duration_secs.max(0.0);
    let remaining = (duration - display_pos).max(0.0);

    let timeline_row = row()
        .key("hud-timeline-row")
        .w_full()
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
            row().min_w(60.0).justify_end().child(
                text(format!("-{}", format_duration(remaining)))
                    .font(mono(12.0, 500.0, 16.0))
                    .color(muted()),
            ),
        );

    let play_btn = primary_cta(
        "hud-play-toggle",
        if pb.paused {
            "▶  Play"
        } else {
            "❚❚  Pause"
        },
        Some("Space"),
        p,
    )
    .h(34.0)
    .px(14.0)
    .on_press(|app: &mut App| {
        app.touch_hud();
        if let Some(ref pl) = app.player {
            pl.send(PlayerCmd::TogglePause);
        }
    });

    let line_rewind_btn = hud_tool_button("hud-line-rewind", "↺  Prev Line", Some("A"), false, p)
        .on_press(|app: &mut App| app.trigger_line_rewind());

    let back_10_btn =
        hud_tool_button("hud-back-10", "-10s", None, false, p).on_press(|app: &mut App| {
            app.touch_hud();
            if let Some(ref pl) = app.player {
                pl.send(PlayerCmd::SeekRelative(-10.0));
            }
        });

    let fwd_10_btn =
        hud_tool_button("hud-fwd-10", "+10s", None, false, p).on_press(|app: &mut App| {
            app.touch_hud();
            if let Some(ref pl) = app.player {
                pl.send(PlayerCmd::SeekRelative(10.0));
            }
        });

    let vol_label = if pb.muted {
        "Muted".to_string()
    } else {
        format!("Vol {:.0}%", pb.volume.clamp(0.0, 150.0))
    };
    let mute_btn =
        hud_tool_button("hud-mute", vol_label, None, pb.muted, p).on_press(|app: &mut App| {
            app.touch_hud();
            if let Some(ref pl) = app.player {
                pl.send(PlayerCmd::ToggleMute);
            }
        });

    // Clip A-B trigger
    let (clip_label, clip_sc, clip_active) = match (pb.clip_mark_in, pb.clip_mark_out) {
        (Some(a), Some(b)) => (
            format!("Clip {}–{} → Share", format_duration(a), format_duration(b)),
            None,
            true,
        ),
        (Some(a), None) => (
            format!("In {} · Mark Out", format_duration(a)),
            Some("]"),
            true,
        ),
        _ => ("Clip".to_string(), Some("["), false),
    };
    let clip_btn = hud_tool_button("hud-clip", clip_label, clip_sc, clip_active, p).on_press(
        |app: &mut App, tx: &mut Tx| {
            app.touch_hud();
            if app.playback.clip_mark_in.is_none() {
                app.playback.clip_mark_in = Some(app.playback.position_secs);
                app.toast("clip start marked ([)", None, tx);
            } else {
                app.playback.clip_mark_out = Some(app.playback.position_secs);
                app.trigger_clip_export(true, tx);
            }
        },
    );

    let has_chapters = s
        .active_item
        .as_ref()
        .is_some_and(|i| !i.chapters.is_empty());
    let chapters_label = if let Some(ref item) = s.active_item
        && !item.chapters.is_empty()
    {
        format!("Chapters ({})", item.chapters.len())
    } else {
        "Chapters".to_string()
    };
    let chapters_btn = hud_tool_button(
        "hud-chapters",
        chapters_label,
        Some("C"),
        s.player_popover == PlayerPopover::Chapters,
        p,
    )
    .on_press(|app: &mut App| toggle_popover(app, PlayerPopover::Chapters));

    let speed_active = s.player_popover == PlayerPopover::Speed || (pb.speed - 1.0).abs() > 0.03;
    let speed_btn = hud_tool_button("hud-speed", format_speed(pb.speed), None, speed_active, p)
        .on_press(|app: &mut App| toggle_popover(app, PlayerPopover::Speed));

    let audio_out_btn = hud_tool_button(
        "hud-audio-out",
        "Audio",
        Some("O"),
        s.player_popover == PlayerPopover::AudioOutput,
        p,
    )
    .on_press(|app: &mut App| toggle_popover(app, PlayerPopover::AudioOutput));

    let tracks_label = if pb.secondary_subtitle_index.is_some() {
        "Tracks · 2×Sub"
    } else {
        "Tracks"
    };
    let tracks_btn = hud_tool_button(
        "hud-tracks",
        tracks_label,
        Some("U"),
        s.player_popover == PlayerPopover::Tracks,
        p,
    )
    .on_press(|app: &mut App| toggle_popover(app, PlayerPopover::Tracks));

    let next_btn =
        hud_tool_button("hud-next", "Next →", None, false, p).on_press(|app: &mut App| {
            app.touch_hud();
            app.send(DaemonReq::QueuePopAndPlay);
        });

    let mut controls_row = row()
        .key("hud-controls-row")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(play_btn)
        .child(line_rewind_btn)
        .child(back_10_btn)
        .child(fwd_10_btn)
        .child(mute_btn)
        .child(spacer())
        .child(clip_btn);

    if has_chapters || s.player_popover == PlayerPopover::Chapters {
        controls_row = controls_row.child(chapters_btn);
    }

    controls_row = controls_row
        .child(speed_btn)
        .child(audio_out_btn)
        .child(tracks_btn)
        .child(next_btn);

    hud_bottom_gradient()
        .key("hud-bottom")
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .pt(38.0)
        .on_press(|app: &mut App| {
            app.touch_hud();
            if app.player_popover != PlayerPopover::None {
                app.player_popover = PlayerPopover::None;
            }
        })
        .child(
            col()
                .w_full()
                .px(28.0)
                .pb(20.0)
                .gap(10.0)
                .child(timeline_row)
                .child(controls_row),
        )
}

fn build_timeline(s: &App, p: Paint) -> El {
    let pb = &s.playback;
    let is_scrubbing = s.scrub_preview_secs.is_some();
    let display_pos = s.scrub_preview_secs.unwrap_or(pb.position_secs);
    let duration = pb.duration_secs.max(0.0);
    let frac = if duration > 0.5 {
        (display_pos / duration).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let buf_frac = if duration > 0.5 {
        ((pb.position_secs + pb.cache_ahead_secs) / duration).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };

    let track_h = if is_scrubbing { 7.0 } else { 5.0 };
    let track_top = (24.0 - track_h) * 0.5;
    let track_r = track_h * 0.5;

    // Clipped inner rail with buffer-ahead, MediaSegment bands, Clip A-B highlight, active fill, and chapter notches.
    let mut rail = el()
        .key("scrub-rail")
        .pin(Some(0.0), Some(track_top), Some(0.0), None)
        .h(track_h)
        .radius(track_r)
        .clip_rounded(track_r)
        .fill(Color::WHITE.alpha(0.16))
        .motion(motion::SNAPPY)
        .inert()
        // Buffer-ahead fill (warm archival ivory at 28% alpha)
        .child(
            el().key("scrub-buf")
                .absolute(0.0, 0.0)
                .w_frac(buf_frac)
                .h_full()
                .fill(Color::srgba_u8(239, 234, 225, 72)),
        );

    // MediaSegment bands (Intro/Recap amber, Sponsor emerald, Outro slate)
    if duration > 0.5 {
        for (i, seg) in s.active_segments.iter().enumerate() {
            let s0 = (seg.start_secs / duration).clamp(0.0, 1.0) as f32;
            let s1 = (seg.end_secs / duration).clamp(s0 as f64, 1.0) as f32;
            let seg_w = (s1 - s0).max(0.004);
            let seg_color = match seg.kind.as_str() {
                "Intro" | "Recap" => amber().alpha(0.68),
                "Sponsor" | "SelfPromo" | "Interaction" => emerald().alpha(0.68),
                "Outro" | "Preview" => slate().alpha(0.68),
                _ => Color::WHITE.alpha(0.35),
            };
            rail = rail.child(
                el().key(format!("seg-band-{i}"))
                    .pin(None, Some(0.0), None, Some(0.0))
                    .left_frac(s0)
                    .w_frac(seg_w)
                    .fill(seg_color),
            );
        }
    }

    // Active playback fill in warm tungsten accent
    rail = rail.child(
        el().key("scrub-active")
            .absolute(0.0, 0.0)
            .w_frac(frac)
            .h_full()
            .fill(p.spec.accent),
    );

    // Clip A-B selection range highlight (`[` -> `]`) rendered over the rail
    let clip_range = pb.clip_mark_in.filter(|_| duration > 0.5).map(|mark_in| {
        let mark_out = pb.clip_mark_out.unwrap_or(display_pos).max(mark_in);
        let c0 = (mark_in / duration).clamp(0.0, 1.0) as f32;
        let c1 = (mark_out / duration).clamp(c0 as f64, 1.0) as f32;
        (c0, c1, pb.clip_mark_out.is_some())
    });

    if let Some((c0, c1, _)) = clip_range {
        rail = rail.child(
            el().key("scrub-clip-range")
                .pin(None, Some(0.0), None, Some(0.0))
                .left_frac(c0)
                .w_frac((c1 - c0).max(0.004))
                .fill(Color::srgba_u8(246, 224, 174, 215)),
        );
    }

    // Chapter notch ticks along the rail
    if let Some(ref item) = s.active_item
        && duration > 0.5
    {
        for (i, ch) in item.chapters.iter().enumerate() {
            if ch.start_secs <= 1.0 || ch.start_secs >= duration - 1.0 {
                continue;
            }
            let cf = (ch.start_secs / duration).clamp(0.0, 1.0) as f32;
            rail = rail.child(
                el().key(format!("ch-tick-{i}"))
                    .pin(None, Some(0.0), None, Some(0.0))
                    .left_frac(cf)
                    .w(2.0)
                    .fill(Color::srgba_u8(8, 8, 10, 230)),
            );
        }
    }

    let thumb_sz = if is_scrubbing { 15.0 } else { 12.0 };
    let thumb_top = (24.0 - thumb_sz) * 0.5;
    let playhead = el()
        .key("scrub-thumb")
        .pin(None, Some(thumb_top), None, None)
        .left_frac(frac)
        .ml(-thumb_sz * 0.5)
        .size(thumb_sz, thumb_sz)
        .radius(thumb_sz * 0.5)
        .fill(ivory())
        .border(2.0, p.spec.accent)
        .shadow(0.0, 4.0, Color::BLACK.alpha(0.65))
        .shadow(
            0.0,
            12.0,
            p.spec.accent.alpha(if is_scrubbing { 0.72 } else { 0.36 }),
        )
        .motion(motion::SNAPPY)
        .inert();

    let mut hit_target = el()
        .key("scrub-track")
        .grow(1.0)
        .min_w(0.0)
        .h(24.0)
        .cursor(Cursor::Pointer)
        .touch_drags_at_once()
        .on_drag(|app: &mut App, drag: &mut Drag, _tx: &mut Tx| {
            app.touch_hud();
            let f = (drag.x / drag.w.max(1.0)).clamp(0.0, 1.0) as f64;
            let dur = app.playback.duration_secs;
            match drag.phase {
                Phase::Down | Phase::Move => {
                    if dur > 0.5 {
                        app.scrub_preview_secs = Some(f * dur);
                    }
                }
                Phase::Up => {
                    if !drag.cancelled() && dur > 0.5 {
                        let target = f * dur;
                        if let Some(ref pl) = app.player {
                            pl.send(PlayerCmd::SeekAbsolute(target));
                        }
                    }
                    app.scrub_preview_secs = None;
                }
            }
        })
        .child(rail);

    // Subtle vertical bracket ticks for Clip In / Out marks extending cleanly past the rail
    if let Some((c0, c1, has_out)) = clip_range {
        hit_target = hit_target.child(
            el().key("clip-mark-in-tick")
                .pin(None, Some(5.0), None, None)
                .left_frac(c0)
                .ml(-1.0)
                .size(2.5, 14.0)
                .radius(1.25)
                .fill(ivory())
                .shadow(0.0, 4.0, Color::BLACK.alpha(0.7))
                .inert(),
        );
        if has_out {
            hit_target = hit_target.child(
                el().key("clip-mark-out-tick")
                    .pin(None, Some(5.0), None, None)
                    .left_frac(c1)
                    .ml(-1.0)
                    .size(2.5, 14.0)
                    .radius(1.25)
                    .fill(ivory())
                    .shadow(0.0, 4.0, Color::BLACK.alpha(0.7))
                    .inert(),
            );
        }
    }

    hit_target = hit_target.child(playhead);

    // Live floating timecode pill above the scrub bar while dragging
    if let Some(preview_secs) = s.scrub_preview_secs {
        let ch_name = active_chapter(s.active_item.as_ref(), preview_secs)
            .map(|c| c.name.trim())
            .filter(|n| !n.is_empty());
        let tip_frac = if ch_name.is_some() {
            frac.clamp(0.06, 0.88)
        } else {
            frac.clamp(0.04, 0.96)
        };

        let mut pill = row()
            .key("scrub-preview-pill")
            .pin(None, None, None, Some(28.0))
            .left_frac(tip_frac)
            .ml(if ch_name.is_some() { -96.0 } else { -38.0 })
            .h(26.0)
            .px(10.0)
            .gap(8.0)
            .radius(7.0)
            .center_y()
            .backdrop_blur(14.0)
            .fill(Color::srgba_u8(14, 14, 18, 240))
            .border(1.0, Color::WHITE.alpha(0.14))
            .shadow(2.0, 12.0, Color::BLACK.alpha(0.65))
            .inert()
            .child(
                text(format_duration(preview_secs))
                    .font(mono(12.0, 600.0, 15.0))
                    .color(ivory()),
            );

        if let Some(name) = ch_name {
            pill = pill
                .child(el().w(1.0).h(12.0).fill(Color::WHITE.alpha(0.14)))
                .child(
                    text(name.to_string())
                        .font(sans(11.5, 450.0, 14.0))
                        .color(muted())
                        .max_w(160.0)
                        .truncate(),
                );
        }

        hit_target = hit_target.child(pill);
    }

    hit_target
}

fn rewind_cue_pill(cue: &str, bottom: f32, p: Paint) -> El {
    let display = cue.trim();
    let quote = if display.is_empty() {
        "Rewound to previous line".to_string()
    } else {
        format!("“{display}”")
    };

    row()
        .key("rewind-cue-banner")
        .pin(Some(28.0), None, Some(28.0), Some(bottom))
        .justify_center()
        .motion(motion::SNAPPY)
        .inert()
        .child(
            glass_popover(p)
                .w_fit()
                .max_w(680.0)
                .px(16.0)
                .py(10.0)
                .backdrop_blur(18.0)
                .child(
                    row()
                        .gap(10.0)
                        .center_y()
                        .child(text("↺").font(sans(15.0, 600.0, 18.0)).color(p.spec.accent))
                        .child(
                            text(quote)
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
    };

    el().key("player-popover-anchor")
        .pin(None, None, Some(28.0), Some(118.0))
        .motion(motion::SNAPPY)
        .child(content)
}

fn popover_shell(
    key: &str,
    title: &str,
    shortcut: Option<&str>,
    meta_right: Option<&str>,
    width: f32,
    p: Paint,
) -> El {
    let mut header = row().w_full().px(16.0).py(12.0).gap(8.0).center_y().child(
        text(title.to_string())
            .font(sans(13.0, 600.0, 16.0))
            .color(ivory()),
    );

    if let Some(sc) = shortcut {
        header = header.child(hud_keycap(sc, p));
    }

    header = header.child(spacer());

    if let Some(meta) = meta_right {
        header = header.child(
            text(meta.to_string())
                .font(mono(10.5, 500.0, 14.0))
                .color(faint()),
        );
    }

    header = header.child(
        row()
            .key(format!("{key}-close"))
            .size(24.0, 24.0)
            .radius(6.0)
            .center()
            .cursor(Cursor::Pointer)
            .motion(motion::SNAPPY)
            .hover_fill(Color::WHITE.alpha(0.10))
            .child(text("✕").font(sans(11.0, 500.0, 14.0)).color(muted()))
            .on_press(|app: &mut App| {
                app.touch_hud();
                app.player_popover = PlayerPopover::None;
            }),
    );

    glass_popover(p)
        .key(key.to_string())
        .w(width)
        .backdrop_blur(20.0)
        .clip_rounded(12.0)
        .on_press(|app: &mut App| app.touch_hud())
        .child(header)
        .child(el().w_full().h(1.0).fill(Color::WHITE.alpha(0.08)))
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

fn popover_tracks(s: &App, p: Paint) -> El {
    let mut shell = popover_shell(
        "pop-tracks",
        "Tracks & Subtitles",
        Some("U"),
        None,
        392.0,
        p,
    );

    let Some(ref item) = s.active_item else {
        return shell.child(
            el().px(16.0).py(20.0).child(
                text("Start playing a title to switch audio or subtitle tracks.")
                    .font(sans(12.5, 450.0, 17.0))
                    .color(muted()),
            ),
        );
    };

    let mut list = col()
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(4.0)
        .max_h(340.0)
        .scroll(ScrollSpec::default());

    // ---- Audio Tracks ----
    let audio_streams: Vec<_> = item
        .streams
        .iter()
        .filter(|st| st.stream_type == "Audio")
        .collect();
    list = list.child(popover_section_heading("Audio", Some("saves series-wide")));

    if audio_streams.is_empty() {
        list = list.child(
            el().px(8.0).py(6.0).child(
                text("Default audio stream")
                    .font(sans(12.0, 450.0, 16.0))
                    .color(faint()),
            ),
        );
    } else {
        for (ord, st) in audio_streams.iter().enumerate() {
            let mpv_id = (ord + 1) as i32;
            let jf_idx = st.index;
            let item_id = item.id.clone();
            let active = s.playback.audio_index == Some(mpv_id);
            let title = if st.display_title.trim().is_empty() {
                st.language
                    .clone()
                    .unwrap_or_else(|| format!("Track {mpv_id}"))
            } else {
                st.display_title.clone()
            };
            let codec_tag = format!(
                "{} · {}ch",
                st.codec.to_ascii_uppercase(),
                st.channels.unwrap_or(2)
            );

            list = list.child(
                row()
                    .key(format!("pop-aud-{mpv_id}"))
                    .w_full()
                    .min_h(34.0)
                    .px(10.0)
                    .py(6.0)
                    .gap(10.0)
                    .radius(8.0)
                    .center_y()
                    .cursor(Cursor::Pointer)
                    .motion(motion::SNAPPY)
                    .fill(if active {
                        p.spec.accent.alpha(0.14)
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover_fill(if active {
                        p.spec.accent.alpha(0.20)
                    } else {
                        Color::WHITE.alpha(0.08)
                    })
                    .border(
                        1.0,
                        if active {
                            p.spec.accent.alpha(0.45)
                        } else {
                            Color::TRANSPARENT
                        },
                    )
                    .child(active_dot(active, p))
                    .child(
                        text(title)
                            .font(sans(12.5, if active { 600.0 } else { 450.0 }, 16.0))
                            .color(if active { ivory() } else { muted() })
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        text(codec_tag)
                            .font(mono(10.5, 500.0, 14.0))
                            .color(if active { p.spec.accent } else { faint() }),
                    )
                    .on_press(move |app: &mut App, tx: &mut Tx| {
                        app.touch_hud();
                        if let Some(ref pl) = app.player {
                            pl.send(PlayerCmd::SetAudioTrack(Some(mpv_id)));
                        }
                        if let Some(ref mut dec) = app.active_decision {
                            dec.audio_index = Some(jf_idx);
                        }
                        app.send(DaemonReq::SaveTrackOverride {
                            item_id: item_id.clone(),
                            audio_index: Some(jf_idx),
                            subtitle_index: app
                                .active_decision
                                .as_ref()
                                .and_then(|d| d.subtitle_index),
                            secondary_subtitle_index: app
                                .active_decision
                                .as_ref()
                                .and_then(|d| d.secondary_subtitle_index),
                            series_wide: true,
                        });
                        app.toast("audio track saved for series", None, tx);
                    }),
            );
        }
    }

    // ---- Subtitle Tracks ----
    let sub_streams: Vec<_> = item
        .streams
        .iter()
        .filter(|st| st.stream_type == "Subtitle")
        .collect();
    list = list.child(popover_section_heading(
        "Subtitles",
        Some("primary · 2nd dual-sub"),
    ));

    // Off option
    let sub_off = s.playback.subtitle_index.is_none();
    let item_id_off = item.id.clone();
    list = list.child(
        row()
            .key("pop-sub-off")
            .w_full()
            .min_h(34.0)
            .px(10.0)
            .py(6.0)
            .gap(10.0)
            .radius(8.0)
            .center_y()
            .cursor(Cursor::Pointer)
            .motion(motion::SNAPPY)
            .fill(if sub_off {
                p.spec.accent.alpha(0.14)
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(if sub_off {
                p.spec.accent.alpha(0.20)
            } else {
                Color::WHITE.alpha(0.08)
            })
            .border(
                1.0,
                if sub_off {
                    p.spec.accent.alpha(0.45)
                } else {
                    Color::TRANSPARENT
                },
            )
            .child(active_dot(sub_off, p))
            .child(
                text("Off")
                    .font(sans(12.5, if sub_off { 600.0 } else { 450.0 }, 16.0))
                    .color(if sub_off { ivory() } else { muted() })
                    .grow(1.0),
            )
            .on_press(move |app: &mut App, tx: &mut Tx| {
                app.touch_hud();
                if let Some(ref pl) = app.player {
                    pl.send(PlayerCmd::SetSubTrack(None));
                }
                if let Some(ref mut dec) = app.active_decision {
                    dec.subtitle_index = None;
                }
                app.send(DaemonReq::SaveTrackOverride {
                    item_id: item_id_off.clone(),
                    audio_index: app.active_decision.as_ref().and_then(|d| d.audio_index),
                    subtitle_index: None,
                    secondary_subtitle_index: app
                        .active_decision
                        .as_ref()
                        .and_then(|d| d.secondary_subtitle_index),
                    series_wide: true,
                });
                app.toast("subtitles off", None, tx);
            }),
    );

    for (ord, st) in sub_streams.iter().enumerate() {
        let mpv_id = (ord + 1) as i32;
        let jf_idx = st.index;
        let item_id_prim = item.id.clone();
        let item_id_sec = item.id.clone();
        let active = s.playback.subtitle_index == Some(mpv_id);
        let active_sec = s.playback.secondary_subtitle_index == Some(mpv_id);

        let title = if st.display_title.trim().is_empty() {
            st.language
                .clone()
                .unwrap_or_else(|| format!("Subtitle {mpv_id}"))
        } else {
            st.display_title.clone()
        };

        let mut tag_parts = Vec::new();
        if !st.codec.is_empty() {
            tag_parts.push(st.codec.to_ascii_uppercase());
        }
        if st.is_forced {
            tag_parts.push("FORCED".into());
        } else if st.is_hearing_impaired {
            tag_parts.push("SDH".into());
        }
        let codec_tag = tag_parts.join(" · ");

        let primary_row = row()
            .key(format!("pop-sub-{mpv_id}"))
            .grow(1.0)
            .min_w(0.0)
            .min_h(34.0)
            .px(10.0)
            .py(6.0)
            .gap(10.0)
            .radius(8.0)
            .center_y()
            .cursor(Cursor::Pointer)
            .motion(motion::SNAPPY)
            .fill(if active {
                p.spec.accent.alpha(0.14)
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(if active {
                p.spec.accent.alpha(0.20)
            } else {
                Color::WHITE.alpha(0.08)
            })
            .border(
                1.0,
                if active {
                    p.spec.accent.alpha(0.45)
                } else {
                    Color::TRANSPARENT
                },
            )
            .child(active_dot(active, p))
            .child(
                text(title)
                    .font(sans(12.5, if active { 600.0 } else { 450.0 }, 16.0))
                    .color(if active { ivory() } else { muted() })
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(
                text(codec_tag)
                    .font(mono(10.5, 500.0, 14.0))
                    .color(if active { p.spec.accent } else { faint() }),
            )
            .on_press(move |app: &mut App, tx: &mut Tx| {
                app.touch_hud();
                if let Some(ref pl) = app.player {
                    pl.send(PlayerCmd::SetSubTrack(Some(mpv_id)));
                }
                if let Some(ref mut dec) = app.active_decision {
                    dec.subtitle_index = Some(jf_idx);
                }
                app.send(DaemonReq::SaveTrackOverride {
                    item_id: item_id_prim.clone(),
                    audio_index: app.active_decision.as_ref().and_then(|d| d.audio_index),
                    subtitle_index: Some(jf_idx),
                    secondary_subtitle_index: app
                        .active_decision
                        .as_ref()
                        .and_then(|d| d.secondary_subtitle_index),
                    series_wide: true,
                });
                app.toast("subtitle track saved for series", None, tx);
            });

        let sec_btn = row()
            .key(format!("pop-sub-sec-{mpv_id}"))
            .h(30.0)
            .px(9.0)
            .radius(7.0)
            .center()
            .cursor(Cursor::Pointer)
            .motion(motion::SNAPPY)
            .fill(if active_sec {
                p.spec.accent.alpha(0.22)
            } else {
                Color::WHITE.alpha(0.06)
            })
            .hover_fill(if active_sec {
                p.spec.accent.alpha(0.30)
            } else {
                Color::WHITE.alpha(0.14)
            })
            .border(
                1.0,
                if active_sec {
                    p.spec.accent.alpha(0.65)
                } else {
                    Color::WHITE.alpha(0.10)
                },
            )
            .child(
                text(if active_sec { "2nd ✓" } else { "2nd" })
                    .font(mono(10.5, 600.0, 14.0))
                    .color(if active_sec { ivory() } else { muted() }),
            )
            .on_press(move |app: &mut App, tx: &mut Tx| {
                app.touch_hud();
                let next_mpv = if app.playback.secondary_subtitle_index == Some(mpv_id) {
                    None
                } else {
                    Some(mpv_id)
                };
                let next_jf = next_mpv.map(|_| jf_idx);
                if let Some(ref pl) = app.player {
                    pl.send(PlayerCmd::SetSecondarySubTrack(next_mpv));
                }
                if let Some(ref mut dec) = app.active_decision {
                    dec.secondary_subtitle_index = next_jf;
                }
                app.send(DaemonReq::SaveTrackOverride {
                    item_id: item_id_sec.clone(),
                    audio_index: app.active_decision.as_ref().and_then(|d| d.audio_index),
                    subtitle_index: app.active_decision.as_ref().and_then(|d| d.subtitle_index),
                    secondary_subtitle_index: next_jf,
                    series_wide: true,
                });
                app.toast(
                    if next_mpv.is_some() {
                        "dual-sub enabled"
                    } else {
                        "dual-sub cleared"
                    },
                    None,
                    tx,
                );
            });

        list = list.child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(primary_row)
                .child(sec_btn),
        );
    }

    // ---- Pinned inline Subtitle Delay Controls (-0.1s [Z] / +0.1s [X]) ----
    let delay = s.playback.sub_delay_secs;
    let delay_nonzero = delay.abs() > 0.01;
    let item_d_minus = item.id.clone();
    let item_d_reset = item.id.clone();
    let item_d_plus = item.id.clone();

    let mut delay_bar = row()
        .w_full()
        .px(14.0)
        .py(10.0)
        .gap(8.0)
        .center_y()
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
                        .color(if delay_nonzero {
                            p.spec.accent
                        } else {
                            ivory()
                        }),
                ),
        )
        .child(spacer())
        .child(
            hud_tool_button("pop-delay-minus", "-0.1s", Some("Z"), false, p)
                .h(28.0)
                .px(9.0)
                .on_press(move |app: &mut App| {
                    app.touch_hud();
                    let next = ((app.playback.sub_delay_secs - 0.1) * 10.0).round() / 10.0;
                    if let Some(ref pl) = app.player {
                        pl.send(PlayerCmd::SetSubDelay(next));
                    }
                    app.send(DaemonReq::SaveSubDelay {
                        item_id: item_d_minus.clone(),
                        delay_secs: next,
                    });
                }),
        );

    if delay_nonzero {
        delay_bar = delay_bar.child(
            hud_tool_button("pop-delay-reset", "0s", None, false, p)
                .h(28.0)
                .px(8.0)
                .on_press(move |app: &mut App| {
                    app.touch_hud();
                    if let Some(ref pl) = app.player {
                        pl.send(PlayerCmd::SetSubDelay(0.0));
                    }
                    app.send(DaemonReq::SaveSubDelay {
                        item_id: item_d_reset.clone(),
                        delay_secs: 0.0,
                    });
                }),
        );
    }

    delay_bar = delay_bar.child(
        hud_tool_button("pop-delay-plus", "+0.1s", Some("X"), false, p)
            .h(28.0)
            .px(9.0)
            .on_press(move |app: &mut App| {
                app.touch_hud();
                let next = ((app.playback.sub_delay_secs + 0.1) * 10.0).round() / 10.0;
                if let Some(ref pl) = app.player {
                    pl.send(PlayerCmd::SetSubDelay(next));
                }
                app.send(DaemonReq::SaveSubDelay {
                    item_id: item_d_plus.clone(),
                    delay_secs: next,
                });
            }),
    );

    shell = shell
        .child(list)
        .child(el().w_full().h(1.0).fill(Color::WHITE.alpha(0.08)))
        .child(delay_bar);

    shell
}

fn popover_audio_output(s: &App, p: Paint) -> El {
    let mut devs = s.audio_devices.clone();
    if devs.is_empty() {
        devs.push(AudioDeviceInfo {
            name: "auto".into(),
            description: "Autoselect system default (PipeWire)".into(),
        });
    }

    let current = &s.playback.audio_device;
    let mut list = col()
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(4.0)
        .max_h(320.0)
        .scroll(ScrollSpec::default());

    for (idx, d) in devs.iter().enumerate() {
        let dev_name = d.name.clone();
        let dev_desc = d.description.clone();
        let active = current == &d.name || (current.is_empty() && d.name == "auto");

        list = list.child(
            row()
                .key(format!("pop-adev-{idx}"))
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(10.0)
                .radius(8.0)
                .center_y()
                .cursor(Cursor::Pointer)
                .motion(motion::SNAPPY)
                .fill(if active {
                    p.spec.accent.alpha(0.14)
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(if active {
                    p.spec.accent.alpha(0.20)
                } else {
                    Color::WHITE.alpha(0.08)
                })
                .border(
                    1.0,
                    if active {
                        p.spec.accent.alpha(0.45)
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .child(active_dot(active, p))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(d.description.clone())
                                .font(sans(12.5, if active { 600.0 } else { 450.0 }, 16.0))
                                .color(if active { ivory() } else { muted() })
                                .truncate(),
                        )
                        .child(
                            text(d.name.clone())
                                .font(mono(10.0, 450.0, 13.0))
                                .color(faint())
                                .truncate(),
                        ),
                )
                .on_press(move |app: &mut App, tx: &mut Tx| {
                    app.touch_hud();
                    if let Some(ref pl) = app.player {
                        pl.send(PlayerCmd::SetAudioDevice(dev_name.clone()));
                    }
                    app.config.playback.audio_device = Some(dev_name.clone());
                    app.send(DaemonReq::SaveConfig(app.config.clone()));
                    app.player_popover = PlayerPopover::None;
                    app.toast("audio output switched", Some(dev_desc.clone()), tx);
                }),
        );
    }

    popover_shell(
        "pop-audio",
        "Audio Output",
        Some("O"),
        Some("PipeWire"),
        368.0,
        p,
    )
    .child(list)
}

fn popover_speed(s: &App, p: Paint) -> El {
    let is_yt = s.active_item.as_ref().is_some_and(|i| i.is_youtube);
    let scope_label = if is_yt { "youtube" } else { "cinema" };
    let speeds = [0.75_f64, 1.0, 1.25, 1.5, 1.75, 2.0];

    let mut grid = el().w_full().equal_columns(3).gap(8.0);
    for (idx, sp) in speeds.into_iter().enumerate() {
        let active = (s.playback.speed - sp).abs() < 0.03;
        let label = format_speed(sp);
        let label_toast = label.clone();

        grid = grid.child(
            row()
                .key(format!("pop-speed-{idx}"))
                .h(38.0)
                .radius(8.0)
                .center()
                .cursor(Cursor::Pointer)
                .motion(motion::SNAPPY)
                .fill(if active {
                    p.spec.accent.alpha(0.20)
                } else {
                    Color::WHITE.alpha(0.06)
                })
                .hover_fill(if active {
                    p.spec.accent.alpha(0.28)
                } else {
                    Color::WHITE.alpha(0.14)
                })
                .border(
                    1.0,
                    if active {
                        p.spec.accent.alpha(0.75)
                    } else {
                        Color::WHITE.alpha(0.10)
                    },
                )
                .child(
                    text(label)
                        .font(mono(13.0, if active { 600.0 } else { 500.0 }, 16.0))
                        .color(if active { ivory() } else { muted() }),
                )
                .on_press(move |app: &mut App, tx: &mut Tx| {
                    app.touch_hud();
                    if let Some(ref pl) = app.player {
                        pl.send(PlayerCmd::SetSpeed(sp));
                    }
                    let lib_key = if app.active_item.as_ref().is_some_and(|i| i.is_youtube) {
                        "youtube"
                    } else {
                        "cinema"
                    };
                    app.send(DaemonReq::SaveLibrarySpeed {
                        library_key: lib_key.into(),
                        speed: sp,
                    });
                    app.player_popover = PlayerPopover::None;
                    app.toast(format!("speed {label_toast} saved for {lib_key}"), None, tx);
                }),
        );
    }

    popover_shell(
        "pop-speed",
        "Playback Speed",
        None,
        Some(scope_label),
        280.0,
        p,
    )
    .child(
        col()
            .w_full()
            .px(14.0)
            .py(14.0)
            .gap(10.0)
            .child(grid)
            .child(
                text(format!("Saved automatically for {scope_label} library"))
                    .font(sans(11.0, 450.0, 14.0))
                    .color(faint()),
            ),
    )
}

fn popover_chapters(s: &App, p: Paint) -> El {
    let chapters = s
        .active_item
        .as_ref()
        .map(|i| i.chapters.as_slice())
        .unwrap_or(&[]);
    let count_str = format!("{}", chapters.len());

    let mut shell = popover_shell(
        "pop-chapters",
        "Chapters",
        Some("C"),
        (!chapters.is_empty()).then_some(count_str.as_str()),
        368.0,
        p,
    );

    if chapters.is_empty() {
        return shell.child(
            el().px(16.0).py(20.0).child(
                text("No chapters embedded in this file.")
                    .font(sans(12.5, 450.0, 17.0))
                    .color(muted()),
            ),
        );
    }

    let cur_idx = chapters
        .iter()
        .rposition(|ch| s.playback.position_secs + 0.25 >= ch.start_secs);

    let mut list = col()
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(3.0)
        .max_h(340.0)
        .scroll(ScrollSpec::default());

    for (idx, ch) in chapters.iter().enumerate() {
        let active = cur_idx == Some(idx);
        let start = ch.start_secs;
        let name = if ch.name.trim().is_empty() {
            format!("Chapter {}", idx + 1)
        } else {
            ch.name.trim().to_string()
        };

        list = list.child(
            row()
                .key(format!("pop-ch-{idx}"))
                .w_full()
                .min_h(34.0)
                .px(10.0)
                .py(6.0)
                .gap(10.0)
                .radius(8.0)
                .center_y()
                .cursor(Cursor::Pointer)
                .motion(motion::SNAPPY)
                .fill(if active {
                    p.spec.accent.alpha(0.14)
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(if active {
                    p.spec.accent.alpha(0.20)
                } else {
                    Color::WHITE.alpha(0.08)
                })
                .border(
                    1.0,
                    if active {
                        p.spec.accent.alpha(0.45)
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .child(active_dot(active, p))
                .child(
                    text(format_duration(start))
                        .font(mono(11.5, 500.0, 15.0))
                        .color(if active { p.spec.accent } else { faint() })
                        .w(54.0),
                )
                .child(
                    text(name)
                        .font(sans(12.5, if active { 600.0 } else { 450.0 }, 16.0))
                        .color(if active { ivory() } else { muted() })
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .on_press(move |app: &mut App| {
                    app.touch_hud();
                    if let Some(ref pl) = app.player {
                        pl.send(PlayerCmd::SeekAbsolute(start));
                    }
                    app.player_popover = PlayerPopover::None;
                }),
        );
    }

    shell = shell.child(list);
    shell
}

// ---- Silky Corner PiP Mini-Player (328 × 224) ----

pub fn pip_overlay(s: &App, p: Paint) -> Option<El> {
    if !s.pip_mode || !s.playback.active || s.route == Route::Player {
        return None;
    }

    let pb = &s.playback;
    let w = 328.0;
    let h = 224.0;
    let frac = if pb.duration_secs > 0.5 {
        (pb.position_secs / pb.duration_secs).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };

    let display_title = clean_display_title(if !pb.title.is_empty() {
        pb.title.as_str()
    } else {
        s.active_item
            .as_ref()
            .map(|i| i.name.as_str())
            .unwrap_or("Now Playing")
    });
    let timecode = if pb.duration_secs > 0.5 {
        format!(
            "{} / {}",
            format_duration(pb.position_secs),
            format_duration(pb.duration_secs)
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
        el().key("pip-dock")
            .size(w, h)
            .radius(12.0)
            .fill(Color::BLACK)
            .shadow(2.0, 8.0, Color::BLACK.alpha(0.55))
            .shadow(14.0, 36.0, Color::BLACK.alpha(0.70))
            .motion(motion::SNAPPY)
            .child(
                el().size(w, h)
                    .clip_rounded(12.0)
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
                    .child(progress_hairline)
                    // Subtle top-most glass rim gleaming cleanly over video edges
                    .child(
                        el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                            .radius(12.0)
                            .border(1.0, Color::WHITE.alpha(0.16))
                            .inert(),
                    ),
            ),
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

fn active_dot(active: bool, p: Paint) -> El {
    if active {
        el().size(6.0, 6.0).radius(3.0).fill(p.spec.accent).shadow(
            0.0,
            6.0,
            p.spec.accent.alpha(0.75),
        )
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
        .rev()
        .find(|ch| pos_secs + 0.25 >= ch.start_secs)
}

fn format_speed(sp: f64) -> String {
    let rounded = (sp * 100.0).round() as i32;
    if rounded % 10 == 0 {
        format!("{sp:.1}x")
    } else {
        format!("{sp:.2}x")
    }
}

fn build_telemetry_text(s: &App) -> String {
    let pb = &s.playback;
    let mut parts: Vec<String> = Vec::with_capacity(5);

    parts.push(if pb.buffering {
        "BUFFERING".into()
    } else {
        "DIRECT".into()
    });

    let hw = pb.hwdec.trim();
    if hw.is_empty() || hw.eq_ignore_ascii_case("no") {
        parts.push("SW".into());
    } else {
        let short = hw.strip_suffix("-copy").unwrap_or(hw).to_ascii_uppercase();
        parts.push(short);
    }

    let is_10bit = s
        .active_item
        .as_ref()
        .and_then(|i| i.streams.iter().find(|st| st.stream_type == "Video"))
        .is_some_and(|v| v.bit_depth == Some(10))
        || pb.backend.contains("10")
        || pb.backend.contains("AB30")
        || pb.backend.contains("XB30");

    if is_10bit {
        parts.push("10-BIT".into());
    } else if pb.backend.to_ascii_lowercase().contains("dmabuf") {
        parts.push("DMA-BUF".into());
    }

    if pb.gpu_pass_us > 0 {
        parts.push(format!("{:.2}ms GPU", pb.gpu_pass_us as f64 / 1000.0));
    }

    parts.push(format!("+{:.0}s BUF", pb.cache_ahead_secs.max(0.0)));
    parts.join(" · ")
}
