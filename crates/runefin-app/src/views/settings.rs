use rune::{El, Tx, col, row, spacer, text};
use rune_ui::{
    Button, ConfirmButton, Density, FactRow, Paint, Segmented, SettingsRow, SettingsSection,
    StatusPill, Tone, icons, page, settings::scroll_body,
};

use runefin_core::config::AudioDefaultPolicy;

use crate::client::DaemonReq;
use crate::state::{App, Dialog};
use crate::theme::{ghost_action, serif};

const SEG_W: f32 = 128.0;
/// Below this window width the audio policy control sits under its description.
const STACK_AUDIO_BELOW: f32 = 1000.0;

fn save(app: &App) {
    app.send(DaemonReq::SaveConfig(app.config.clone()));
}

pub fn view(s: &App, p: Paint) -> El {
    col()
        .w_full()
        .h_full()
        .min_h(0.)
        .child(
            row()
                .w_full()
                .px(28.)
                .py(18.)
                .center_y()
                .child(text("settings").font(serif(29., 600., 36.)).color(p.text()))
                .child(spacer())
                .child(
                    ghost_action("settings-shortcuts", "Keyboard shortcuts", Some("?"), p)
                        .on_press(|app: &mut App| app.dialog = Some(Dialog::Shortcuts)),
                ),
        )
        .child(p.divider())
        // Bounded by the pane, so the sections scroll and the footer stays put.
        .child(scroll_body(
            p,
            "settings-scroll",
            page(
                p,
                "settings",
                [
                    appearance_sec(s, p),
                    playback_sec(s, p),
                    subtitles_decider_sec(s, p),
                    connections_sec(s, p),
                    mal_sec(s, p),
                ],
            )
            .pt(16.),
        ))
}

fn appearance_sec(s: &App, p: Paint) -> El {
    let dark_idx = usize::from(s.dark);
    SettingsSection::new("set-appearance", "Appearance")
        .row(
            SettingsRow::new("set-theme", s.theme.label())
                .icon(&icons::PALETTE)
                .description(s.theme.summary())
                .control(
                    Button::new("Switch theme (Ctrl+K)")
                        .key("set-switch-theme")
                        .on_press(|app: &mut App, tx: &mut Tx| {
                            app.palette.open();
                            tx.instant();
                        })
                        .build(p),
                )
                .build(p),
        )
        .row(
            SettingsRow::new("set-dark", "Room lighting")
                .description("Choose dark for the screening room or light for a paper background.")
                .control(
                    Segmented::new("set-dark-seg", &["Light", "Dark"], Some(dark_idx))
                        .fit()
                        .columns(96.0)
                        .on_pick(|app: &mut App, idx, tx| {
                            app.dark = idx == 1;
                            app.config.dark_mode = app.dark;
                            save(app);
                            tx.instant();
                        })
                        .build(p),
                )
                .build(p),
        )
        .row(
            SettingsRow::new("set-density", "Density")
                .description("Row height and spacing, until Runefin closes.")
                .control(
                    Segmented::new(
                        "set-density-seg",
                        &Density::ALL.map(Density::label),
                        Some(s.density.index()),
                    )
                    .fit()
                    .columns(96.0)
                    .on_pick(|app: &mut App, idx, tx| {
                        app.density = Density::from_index(idx);
                        tx.instant();
                    })
                    .build(p),
                )
                .build(p),
        )
        .build(p)
}

