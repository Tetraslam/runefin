use rune::{El, ScrollSpec, Tx, col, row, spacer, text};
use rune_ui::{
    Button, ButtonSize, Density, FactRow, Paint, Segmented, SettingsRow, SettingsSection,
    StatusPill, Tone, icons, page,
};

use runefin_core::config::AudioDefaultPolicy;

use crate::client::DaemonReq;
use crate::state::{App, Dialog};
use crate::theme::{ghost_action, serif};

const SEG_W: f32 = 128.0;

pub fn view(s: &App, p: Paint) -> El {
    col()
        .w_full()
        .h_full()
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
        .child(
            col()
                .w_full()
                .grow(1.)
                .min_h(0.)
                .scroll(ScrollSpec::default())
                .child(col().w_full().px(28.).py(20.).child(page(
                    p,
                    "settings",
                    [
                        appearance_sec(s, p),
                        playback_sec(s, p),
                        subtitles_decider_sec(s, p),
                        ecosystem_sec(s, p),
                    ],
                ))),
        )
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
                        .size(ButtonSize::Small)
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
                            app.send(DaemonReq::SaveConfig(app.config.clone()));
                            tx.instant();
                        })
                        .build(p),
                )
                .build(p),
        )
        .row(
            SettingsRow::new("set-density", "Density")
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

    SettingsSection::new("set-playback", "Playback & Performance")
        .row(
            SettingsRow::new("set-audio-pol", "Audio output on play")
                .description(match pb.audio_policy {
                    AudioDefaultPolicy::SystemDefault => "Follow the current PipeWire output.",
                    AudioDefaultPolicy::RememberLastManual => {
                        "Reuse the last output you chose in the player."
                    }
                    AudioDefaultPolicy::PinnedDevice => {
                        "Start each title on the device selected below."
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
                        app.send(DaemonReq::SaveConfig(app.config.clone()));
                    })
                    .build(p),
                )
                .build(p),
        )
        .row(
            SettingsRow::new("set-audio-dev", "Audio output device")
                .description(
                    pb.audio_device
                        .clone()
                        .unwrap_or_else(|| "auto (PipeWire default)".into()),
                )
                .control(
                    Button::new("Choose device")
                        .key("set-choose-audio")
                        .size(ButtonSize::Small)
                        .on_press(|app: &mut App| app.dialog = Some(Dialog::AudioOutput))
                        .build(p),
                )
                .build(p),
        )
        .row(
            SettingsRow::new("set-buf-pause", "Keep buffering while paused")
                .description("Keep filling the memory cache for a quicker resume.")
                .switch(pb.buffer_on_pause, |app: &mut App, on| {
                    app.config.playback.buffer_on_pause = on;
                    app.send(DaemonReq::SaveConfig(app.config.clone()));
                })
                .build(p),
        )
        .row(
            SettingsRow::new("set-10bit", "Prefer 10-bit DMA-BUF")
                .description("Use zero-copy ABGR2101010 output for 10-bit HEVC and HDR.")
                .switch(pb.prefer_10bit, |app: &mut App, on| {
                    app.config.playback.prefer_10bit = on;
                    app.send(DaemonReq::SaveConfig(app.config.clone()));
                })
                .build(p),
        )
        .row(
            SettingsRow::new("set-skip-intro", "Auto-skip intros & recaps")
                .description("Uses Jellyfin MediaSegments and MKV OP/Opening chapters.")
                .switch(pb.auto_skip_intro, |app: &mut App, on| {
                    app.config.playback.auto_skip_intro = on;
                    app.send(DaemonReq::SaveConfig(app.config.clone()));
                })
                .build(p),
        )
        .row(
            SettingsRow::new("set-sponsorblock", "SponsorBlock for YouTube (Pinchflat)")
                .description("Automatically skips sponsors and promos on archived YouTube videos.")
                .switch(pb.sponsorblock_enabled, |app: &mut App, on| {
                    app.config.playback.sponsorblock_enabled = on;
                    app.send(DaemonReq::SaveConfig(app.config.clone()));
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
    SettingsSection::new("set-brain", "Track Brain & Subtitles")
        .row(
            SettingsRow::new("set-decider", "pplx-decider automatic track selection")
                .tag(StatusPill::new(status).tone(tone).build(p))
                .description(detail)
                .switch(s.config.decider.enabled, |app: &mut App, on| {
                    app.config.decider.enabled = on;
                    app.send(DaemonReq::SaveConfig(app.config.clone()));
                })
                .build(p),
        )
        .row(
            SettingsRow::new("set-ass", "Preserve ASS/SSA anime typesetting")
                .description(
                    "Never overrides styled ASS subtitles; normalizes only plain SRT/VTT tracks.",
                )
                .switch(
                    s.config.playback.subtitles.respect_ass_typesetting,
                    |app: &mut App, on| {
                        app.config.playback.subtitles.respect_ass_typesetting = on;
                        app.send(DaemonReq::SaveConfig(app.config.clone()));
                    },
                )
                .build(p),
        )
        .build(p)
}

fn ecosystem_sec(s: &App, p: Paint) -> El {
    SettingsSection::new("set-eco", "Tetrapod & Ecosystem")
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
        .row(
            SettingsRow::new("set-mal", "MyAnimeList sync (mal-sync)")
                .description("Fetch Jellyfin history, then preview the changes without updating MyAnimeList.")
                .control(
                    row()
                        .gap(8.0)
                        .child(
                            Button::new("Fetch review")
                                .key("set-mal-fetch")
                                .size(ButtonSize::Small)
                                .on_press(|app: &mut App| {
                                    app.send(DaemonReq::MalSync { apply: false, dry_run: false })
                                })
                                .build(p),
                        )
                        .child(
                            Button::new("Dry run")
                                .key("set-mal-apply")
                                .size(ButtonSize::Small)
                                .on_press(|app: &mut App| {
                                    app.send(DaemonReq::MalSync { apply: true, dry_run: true })
                                })
                                .build(p),
                        ),
                )
                .build(p),
        )
        .build(p)
}
