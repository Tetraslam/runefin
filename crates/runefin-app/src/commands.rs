use std::collections::HashSet;

use rune::Tx;
use rune_ui::{DirectionTheme, PaletteItem, icons};

use crate::client::DaemonReq;
use crate::state::{AdminTab, App, Dialog, Route};
use crate::theme::{RunefinTheme, clean_display_title};

pub fn items(s: &App) -> Vec<PaletteItem> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    // 1. Live FTS5 local search hits first when user is typing in Ctrl+K!
    for it in s.search_local.iter().take(12) {
        if seen.insert(it.id.clone()) {
            let clean = clean_display_title(&it.name);
            let label = if let Some(ref sn) = it.series_name {
                format!("{sn} — {clean}")
            } else if let Some(yr) = it.production_year {
                format!("{clean} ({yr})")
            } else {
                clean
            };
            out.push(
                PaletteItem::new(
                    format!("play:{}", it.id),
                    format!("Play · {label}"),
                    "Matches",
                )
                .icon(&icons::MONITOR),
            );
            out.push(
                PaletteItem::new(
                    format!("open:{}", it.id),
                    format!("Open · {label}"),
                    "Matches",
                )
                .icon(&icons::FILE),
            );
        }
    }

    // 2. Live Seerr missing-media results (one keypress to request to Sonarr/Radarr!)
    for sr in s.search_seerr.iter().take(6) {
        let yr = sr.year.as_deref().unwrap_or("?");
        let status = sr.status.as_deref().unwrap_or("Request");
        out.push(
            PaletteItem::new(
                format!("seerr:{}:{}", sr.media_type, sr.id),
                format!("Seerr · {} ({yr}) [{status}]", sr.title),
                "Request via Seerr",
            )
            .icon(&icons::PLUS),
        );
    }

    // 3. Navigation
    out.extend([
        PaletteItem::new("nav:home", "Go to Home", "Navigate").icon(&icons::ARCHIVE),
        PaletteItem::new("nav:queue", "Go to Tonight's Queue", "Navigate").icon(&icons::INBOX),
        PaletteItem::new("nav:downloads", "Go to Offline Downloads", "Navigate")
            .icon(&icons::DOWNLOAD),
        PaletteItem::new("nav:syncplay", "Go to SyncPlay & Room Night", "Navigate")
            .icon(&icons::GLOBE),
        PaletteItem::new("nav:admin", "Go to Admin · Daily Ops", "Navigate").icon(&icons::SHIELD),
        PaletteItem::new("nav:settings", "Go to Settings", "Navigate").icon(&icons::SETTINGS),
    ]);

    if let Some(ref home) = s.home {
        for lib in &home.libraries {
            out.push(
                PaletteItem::new(
                    format!("lib:{}", lib.id),
                    format!("Open Library · {}", lib.name),
                    "Libraries",
                )
                .icon(&icons::FOLDER),
            );
        }
        for it in home
            .continue_watching
            .iter()
            .chain(home.next_up.iter())
            .chain(home.recently_added.iter())
        {
            if seen.insert(it.id.clone()) {
                let clean = clean_display_title(&it.name);
                let label = if let Some(ref sn) = it.series_name {
                    format!("{sn} — {clean}")
                } else {
                    clean
                };
                out.push(
                    PaletteItem::new(
                        format!("play:{}", it.id),
                        format!("Play · {label}"),
                        "Quick Play",
                    )
                    .icon(&icons::MONITOR),
                );
                out.push(
                    PaletteItem::new(
                        format!("open:{}", it.id),
                        format!("Open · {label}"),
                        "Archive",
                    )
                    .icon(&icons::FILE),
                );
            }
        }
    }

    // 4. Actions & Themes
    out.extend([
        PaletteItem::new("act:sync", "Sync Jellyfin catalog now", "Actions").icon(&icons::REFRESH),
        PaletteItem::new("act:scan", "Admin · Trigger Jellyfin library scan", "Admin")
            .icon(&icons::SHIELD),
        PaletteItem::new(
            "act:audio",
            "Switch PipeWire audio output device",
            "Playback",
        )
        .icon(&icons::WAVEFORM),
        PaletteItem::new(
            "act:tracks",
            "Switch audio / subtitle / dual-sub tracks",
            "Playback",
        )
        .icon(&icons::SLIDERS),
        PaletteItem::new("act:mal", "Run mal-sync fetch from Jellyfin", "Ecosystem")
            .icon(&icons::REFRESH),
        PaletteItem::new(
            "act:theme-dark",
            "Toggle Dark / Light appearance",
            "Appearance",
        )
        .icon(&icons::SUN),
        PaletteItem::new(
            "act:theme-screening",
            "Theme · Screening Room (default)",
            "Appearance",
        )
        .icon(&icons::PALETTE),
        PaletteItem::new("act:theme-lens", "Theme · Lens (KyoAni)", "Appearance")
            .icon(&icons::PALETTE),
        PaletteItem::new("act:theme-museum", "Theme · Museum Archive", "Appearance")
            .icon(&icons::PALETTE),
        PaletteItem::new(
            "act:theme-grandeur",
            "Theme · Editorial Grandeur",
            "Appearance",
        )
        .icon(&icons::PALETTE),
        PaletteItem::new("act:shortcuts", "Show keyboard shortcuts", "Help").icon(&icons::KEYBOARD),
    ]);

    out
}