fn playback_sec(s: &App, p: Paint) -> El {
    let pb = &s.config.playback;
    let audio_pol_idx = match pb.audio_policy {
        AudioDefaultPolicy::SystemDefault => 0,
        AudioDefaultPolicy::RememberLastManual => 1,
        AudioDefaultPolicy::PinnedDevice => 2,
    };

    let saved = pb.audio_device.as_deref().filter(|d| !d.is_empty());
    let device = match (pb.audio_policy, saved) {
        (AudioDefaultPolicy::SystemDefault, _) => {
            "Switches the output now. The next title returns to the system output.".to_owned()
        }
        (_, None | Some("auto")) => "None chosen, so titles start on the system output.".to_owned(),
        (_, Some(d)) => format!("Titles start on {d}."),
    };

    // Three wide segments beside a long explanation squeeze it to four lines.
    let mut audio_p = p;
    audio_p.layout.stacked_rows |= s.win_w < STACK_AUDIO_BELOW;

    SettingsSection::new("set-playback", "Playback")
        .row(
            SettingsRow::new("set-audio-pol", "Audio output when a title starts")
                // The player reads the policy once, when it is created.
                .description(match pb.audio_policy {
                    AudioDefaultPolicy::SystemDefault => {
                        "The system output. A switch while watching lasts for that title. \
                         Policy changes apply after a restart."
                    }
                    AudioDefaultPolicy::RememberLastManual => {
                        "The output you last chose. Policy changes apply after a restart."
                    }
                    AudioDefaultPolicy::PinnedDevice => {
                        "The device below, until you choose another in the player. \
                         Policy changes apply after a restart."
                    }
                })
                .control(
                    Segmented::new(
                        "set-audio-pol-seg",
                        &["System default", "Last manual", "Pinned"],
                        Some(audio_pol_idx),
                    )
                    .fit()
                    .columns(SEG_W)
                    .on_pick(|app: &mut App, idx, _| {
                        app.config.playback.audio_policy = match idx {
                            1 => AudioDefaultPolicy::RememberLastManual,
                            2 => AudioDefaultPolicy::PinnedDevice,
                            _ => AudioDefaultPolicy::SystemDefault,
                        };
                        save(app);
                    })
                    .build(p),
                )
                .build(audio_p),
        )
        .row(
            SettingsRow::new("set-audio-dev", "Audio output device")
                .description(device)
                .control(
                    Button::new("Choose device")
                        .key("set-choose-audio")
                        .on_press(|app: &mut App| app.dialog = Some(Dialog::AudioOutput))
                        .build(p),
                )
                .build(p),
        )
        .row(
            SettingsRow::new("set-pip-on-leave", "Picture-in-picture when leaving player")
                .description(
                    "Keep video playing in a corner window on Esc or Back. Press P anytime for PiP.",
                )
                .switch(pb.pip_on_leave, |app: &mut App, on| {
                    app.config.playback.pip_on_leave = on;
                    save(app);
                })
                .build(p),
        )
        .row(
            SettingsRow::new("set-buf-pause", "Keep buffering while paused")
                .description("Fill the memory cache for a quicker resume. Applies after a restart.")
                .switch(pb.buffer_on_pause, |app: &mut App, on| {
                    app.config.playback.buffer_on_pause = on;
                    save(app);
                })
                .build(p),
        )
        .row(
            SettingsRow::new("set-10bit", "Prefer 10-bit DMA-BUF")
                .description("Zero-copy 10-bit frames when supported. Applies after a restart.")
                .switch(pb.prefer_10bit, |app: &mut App, on| {
                    app.config.playback.prefer_10bit = on;
                    save(app);
                })
                .build(p),
        )
        .row(
            SettingsRow::new("set-skip-intro", "Auto-skip intros & recaps")
                .description("Uses Jellyfin MediaSegments and MKV OP/Opening chapters.")
                .switch(pb.auto_skip_intro, |app: &mut App, on| {
                    app.config.playback.auto_skip_intro = on;
                    save(app);
                })
                .build(p),
        )
        .row(
            SettingsRow::new("set-sponsorblock", "Skip YouTube sponsors")
                .description("Uses SponsorBlock on archived YouTube videos.")
                .switch(pb.sponsorblock_enabled, |app: &mut App, on| {
                    app.config.playback.sponsorblock_enabled = on;
                    save(app);
                })
                .build(p),
        )
        .build(p)
}

