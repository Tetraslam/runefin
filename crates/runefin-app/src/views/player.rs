use rune::{Color, Cursor, El, SurfaceFit, Tx, col, el, row, spacer, text};
use rune_ui::{Button, ButtonSize, ButtonTone, Paint, StatusPill, Tone};

use runefin_core::models::format_duration;
use runefin_player::PlayerCmd;

use crate::client::DaemonReq;
use crate::state::{App, Dialog, Route};

pub fn view_fullscreen(s: &App, p: Paint) -> El {
    let pb = &s.playback;
    let frac = if pb.duration_secs > 1.0 {
        (pb.position_secs / pb.duration_secs).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let buf_frac = if pb.duration_secs > 1.0 {
        ((pb.position_secs + pb.cache_ahead_secs) / pb.duration_secs).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };

    let mut root = el()
        .key("cinema-root")
        .w_full()
        .h_full()
        .fill(Color::BLACK)
        .on_hover(|app: &mut App| app.touch_hud())
        .child(
            el().key("cinema-surface")
                .w_full()
                .h_full()
                .native_surface(&s.surface, SurfaceFit::Fit)
                .on_press(|app: &mut App| {
                    app.touch_hud();
                    if let Some(ref pl) = app.player {
                        pl.send(PlayerCmd::TogglePause);
                    }
                }),
        );

    if let Some(seg) = s.active_segment_at(pb.position_secs) {
        let label = format!("Skip {}  [S]", seg.kind.to_ascii_lowercase());
        root = root.child(
            el().key("skip-segment-pill").absolute(28.0, 560.0).child(
                Button::new(label)
                    .key("skip-seg-btn")
                    .tone(ButtonTone::Primary)
                    .on_press(|app: &mut App, tx: &mut Tx| app.skip_active_segment(tx))
                    .build(p),
            ),
        );
    }

    if !s.hud_visible && !pb.paused {
        return root;
    }

    let telemetry = format!(
        "direct · {} · {} · {}us gpu · buf +{:.0}s",
        if pb.hwdec.is_empty() { "sw" } else { &pb.hwdec },
        if pb.backend.is_empty() {
            "dmabuf"
        } else {
            &pb.backend
        },
        pb.gpu_pass_us,
        pb.cache_ahead_secs
    );

    let top_bar = row()
        .key("hud-top")
        .w_full()
        .px(24.0)
        .py(16.0)
        .gap(12.0)
        .center_y()
        .fill(Color::srgba_u8(10, 10, 12, 205))
        .child(
            Button::new("← Library (PiP)")
                .key("hud-back-pip")
                .size(ButtonSize::Small)
                .on_press(|app: &mut App| {
                    let prev = app.prev_route.clone();
                    app.navigate(prev);
                })
                .build(p),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(pb.title.clone())
                        .font(p.display())
                        .color(Color::srgb(0xf4f0e8))
                        .truncate(),
                )
                .child(
                    text(pb.subtitle_line.clone())
                        .font(p.meta())
                        .color(Color::srgba_u8(200, 196, 188, 220))
                        .truncate(),
                ),
        )
        .child(
            StatusPill::new(telemetry)
                .tone(if pb.buffering {
                    Tone::Warning
                } else {
                    Tone::Success
                })
                .build(p),
        )
        .child(
            Button::new("Stop")
                .key("hud-stop")
                .size(ButtonSize::Small)
                .tone(ButtonTone::Danger)
                .on_press(|app: &mut App| app.stop_playback())
                .build(p),
        );

    let bar_w = 1120.0;
    let mut track = el()
        .key("scrub-track")
        .w_full()
        .h(8.0)
        .radius(4.0)
        .fill(Color::srgba_u8(255, 255, 255, 42))
        .cursor(Cursor::Pointer)
        .child(
            el().w(bar_w * buf_frac)
                .h(8.0)
                .radius(4.0)
                .fill(Color::srgba_u8(255, 255, 255, 78)),
        )
        .child(el().w(bar_w * frac).h(8.0).radius(4.0).fill(p.spec.accent));

    if let Some(ref item) = s.active_item
        && pb.duration_secs > 1.0
    {
        for (i, ch) in item.chapters.iter().enumerate() {
            let cx = ((ch.start_secs / pb.duration_secs).clamp(0.0, 1.0) as f32) * bar_w;
            track = track.child(
                el().key(format!("ch-tick-{i}"))
                    .absolute(cx, 0.0)
                    .w(2.0)
                    .h(8.0)
                    .fill(Color::srgba_u8(12, 12, 14, 210)),
            );
        }
    }

    let clip_label = match (pb.clip_mark_in, pb.clip_mark_out) {
        (Some(a), Some(b)) => format!(
            "Clip {}-{} → Zipline",
            format_duration(a),
            format_duration(b)
        ),
        (Some(a), None) => format!("In {} · press ] for Out", format_duration(a)),
        _ => "Mark Clip [ / ]".into(),
    };

    let bottom_bar = col()
        .key("hud-bottom")
        .w_full()
        .px(24.0)
        .py(16.0)
        .gap(12.0)
        .fill(Color::srgba_u8(10, 10, 12, 215))
        .child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(
                    text(format_duration(pb.position_secs))
                        .font(p.tabular(p.mono()))
                        .color(Color::srgb(0xf4f0e8)),
                )
                .child(el().grow(1.0).min_w(0.0).child(track))
                .child(
                    text(format!(
                        "-{}",
                        format_duration((pb.duration_secs - pb.position_secs).max(0.0))
                    ))
                    .font(p.tabular(p.mono()))
                    .color(Color::srgba_u8(190, 186, 178, 220)),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    Button::new(if pb.paused {
                        "Play [Space]"
                    } else {
                        "Pause [Space]"
                    })
                    .key("hud-play-toggle")
                    .tone(ButtonTone::Primary)
                    .size(ButtonSize::Small)
                    .on_press(|app: &mut App| {
                        if let Some(ref pl) = app.player {
                            pl.send(PlayerCmd::TogglePause);
                        }
                    })
                    .build(p),
                )
                .child(
                    Button::new("↺ Prev Line [A]")
                        .key("hud-line-rewind")
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App| {
                            if let Some(ref pl) = app.player {
                                pl.send(PlayerCmd::SubSeek(-1));
                            }
                        })
                        .build(p),
                )
                .child(
                    Button::new("-10s")
                        .key("hud-back-10")
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App| {
                            if let Some(ref pl) = app.player {
                                pl.send(PlayerCmd::SeekRelative(-10.0));
                            }
                        })
                        .build(p),
                )
                .child(
                    Button::new("+10s")
                        .key("hud-fwd-10")
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App| {
                            if let Some(ref pl) = app.player {
                                pl.send(PlayerCmd::SeekRelative(10.0));
                            }
                        })
                        .build(p),
                )
                .child(
                    Button::new("Tracks")
                        .key("hud-tracks")
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App| app.dialog = Some(Dialog::TrackPicker))
                        .build(p),
                )
                .child(
                    Button::new("Audio Output")
                        .key("hud-audio-out")
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App| app.dialog = Some(Dialog::AudioOutput))
                        .build(p),
                )
                .child(
                    Button::new(format!("{:.2}x", pb.speed))
                        .key("hud-speed")
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App| {
                            let next = match (app.playback.speed * 100.0).round() as i32 {
                                100 => 1.25,
                                125 => 1.5,
                                150 => 2.0,
                                _ => 1.0,
                            };
                            if let Some(ref pl) = app.player {
                                pl.send(PlayerCmd::SetSpeed(next));
                            }
                            let lib_key = if app.active_item.as_ref().is_some_and(|i| i.is_youtube)
                            {
                                "youtube"
                            } else {
                                "cinema"
                            };
                            app.send(DaemonReq::SaveLibrarySpeed {
                                library_key: lib_key.into(),
                                speed: next,
                            });
                        })
                        .build(p),
                )
                .child(spacer())
                .child(
                    Button::new(clip_label)
                        .key("hud-clip")
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App, tx: &mut Tx| {
                            if app.playback.clip_mark_in.is_none() {
                                app.playback.clip_mark_in = Some(app.playback.position_secs);
                                app.toast("clip start marked", None, tx);
                            } else {
                                app.playback.clip_mark_out = Some(app.playback.position_secs);
                                app.trigger_clip_export(true, tx);
                            }
                        })
                        .build(p),
                )
                .child(
                    Button::new("Next")
                        .key("hud-next")
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App| app.send(DaemonReq::QueuePopAndPlay))
                        .build(p),
                ),
        );

    root.child(
        col()
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .child(top_bar)
            .child(spacer())
            .child(bottom_bar),
    )
}

