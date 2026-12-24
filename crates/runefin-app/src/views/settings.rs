use rune::{El, Tx, row};
use rune_ui::{
    Button, ButtonSize, Density, FactRow, Paint, Segmented, SettingsRow, SettingsSection, icons,
    page,
};

use runefin_core::config::AudioDefaultPolicy;

use crate::client::DaemonReq;
use crate::state::{App, Dialog};

const SEG_W: f32 = 128.0;

pub fn view(s: &App, p: Paint) -> El {
    page(
        p,
        "settings",
        [
            appearance_sec(s, p),
            playback_sec(s, p),
            subtitles_decider_sec(s, p),
            ecosystem_sec(s, p),
        ],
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
                .description("Screening Room dark by default, or archival program paper light.")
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
                .description("Default uses your system PipeWire sink; manual switches only override when your system didn't switch automatically.")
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
                .description("Continues pulling stream data into RAM cache when paused so playback never stutters on resume.")
                .switch(pb.buffer_on_pause, |app: &mut App, on| {
                    app.config.playback.buffer_on_pause = on;
                    app.send(DaemonReq::SaveConfig(app.config.clone()));
                })
                .build(p),
        )
        .row(
            SettingsRow::new("set-10bit", "10-bit zero-copy DMA-BUF (ABGR2101010)")
                .description("Preferred output format for 10-bit HEVC anime and HDR content into Rune Vulkan.")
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
    let decider_ready = s.config.resolve_decider_key().is_some();
    SettingsSection::new("set-brain", "Track Brain & Subtitles")
        .row(
            SettingsRow::new("set-decider", "pplx-decider automatic track selection")
                .description(if decider_ready {
                    "Active (~perplexity/pplx-decider-flash-latest via OpenRouter). Picks original audio + cleanest full English subs and caches per series."
                } else {
                    "Heuristic active. Add an OpenRouter key in ~/.config/runefin/decider.json or ~/.config/post/decider.json to enable pplx-decider."
                })
                .switch(s.config.decider.enabled, |app: &mut App, on| {
                    app.config.decider.enabled = on;
                    app.send(DaemonReq::SaveConfig(app.config.clone()));
                })
                .build(p),
        )
        .row(
            SettingsRow::new("set-ass", "Preserve ASS/SSA anime typesetting")
                .description("Never overrides styled ASS subtitles; normalizes only plain SRT/VTT tracks.")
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
                .description("Runs your ~/Programming/mal-sync Jellyfin fetch/dry-run workflow.")
                .control(
                    row()
                        .gap(8.0)
                        .child(
                            Button::new("Fetch MAL review")
                                .key("set-mal-fetch")
                                .size(ButtonSize::Small)
                                .on_press(|app: &mut App| {
                                    app.send(DaemonReq::MalSync { apply: false })
                                })
                                .build(p),
                        )
                        .child(
                            Button::new("Dry-run apply")
                                .key("set-mal-apply")
                                .size(ButtonSize::Small)
                                .on_press(|app: &mut App| {
                                    app.send(DaemonReq::MalSync { apply: true })
                                })
                                .build(p),
                        ),
                )
                .build(p),
        )
        .build(p)
}