fn subtitles_decider_sec(s: &App, p: Paint) -> El {
    let (status, tone, detail) = if !s.config.decider.enabled {
        (
            "off",
            Tone::Muted,
            "Use local rules to choose audio and subtitles.",
        )
    } else if s.config.resolve_decider_key().is_some() {
        (
            "configured",
            Tone::Success,
            "Prefer original audio and full English subtitles. Save choices per series.",
        )
    } else {
        (
            "local fallback",
            Tone::Warning,
            "Add an OpenRouter key to ~/.config/runefin/decider.json to enable automatic selection.",
        )
    };
    SettingsSection::new("set-brain", "Tracks & subtitles")
        .row(
            SettingsRow::new("set-decider", "Automatic track selection")
                .tag(StatusPill::new(status).tone(tone).build(p))
                .description(detail)
                .switch(s.config.decider.enabled, |app: &mut App, on| {
                    app.config.decider.enabled = on;
                    save(app);
                })
                .build(p),
        )
        .row(
            SettingsRow::new("set-ass", "Keep ASS/SSA typesetting")
                .description("Leave styled subtitles as authored. Applies after a restart.")
                .switch(
                    s.config.playback.subtitles.respect_ass_typesetting,
                    |app: &mut App, on| {
                        app.config.playback.subtitles.respect_ass_typesetting = on;
                        save(app);
                    },
                )
                .build(p),
        )
        .build(p)
}

fn connections_sec(s: &App, p: Paint) -> El {
    SettingsSection::new("set-eco", "Connections")
        .row(FactRow::new("set-jf-url", "Jellyfin server", &s.config.jellyfin_url).build(p))
        .row(FactRow::new("set-jf-user", "User", &s.config.jellyfin_user).build(p))
        .row(
            FactRow::new(
                "set-daemon",
                "Local daemon (runefind)",
                &s.config.daemon_addr,
            )
            .build(p),
        )
        .build(p)
}