pub fn pip_overlay(s: &App, p: Paint) -> Option<El> {
    if !s.pip_mode || !s.playback.active || s.route == Route::Player {
        return None;
    }
    let w = 320.0;
    let h = 180.0;
    Some(
        el().key("pip-dock")
            .w(w)
            .h(h + 36.0)
            .radius(p.round(p.m.radii.lg))
            .fill(p.spec.bg_panel)
            .border(p.hair.max(1.0), p.spec.border_strong)
            .clip_rounded(p.round(p.m.radii.lg))
            .child(
                col()
                    .w_full()
                    .h_full()
                    .child(
                        el().w(w)
                            .h(h)
                            .fill(Color::BLACK)
                            .cursor(Cursor::Pointer)
                            .native_surface(&s.surface, SurfaceFit::Fit)
                            .on_press(|app: &mut App| app.navigate(Route::Player)),
                    )
                    .child(
                        row()
                            .w_full()
                            .h(36.0)
                            .px(10.0)
                            .gap(6.0)
                            .center_y()
                            .child(
                                text(s.playback.title.clone())
                                    .font(p.meta())
                                    .color(p.text())
                                    .truncate()
                                    .grow(1.0),
                            )
                            .child(
                                Button::new(if s.playback.paused { "▶" } else { "❚❚" })
                                    .key("pip-toggle")
                                    .size(ButtonSize::Small)
                                    .on_press(|app: &mut App| {
                                        if let Some(ref pl) = app.player {
                                            pl.send(PlayerCmd::TogglePause);
                                        }
                                    })
                                    .build(p),
                            )
                            .child(
                                Button::new("✕")
                                    .key("pip-stop")
                                    .size(ButtonSize::Small)
                                    .on_press(|app: &mut App| app.stop_playback())
                                    .build(p),
                            ),
                    ),
            ),
    )
}
