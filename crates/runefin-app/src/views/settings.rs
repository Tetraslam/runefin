use rune::{El, Tx, col, row, spacer, text};
use rune_ui::{
    Button, ButtonTone, ConfirmButton, Density, FactRow, Paint, Segmented, SettingsRow,
    SettingsSection, StatusPill, Tone, icons, page, settings::scroll_body,
};

use runefin_core::config::{AudioDefaultPolicy, ShaderPreset, ToneMapping};
use runefin_core::models::{SeerrAuthSource, SeerrStatus};

use crate::client::DaemonReq;
use crate::state::{App, Dialog, Route};
use crate::theme::{ghost_action, serif};

const SEG_W: f32 = 128.0;
/// Below this window width the audio policy control sits under its description.
const STACK_AUDIO_BELOW: f32 = 1000.0;
/// Below this window width the shader and HDR pickers sit under their descriptions.
const STACK_PICKERS_BELOW: f32 = 960.0;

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
        .child(col().h(12.))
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
            .pt(4.),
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

    let shader_idx = ShaderPreset::ALL
        .iter()
        .position(|preset| *preset == pb.shader_preset);
    let tonemap_idx = ToneMapping::ALL
        .iter()
        .position(|mode| *mode == pb.hdr_tone_mapping);

    // Three wide segments beside a long explanation squeeze it to four lines.
    let mut audio_p = p;
    audio_p.layout.stacked_rows |= s.win_w < STACK_AUDIO_BELOW;
    let mut picker_p = p;
    picker_p.layout.stacked_rows |= s.win_w < STACK_PICKERS_BELOW;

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
        .row(
            SettingsRow::new("set-chapter-markers", "Show chapter markers on timeline")
                .description("Mark chapter starts on the playback timeline.")
                .switch(pb.show_chapter_markers, |app: &mut App, on| {
                    app.config.playback.show_chapter_markers = on;
                    app.show_chapter_markers = on;
                    save(app);
                })
                .build(p),
        )
        .row(
            SettingsRow::new("set-shader", "Default video shader")
                .description("Scaler and shader chain for playback. Changes apply live while watching.")
                .control(
                    Segmented::new(
                        "set-shader-seg",
                        &["Reference", "Anime4K A", "Anime4K B", "Anime4K C"],
                        shader_idx,
                    )
                    .fit()
                    .columns(84.0)
                    .on_pick(|app: &mut App, idx, _| {
                        let preset = ShaderPreset::ALL.get(idx).copied().unwrap_or_default();
                        app.config.playback.shader_preset = preset;
                        if app.playback.active {
                            app.set_shader_preset(preset);
                        }
                        save(app);
                    })
                    .build(p),
                )
                .build(picker_p),
        )
        .row(
            SettingsRow::new("set-auto-anime4k", "Auto-enable Anime4K for anime")
                .description("Automatically use Anime4K Mode A on anime episodes and films.")
                .switch(pb.auto_anime4k, |app: &mut App, on| {
                    app.config.playback.auto_anime4k = on;
                    save(app);
                })
                .build(p),
        )
        .row(
            SettingsRow::new("set-tonemap", "HDR tone-mapping")
                .description("Curve for HDR highlights. Changes apply live while watching.")
                .control(
                    Segmented::new(
                        "set-tonemap-seg",
                        &["Auto", "BT.2446a", "Spline", "Reinhard", "Clip"],
                        tonemap_idx,
                    )
                    .fit()
                    .columns(72.0)
                    .on_pick(|app: &mut App, idx, _| {
                        let mode = ToneMapping::ALL.get(idx).copied().unwrap_or_default();
                        app.config.playback.hdr_tone_mapping = mode;
                        if app.playback.active {
                            app.set_tone_mapping(mode);
                        }
                        save(app);
                    })
                    .build(p),
                )
                .build(picker_p),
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

#[derive(Debug, PartialEq, Eq)]
struct SeerrStatusCopy {
    badge: String,
    badge_tone: Tone,
    message: String,
    message_tone: Tone,
}

/// A version, only when it looks like one. Upstream holds this string, so anything else is
/// dropped rather than rendered.
fn safe_seerr_version(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    let body = raw.strip_prefix(['v', 'V']).unwrap_or(raw);
    if body.len() > 20
        || !(2..=3).contains(&body.split('.').count())
        || !body
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Some(format!("v{body}"))
}

/// Only reasons the daemon already knows how to phrase are shown. Anything else becomes the
/// caller's safe fallback, so upstream bodies, headers and URLs can never reach the UI.
fn safe_seerr_reason(raw: &str, fallback: &str) -> String {
    const KNOWN: &[&str] = &[
        "Seerr is not configured",
        "Invalid Seerr input",
        "Seerr authentication failed",
        "Seerr permission denied",
        "No Seerr account linked to this Jellyfin user",
        "Seerr resource not found",
        "Seerr request conflicts with current state",
        "Seerr request timed out",
        "Could not reach Seerr",
        "Invalid Seerr response",
        "runefind is not running",
        "runefind took too long to answer",
    ];
    if KNOWN.contains(&raw)
        || raw
            .strip_prefix("Seerr returned HTTP ")
            .is_some_and(|code| code.len() == 3 && matches!(code.parse::<u16>(), Ok(400..=599)))
    {
        raw.to_owned()
    } else {
        fallback.to_owned()
    }
}

fn seerr_copy(status: Option<&SeerrStatus>, status_error: Option<&str>) -> SeerrStatusCopy {
    if let Some(error) = status_error {
        return SeerrStatusCopy {
            badge: "Unavailable".into(),
            badge_tone: Tone::Warning,
            message: safe_seerr_reason(
                error,
                "Could not read Seerr status. Check runefind and try again.",
            ),
            message_tone: Tone::Danger,
        };
    }
    let Some(status) = status else {
        return SeerrStatusCopy {
            badge: "Checking…".into(),
            badge_tone: Tone::Muted,
            message: "Waiting for runefind.".into(),
            message_tone: Tone::Muted,
        };
    };
    if status.active {
        if status.seerr_user_id.is_none() {
            return SeerrStatusCopy {
                badge: "Connected · user not linked".into(),
                badge_tone: Tone::Warning,
                message: "Browse Discover freely. Link your Jellyfin user to a Seerr account to submit requests.".into(),
                message_tone: Tone::Warning,
            };
        }
        let suffix = safe_seerr_version(status.version.as_deref())
            .map(|v| format!(" · {v}"))
            .unwrap_or_default();
        let badge = match status.source {
            Some(SeerrAuthSource::JellyfinEnhanced) => {
                format!("Connected via Jellyfin Enhanced{suffix}")
            }
            _ => format!("Connected{suffix}"),
        };
        return SeerrStatusCopy {
            badge,
            badge_tone: Tone::Success,
            message: "Browse Discover and request missing titles.".into(),
            message_tone: Tone::Muted,
        };
    }
    if !status.configured
        && matches!(
            status.error.as_deref(),
            None | Some("Seerr is not configured")
        )
    {
        return SeerrStatusCopy {
            badge: "Unavailable".into(),
            badge_tone: Tone::Muted,
            message: "Not configured. Check Jellyfin Enhanced or the Seerr settings in runefind."
                .into(),
            message_tone: Tone::Muted,
        };
    }
    let message = safe_seerr_reason(
        status.error.as_deref().unwrap_or_default(),
        "Could not connect to Seerr. Try refreshing.",
    );
    SeerrStatusCopy {
        badge: "Unavailable".into(),
        badge_tone: Tone::Warning,
        message,
        message_tone: Tone::Danger,
    }
}

fn seerr_row(s: &App, p: Paint) -> El {
    let copy = seerr_copy(
        s.discover.status.as_ref(),
        s.discover.status_error.as_deref(),
    );
    // The long connected badge and its two actions stack once the top rail takes over.
    let mut row_p = p;
    row_p.layout.stacked_rows |= p.layout.compact_nav;
    SettingsRow::new("set-seerr", "Seerr (Discover & Requests)")
        .tag(
            StatusPill::new(copy.badge)
                .key("set-seerr-pill")
                .tone(copy.badge_tone)
                .dot(true)
                .build(p),
        )
        .status(copy.message, copy.message_tone)
        .control(
            Button::new("Open Discover")
                .key("set-seerr-open")
                .tone(ButtonTone::Ghost)
                .on_press(|app: &mut App| app.navigate(Route::Discover))
                .build(p),
        )
        .control(
            Button::new("Refresh")
                .key("set-seerr-refresh")
                .on_press(|app: &mut App| app.send(DaemonReq::FetchSeerrStatus))
                .build(p),
        )
        .build(row_p)
}

fn connections_sec(s: &App, p: Paint) -> El {
    SettingsSection::new("set-eco", "Ecosystem")
        .row(seerr_row(s, p))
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
        let (tx, sent) = mpsc::channel();
        let mut app = App::new();
        app.bridge = Some(DaemonBridge {
            tx,
            rx: mpsc::channel().1,
            base_url: String::new(),
        });
        (settings_rt(app, (800.0, 600.0)), sent)
    }

    fn settings_rt(mut app: App, size: (f32, f32)) -> Runtime<App> {
        let spec = AppSpec {
            fonts: rune_ui::fonts::FONTS,
            families: rune_ui::fonts::FAMILIES,
            on_key: Some(crate::on_key),
            ..AppSpec::new("runefin-settings-test", size, App::new, crate::view)
        };
        let mut rt = rune::App::new(spec).headless_runtime(size, Env::new(true, 1.0));
        (app.win_w, app.win_h) = size;
        app.config.ecosystem.mal_sync_dir = Some("/nonexistent/mal-sync".into());
        app.route = Route::Settings;
        rt.state = app;
        settle(&mut rt);
        rt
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

    fn seerr_status(
        configured: bool,
        active: bool,
        source: Option<SeerrAuthSource>,
        version: Option<&str>,
        linked: Option<i64>,
        error: Option<&str>,
    ) -> SeerrStatus {
        SeerrStatus {
            configured,
            active,
            version: version.map(str::to_owned),
            source,
            seerr_user_id: linked,
            error: error.map(str::to_owned),
        }
    }

    fn shown_text(rt: &Runtime<App>) -> String {
        rt.elements()
            .into_iter()
            .flat_map(|e| [e.text, e.label, e.accessible_name])
            .flatten()
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn seerr_copy_names_connection_source_link_and_optional_version() {
        let enhanced = seerr_copy(
            Some(&seerr_status(
                true,
                true,
                Some(SeerrAuthSource::JellyfinEnhanced),
                Some("3.4.1"),
                Some(7),
                None,
            )),
            None,
        );
        assert_eq!(enhanced.badge, "Connected via Jellyfin Enhanced · v3.4.1");
        assert_eq!(enhanced.badge_tone, Tone::Success);

        for source in [
            SeerrAuthSource::Config,
            SeerrAuthSource::Env,
            SeerrAuthSource::Opa,
        ] {
            let copy = seerr_copy(
                Some(&seerr_status(
                    true,
                    true,
                    Some(source),
                    Some("v3.4.1"),
                    Some(7),
                    None,
                )),
                None,
            );
            assert_eq!(copy.badge, "Connected · v3.4.1");
            assert_eq!(copy.badge_tone, Tone::Success);
        }

        for version in [None, Some(""), Some("unknown build"), Some("3.4.1/evil")] {
            let copy = seerr_copy(
                Some(&seerr_status(
                    true,
                    true,
                    Some(SeerrAuthSource::JellyfinEnhanced),
                    version,
                    Some(7),
                    None,
                )),
                None,
            );
            assert_eq!(copy.badge, "Connected via Jellyfin Enhanced");
        }

        let unlinked = seerr_copy(
            Some(&seerr_status(
                true,
                true,
                Some(SeerrAuthSource::JellyfinEnhanced),
                Some("3.4.1"),
                None,
                Some("No Seerr account linked to this Jellyfin user"),
            )),
            None,
        );
        assert_eq!(unlinked.badge, "Connected · user not linked");
        assert_eq!(unlinked.badge_tone, Tone::Warning);

        let unconfigured = seerr_copy(
            Some(&seerr_status(false, false, None, None, None, None)),
            None,
        );
        assert_eq!(unconfigured.badge, "Unavailable");
        assert!(unconfigured.message.contains("Not configured"));

        let inactive = seerr_copy(
            Some(&seerr_status(
                true,
                false,
                Some(SeerrAuthSource::Config),
                None,
                None,
                Some("Seerr authentication failed"),
            )),
            None,
        );
        assert_eq!(inactive.badge, "Unavailable");
        assert_eq!(inactive.message, "Seerr authentication failed");

        let checking = seerr_copy(None, None);
        assert_eq!(checking.badge, "Checking…");
    }

    #[test]
    fn seerr_copy_redacts_or_drops_every_hostile_reason_and_version() {
        let sentinel = "seerr-sentinel-key-7f3c9a2e";
        let hostile = format!(
            "upstream echoed X-Api-Key: {sentinel} at https://user:pass@seerr.local/?api_key={sentinel}"
        );
        let inactive = seerr_copy(
            Some(&seerr_status(
                true,
                false,
                Some(SeerrAuthSource::Config),
                None,
                None,
                Some(&hostile),
            )),
            None,
        );
        assert_eq!(
            inactive.message,
            "Could not connect to Seerr. Try refreshing."
        );
        assert!(!inactive.message.contains(sentinel));

        let enhanced = seerr_copy(
            Some(&seerr_status(
                true,
                true,
                Some(SeerrAuthSource::JellyfinEnhanced),
                Some(&format!("3.4.1 {sentinel}")),
                Some(7),
                None,
            )),
            None,
        );
        assert_eq!(enhanced.badge, "Connected via Jellyfin Enhanced");
        assert!(!format!("{enhanced:?}").contains(sentinel));

        let status_error = seerr_copy(None, Some(&format!("daemon said: {sentinel}")));
        assert_eq!(status_error.badge, "Unavailable");
        assert_eq!(
            status_error.message,
            "Could not read Seerr status. Check runefind and try again."
        );
        assert!(!status_error.message.contains(sentinel));
        assert!(!format!("{status_error:?}").contains(sentinel));

        for safe in [
            "Seerr returned HTTP 503",
            "runefind is not running",
            "runefind took too long to answer",
            "Could not reach Seerr",
        ] {
            assert_eq!(safe_seerr_reason(safe, "fallback"), safe);
        }
        for unsafe_reason in [
            format!("api_key={sentinel}"),
            format!("body {sentinel}"),
            "Authorization: Bearer abc".to_owned(),
            "https://user:pass@seerr.local".to_owned(),
            "Seerr returned HTTP 503 api_key=x".to_owned(),
            "runefind answered 500 SECRET".to_owned(),
        ] {
            let got = safe_seerr_reason(&unsafe_reason, "fallback");
            assert_eq!(got, "fallback", "{unsafe_reason}");
            assert!(!got.contains(sentinel), "{unsafe_reason}");
        }
    }

    #[test]
    fn settings_seerr_row_renders_statuses_and_never_prints_secrets() {
        let sentinel = "seerr-sentinel-key-7f3c9a2e";
        let cases = [
            (
                Some(seerr_status(
                    true,
                    true,
                    Some(SeerrAuthSource::JellyfinEnhanced),
                    Some("3.4.1"),
                    Some(7),
                    None,
                )),
                None,
                "Connected via Jellyfin Enhanced · v3.4.1",
            ),
            (
                Some(seerr_status(
                    true,
                    true,
                    Some(SeerrAuthSource::Env),
                    Some("3.4.1"),
                    Some(7),
                    None,
                )),
                None,
                "Connected · v3.4.1",
            ),
            (
                Some(seerr_status(
                    true,
                    true,
                    Some(SeerrAuthSource::JellyfinEnhanced),
                    Some("3.4.1"),
                    None,
                    Some("No Seerr account linked to this Jellyfin user"),
                )),
                None,
                "Connected · user not linked",
            ),
            (
                Some(seerr_status(false, false, None, None, None, None)),
                None,
                "Unavailable",
            ),
            (
                Some(seerr_status(
                    true,
                    false,
                    Some(SeerrAuthSource::Config),
                    None,
                    None,
                    Some(&format!(
                        "api_key={sentinel} https://user:pass@seerr.local/?api_key={sentinel}"
                    )),
                )),
                None,
                "Unavailable",
            ),
            (
                None,
                Some(format!("upstream echoed {sentinel}")),
                "Unavailable",
            ),
        ];
        for (status, status_error, badge) in cases {
            let mut app = App::new();
            app.discover.status = status;
            app.discover.status_error = status_error;
            let rt = settings_rt(app, (900.0, 700.0));
            let text = shown_text(&rt);
            assert!(text.contains(badge), "missing {badge:?} in {text}");
            assert!(!text.contains(sentinel), "secret in settings: {text}");
            assert!(
                !text.contains("user:pass"),
                "url credential in settings: {text}"
            );
            assert!(!text.contains("api_key"), "secret key in settings: {text}");
        }
    }

    #[test]
    fn seerr_actions_open_discover_and_refresh_status() {
        let (mut rt, sent) = window();
        rt.update(|_, tx| tx.scroll_into_view("set-seerr-refresh"));
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
        enter(&mut rt, "set-seerr-refresh");
        assert!(
            sent.try_iter()
                .any(|r| matches!(r, DaemonReq::FetchSeerrStatus)),
            "Refresh must ask the daemon for /seerr/status"
        );
        enter(&mut rt, "set-seerr-open");
        assert_eq!(rt.state.route, Route::Discover);
    }

    #[test]
    fn seerr_row_fits_at_760_and_1440_without_clipping_badge_or_actions() {
        let long_status = [
            seerr_status(
                true,
                true,
                Some(SeerrAuthSource::JellyfinEnhanced),
                Some("3.4.1"),
                Some(7),
                None,
            ),
            seerr_status(
                true,
                true,
                Some(SeerrAuthSource::JellyfinEnhanced),
                Some("3.4.1"),
                None,
                Some("No Seerr account linked to this Jellyfin user"),
            ),
            seerr_status(
                true,
                false,
                Some(SeerrAuthSource::Config),
                None,
                None,
                Some("Seerr authentication failed"),
            ),
        ];
        for (width, height) in [(760.0, 520.0), (1440.0, 900.0)] {
            for status in &long_status {
                let mut app = App::new();
                app.discover.status = Some(status.clone());
                let mut rt = settings_rt(app, (width, height));
                rt.update(|_, tx| tx.scroll_into_view("set-seerr"));
                for _ in 0..90 {
                    rt.frame(1.0 / 60.0);
                }
                let all = rt.elements();
                let rect = |key: &str| {
                    all.iter()
                        .find(|e| e.key.as_deref() == Some(key))
                        .unwrap_or_else(|| panic!("{key} missing at {width}x{height}"))
                        .rect
                };
                let scroll = rect("settings-scroll");
                let row = rect("set-seerr");
                let pill = rect("set-seerr-pill");
                let open = rect("set-seerr-open");
                let refresh = rect("set-seerr-refresh");
                let inside = |inner: [f32; 4], outer: [f32; 4]| {
                    inner[0] >= outer[0] - 0.5
                        && inner[1] >= outer[1] - 0.5
                        && inner[0] + inner[2] <= outer[0] + outer[2] + 0.5
                        && inner[1] + inner[3] <= outer[1] + outer[3] + 0.5
                };
                let overlaps = |a: [f32; 4], b: [f32; 4]| {
                    a[0] < b[0] + b[2] - 0.5
                        && b[0] < a[0] + a[2] - 0.5
                        && a[1] < b[1] + b[3] - 0.5
                        && b[1] < a[1] + a[3] - 0.5
                };
                assert!(
                    inside(row, scroll),
                    "row clipped at {width}: {row:?} in {scroll:?}"
                );
                assert!(
                    inside(pill, row),
                    "pill clipped at {width}: {pill:?} in {row:?}"
                );
                assert!(
                    inside(open, row),
                    "Open Discover clipped at {width}: {open:?}"
                );
                assert!(
                    inside(refresh, row),
                    "Refresh clipped at {width}: {refresh:?}"
                );
                assert!(pill[2] > 0. && pill[3] > 0., "pill collapsed at {width}");
                assert!(
                    open[2] > 0. && open[3] > 0.,
                    "Open Discover collapsed at {width}"
                );
                assert!(
                    refresh[2] > 0. && refresh[3] > 0.,
                    "Refresh collapsed at {width}"
                );
                assert!(
                    !overlaps(pill, open),
                    "pill overlaps Open Discover at {width}"
                );
                assert!(!overlaps(pill, refresh), "pill overlaps Refresh at {width}");
                assert!(!overlaps(open, refresh), "actions overlap at {width}");
                let row_path = all
                    .iter()
                    .find(|e| e.key.as_deref() == Some("set-seerr"))
                    .expect("row")
                    .path
                    .clone();
                let prefix = format!("{row_path}/");
                for element in all.iter().filter(|e| e.path.starts_with(&prefix)) {
                    assert!(
                        element.rect[0] >= row[0] - 0.5
                            && element.rect[0] + element.rect[2] <= row[0] + row[2] + 0.5,
                        "{:?} overflows the row at {width}: {:?} vs {row:?}",
                        element.key,
                        element.rect
                    );
                }
            }
        }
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
    fn playback_pickers_stack_below_their_description_when_narrow() {
        for (width, stacked) in [(959., true), (960., false)] {
            for (row_key, title_key, seg_key) in [
                ("set-shader", "set-shader-title", "set-shader-seg"),
                ("set-tonemap", "set-tonemap-title", "set-tonemap-seg"),
            ] {
                let mut app = App::new();
                app.route = Route::Settings;
                app.win_w = width;
                let mut rt = Runtime::new(app, crate::view, (width, 900.), Env::new(true, 1.));
                settle(&mut rt);
                rt.update(|_, tx| tx.scroll_into_view(row_key));
                for _ in 0..90 {
                    rt.frame(1. / 60.);
                }
                let rect = |key: &str| {
                    rt.elements()
                        .iter()
                        .find(|e| e.key.as_deref() == Some(key))
                        .unwrap_or_else(|| panic!("{key} not mounted at {width}"))
                        .rect
                };
                let [_, title_y, _, title_h] = rect(title_key);
                let [x, y, w, _] = rect(seg_key);
                let [row_x, _, row_w, _] = rect(row_key);
                assert!(
                    x + w <= row_x + row_w + 0.5,
                    "{seg_key} overflows at {width}"
                );
                assert_eq!(
                    x < row_x + row_w / 4. && y > title_y + title_h,
                    stacked,
                    "{seg_key} stacking at {width}"
                );
            }
        }
    }

    #[test]
    fn playback_controls_fit_without_clipping_at_narrow_and_desktop_widths() {
        for (width, height) in [(800., 600.), (900., 700.), (1440., 900.)] {
            let mut app = App::new();
            app.route = Route::Settings;
            app.win_w = width;
            app.win_h = height;
            let mut rt = Runtime::new(app, crate::view, (width, height), Env::new(true, 1.));
            settle(&mut rt);
            let inside = |inner: [f32; 4], outer: [f32; 4]| {
                inner[0] >= outer[0] - 0.5
                    && inner[1] >= outer[1] - 0.5
                    && inner[0] + inner[2] <= outer[0] + outer[2] + 0.5
                    && inner[1] + inner[3] <= outer[1] + outer[3] + 0.5
            };
            for (row_key, control_keys) in [
                ("set-chapter-markers", vec!["switch"]),
                ("set-shader", vec!["set-shader-seg"]),
                ("set-auto-anime4k", vec!["switch"]),
                ("set-tonemap", vec!["set-tonemap-seg"]),
            ] {
                rt.update(|_, tx| tx.scroll_into_view(row_key));
                for _ in 0..90 {
                    rt.frame(1. / 60.);
                }
                let all = rt.elements();
                let row = all
                    .iter()
                    .find(|e| e.key.as_deref() == Some(row_key))
                    .unwrap_or_else(|| panic!("{row_key} missing at {width}x{height}"));
                let scroll = all
                    .iter()
                    .find(|e| e.key.as_deref() == Some("settings-scroll"))
                    .expect("settings scroll");
                assert!(
                    inside(row.rect, scroll.rect),
                    "{row_key} clipped at {width}x{height}: {:?} in {:?}",
                    row.rect,
                    scroll.rect
                );
                let prefix = format!("{}/", row.path);
                for control_key in control_keys {
                    let control = all
                        .iter()
                        .find(|e| {
                            e.key.as_deref() == Some(control_key) && e.path.starts_with(&prefix)
                        })
                        .unwrap_or_else(|| {
                            panic!("{control_key} missing in {row_key} at {width}x{height}")
                        });
                    assert!(
                        control.rect[2] > 0. && control.rect[3] > 0.,
                        "{control_key} collapsed in {row_key} at {width}x{height}"
                    );
                    assert!(
                        inside(control.rect, row.rect),
                        "{control_key} clipped in {row_key} at {width}x{height}: {:?} vs {:?}",
                        control.rect,
                        row.rect
                    );
                }
                if row_key == "set-shader" || row_key == "set-tonemap" {
                    let seg_key = if row_key == "set-shader" {
                        "set-shader-seg"
                    } else {
                        "set-tonemap-seg"
                    };
                    let seg = all
                        .iter()
                        .find(|e| e.key.as_deref() == Some(seg_key))
                        .expect("segmented");
                    let seg_prefix = format!("{}/", seg.path);
                    let mut segments = all
                        .iter()
                        .filter(|e| {
                            e.path.starts_with(&seg_prefix)
                                && e.key.as_deref().is_some_and(|k| k.starts_with(seg_key))
                                && e.key.as_deref() != Some(seg_key)
                        })
                        .collect::<Vec<_>>();
                    let expected = if row_key == "set-shader" { 4 } else { 5 };
                    assert!(
                        segments.len() >= expected,
                        "{seg_key} has {} parts at {width}x{height}",
                        segments.len()
                    );
                    segments.sort_by(|a, b| a.rect[0].total_cmp(&b.rect[0]));
                    for part in &segments {
                        assert!(
                            part.rect[2] > 0. && part.rect[3] > 0.,
                            "empty part in {seg_key} at {width}x{height}"
                        );
                        assert!(
                            inside(part.rect, seg.rect),
                            "part clipped in {seg_key} at {width}x{height}: {:?} vs {:?}",
                            part.rect,
                            seg.rect
                        );
                    }
                }
                for element in all.iter().filter(|e| e.path.starts_with(&prefix)) {
                    assert!(
                        element.rect[0] >= row.rect[0] - 0.5
                            && element.rect[0] + element.rect[2] <= row.rect[0] + row.rect[2] + 0.5,
                        "{:?} overflows {row_key} at {width}x{height}: {:?} vs {:?}",
                        element.key,
                        element.rect,
                        row.rect
                    );
                }
            }
        }
    }

    #[test]
    fn playback_controls_apply_and_save_config() {
        for (width, height) in [(800., 600.), (1440., 900.)] {
            let (tx, sent) = mpsc::channel();
            let mut app = App::new();
            app.bridge = Some(DaemonBridge {
                tx,
                rx: mpsc::channel().1,
                base_url: String::new(),
            });
            let mut rt = settings_rt(app, (width, height));

            let show = |rt: &mut Runtime<App>, key: &str| {
                rt.update(|_, tx| tx.scroll_into_view(key));
                for _ in 0..90 {
                    rt.frame(1. / 60.);
                }
            };
            let saved = |sent: &Receiver<DaemonReq>| {
                sent.try_iter()
                    .filter_map(|req| match req {
                        DaemonReq::SaveConfig(config) => Some(config),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };

            show(&mut rt, "set-chapter-markers");
            rt.click("set-chapter-markers/switch");
            settle(&mut rt);
            assert!(!rt.state.config.playback.show_chapter_markers);
            assert!(!rt.state.show_chapter_markers);
            let configs = saved(&sent);
            let last = configs.last().expect("chapter markers saved");
            assert!(!last.playback.show_chapter_markers);

            show(&mut rt, "set-shader");
            rt.click("set-shader-seg-1");
            settle(&mut rt);
            assert_eq!(
                rt.state.config.playback.shader_preset,
                ShaderPreset::Anime4kA
            );
            assert_eq!(rt.state.playback.shader_preset, ShaderPreset::Reference);
            assert_eq!(
                saved(&sent).last().unwrap().playback.shader_preset,
                ShaderPreset::Anime4kA
            );
            rt.update(|s, _| s.playback.active = true);
            show(&mut rt, "set-shader");
            rt.click("set-shader-seg-3");
            settle(&mut rt);
            assert_eq!(
                rt.state.config.playback.shader_preset,
                ShaderPreset::Anime4kC
            );
            assert_eq!(rt.state.playback.shader_preset, ShaderPreset::Anime4kC);
            assert_eq!(
                saved(&sent).last().unwrap().playback.shader_preset,
                ShaderPreset::Anime4kC
            );

            show(&mut rt, "set-auto-anime4k");
            rt.click("set-auto-anime4k/switch");
            settle(&mut rt);
            assert!(rt.state.config.playback.auto_anime4k);
            assert!(saved(&sent).last().unwrap().playback.auto_anime4k);

            rt.update(|s, _| s.playback.active = false);
            show(&mut rt, "set-tonemap");
            rt.click("set-tonemap-seg-2");
            settle(&mut rt);
            assert_eq!(
                rt.state.config.playback.hdr_tone_mapping,
                ToneMapping::Spline
            );
            assert_eq!(rt.state.playback.hdr_tone_mapping, ToneMapping::Auto);
            assert_eq!(
                saved(&sent).last().unwrap().playback.hdr_tone_mapping,
                ToneMapping::Spline
            );
            rt.update(|s, _| s.playback.active = true);
            show(&mut rt, "set-tonemap");
            rt.click("set-tonemap-seg-4");
            settle(&mut rt);
            assert_eq!(rt.state.config.playback.hdr_tone_mapping, ToneMapping::Clip);
            assert_eq!(rt.state.playback.hdr_tone_mapping, ToneMapping::Clip);
            assert_eq!(
                saved(&sent).last().unwrap().playback.hdr_tone_mapping,
                ToneMapping::Clip
            );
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