pub fn run(app: &mut App, id: &str, tx: &mut Tx) {
    if let Some(lib_id) = id.strip_prefix("lib:") {
        app.navigate(Route::Library(lib_id.to_string()));
    } else if let Some(item_id) = id.strip_prefix("play:") {
        app.play_item(item_id.to_string(), None);
    } else if let Some(item_id) = id.strip_prefix("open:") {
        app.navigate(Route::Detail(item_id.to_string()));
    } else if let Some(rest) = id.strip_prefix("seerr:")
        && let Some((media_type, tid_str)) = rest.split_once(':')
        && let Ok(tmdb_id) = tid_str.parse::<i64>()
    {
        app.send(DaemonReq::SeerrRequest {
            media_type: media_type.to_string(),
            tmdb_id,
        });
    } else {
        match id {
            "nav:home" => app.navigate(Route::Home),
            "nav:queue" => app.navigate(Route::Queue),
            "nav:downloads" => app.navigate(Route::Downloads),
            "nav:syncplay" => app.navigate(Route::SyncPlay),
            "nav:admin" => app.navigate(Route::Admin(AdminTab::DailyOps)),
            "nav:settings" => app.navigate(Route::Settings),
            "act:sync" => app.send(DaemonReq::TriggerSync),
            "act:scan" => app.send(DaemonReq::AdminScan),
            "act:audio" => app.dialog = Some(Dialog::AudioOutput),
            "act:tracks" => app.dialog = Some(Dialog::TrackPicker),
            "act:mal" => app.send(DaemonReq::MalSync { apply: false }),
            "act:theme-dark" => {
                app.dark = !app.dark;
                app.config.dark_mode = app.dark;
                app.send(DaemonReq::SaveConfig(app.config.clone()));
                tx.instant();
            }
            "act:theme-screening" => {
                app.theme = RunefinTheme::ScreeningRoom;
                tx.instant();
            }
            "act:theme-lens" => {
                app.theme = RunefinTheme::Direction(DirectionTheme::Lens);
                tx.instant();
            }
            "act:theme-museum" => {
                app.theme = RunefinTheme::Direction(DirectionTheme::MuseumArchive);
                tx.instant();
            }
            "act:theme-grandeur" => {
                app.theme = RunefinTheme::Direction(DirectionTheme::EditorialGrandeur);
                tx.instant();
            }
            "act:shortcuts" => app.dialog = Some(Dialog::Shortcuts),
            _ => {}
        }
    }
}