/// Only a confirmed apply sends `apply: true` together with `dry_run: false`.
fn mal_sec(s: &App, p: Paint) -> El {
    let Some(dir) = s.config.ecosystem.mal_sync_dir.as_ref() else {
        return SettingsSection::new("set-mal", "MyAnimeList")
            .row(
                SettingsRow::new("set-mal-missing", "mal-sync is not set up")
                    .description("Set ecosystem.mal_sync_dir in Runefin's config.json.")
                    .build(p),
            )
            .build(p);
    };
    let confirm = s.admin_forms.mal_confirm;

    SettingsSection::new("set-mal", "MyAnimeList")
        .row(
            SettingsRow::new("set-mal-fetch-row", "Fetch watch history")
                .description(format!(
                    "Update review.json in {} from Jellyfin.",
                    dir.display()
                ))
                .control(
                    Button::new("Fetch")
                        .key("set-mal-fetch")
                        .on_press(|app: &mut App| {
                            app.send(DaemonReq::MalSync {
                                apply: false,
                                dry_run: false,
                            });
                        })
                        .build(p),
                )
                .build(p),
        )
        .row(
            SettingsRow::new("set-mal-preview-row", "Preview changes")
                .description("Dry run of review.json. Nothing is written to MyAnimeList.")
                .control(
                    Button::new("Preview")
                        .key("set-mal-preview")
                        .on_press(|app: &mut App| {
                            app.send(DaemonReq::MalSync {
                                apply: true,
                                dry_run: true,
                            });
                        })
                        .build(p),
                )
                .build(p),
        )
        .row(
            SettingsRow::new("set-mal-apply-row", "Apply to MyAnimeList")
                .description("Writes review.json as it is now to your account. Preview it first.")
                .control(
                    ConfirmButton::new("set-mal-apply", "Apply", confirm, |app: &mut App| {
                        &mut app.admin_forms.mal_confirm
                    })
                    .confirm_label("Write to MyAnimeList?")
                    .on_confirm(|app: &mut App, _| {
                        app.send(DaemonReq::MalSync {
                            apply: true,
                            dry_run: false,
                        });
                    })
                    .build(p),
                )
                .build(p),
        )
        .build(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::DaemonBridge;
    use crate::state::Route;
    use rune::{AppSpec, Env, Key, KeyEvent, Mods, Runtime};
    use std::sync::mpsc::{self, Receiver};

    /// The settings page in a real window, wired to a channel instead of a daemon.
    fn window() -> (Runtime<App>, Receiver<DaemonReq>) {
        let size = (800.0, 600.0);
        let spec = AppSpec {
            fonts: rune_ui::fonts::FONTS,
            families: rune_ui::fonts::FAMILIES,
            on_key: Some(crate::on_key),
            ..AppSpec::new("runefin-settings-test", size, App::new, crate::view)
        };
        let mut rt = rune::App::new(spec).headless_runtime(size, Env::new(true, 1.0));
        let (tx, sent) = mpsc::channel();
        rt.state.bridge = Some(DaemonBridge {
            tx,
            rx: mpsc::channel().1,
            base_url: String::new(),
        });
        rt.state.config.ecosystem.mal_sync_dir = Some("/nonexistent/mal-sync".into());
        rt.state.route = Route::Settings;
        settle(&mut rt);
        (rt, sent)
    }

    fn settle(rt: &mut Runtime<App>) {
        rt.update(|_, _| {});
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn enter(rt: &mut Runtime<App>, target: &'static str) {
        rt.update(|_, tx| tx.focus(target, true));
        settle(rt);
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        settle(rt);
    }

    fn mal(sent: &Receiver<DaemonReq>) -> Vec<(bool, bool)> {
        sent.try_iter()
            .filter_map(|r| match r {
                DaemonReq::MalSync { apply, dry_run } => Some((apply, dry_run)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn settings_viewport_reaches_the_footer_and_scrolls_to_apply() {
        for dark in [false, true] {
            for size in [(800., 600.), (1920., 1080.)] {
                let mut app = App::new();
                app.dark = dark;
                app.theme = crate::theme::RunefinTheme::ScreeningRoom;
                app.config.ecosystem.mal_sync_dir = Some("/nonexistent/mal-sync".into());
                app.route = Route::Settings;
                let mut rt = Runtime::new(app, crate::view, size, Env::new(dark, 1.));
                settle(&mut rt);
                let rect = |rt: &Runtime<App>, key: &str| {
                    rt.elements()
                        .iter()
                        .find(|e| e.key.as_deref() == Some(key))
                        .unwrap_or_else(|| panic!("{key} not mounted"))
                        .rect
                };
                let [_, top, _, height] = rect(&rt, "settings-scroll");
                let bottom = top + height;
                assert!(height > size.1 - 180. && bottom <= size.1);
                for key in ["set-switch-theme", "set-mal-apply"] {
                    if key == "set-mal-apply" {
                        rt.update(|_, tx| tx.scroll_into_view("set-mal-apply"));
                        for _ in 0..90 {
                            rt.frame(1. / 60.);
                        }
                    }
                    let [x, y, w, h] = rect(&rt, key);
                    assert!(w > 0. && h > 0. && x + w <= size.0);
                    assert!(y >= top && y + h <= bottom, "{key} outside {top}..{bottom}");
                }
            }
        }
    }

    #[test]
    fn audio_policy_stacks_below_its_description_when_narrow() {
        for (width, stacked) in [(999., true), (1000., false)] {
            let mut app = App::new();
            app.route = Route::Settings;
            app.win_w = width;
            let mut rt = Runtime::new(app, crate::view, (width, 900.), Env::new(true, 1.));
            settle(&mut rt);
            let rect = |key: &str| {
                rt.elements()
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("{key} not mounted"))
                    .rect
            };
            let [_, title_y, _, title_h] = rect("set-audio-pol-title");
            let [x, y, w, _] = rect("set-audio-pol-seg");
            let [row_x, _, row_w, _] = rect("set-audio-pol");
            assert!(x + w <= row_x + row_w);
            assert_eq!(x < row_x + row_w / 4. && y > title_y + title_h, stacked);
        }
    }

    #[test]
    fn mal_fetch_and_preview_never_write() {
        let (mut rt, sent) = window();
        enter(&mut rt, "set-mal-fetch");
        assert_eq!(mal(&sent), [(false, false)]);
        enter(&mut rt, "set-mal-preview");
        assert_eq!(mal(&sent), [(true, true)]);
    }

    #[test]
    fn mal_apply_writes_only_on_the_second_press() {
        let (mut rt, sent) = window();
        enter(&mut rt, "set-mal-apply");
        assert!(mal(&sent).is_empty(), "the first press only arms");
        // Leaving the button withdraws the question.
        enter(&mut rt, "set-mal-preview");
        assert_eq!(mal(&sent), [(true, true)]);
        enter(&mut rt, "set-mal-apply");
        assert!(mal(&sent).is_empty(), "armed afresh");
        enter(&mut rt, "set-mal-apply");
        assert_eq!(mal(&sent), [(true, false)]);
    }
}
