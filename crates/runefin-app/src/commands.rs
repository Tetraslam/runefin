use std::collections::HashSet;

use rune::Tx;
use rune_ui::{DirectionTheme, PaletteItem, icons};

use runefin_core::models::MediaItem;

use crate::client::DaemonReq;
use crate::state::{AdminTab, App, Dialog, Route};
use crate::theme::{RunefinTheme, clean_display_title};

pub fn items(s: &App) -> Vec<PaletteItem> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    // The daemon already ranked these against directors, studios and overviews the palette can't
    // see. Its own fuzzy filter would drop them, so each carries the typed query as an exact alias.
    let query = s.palette.query().text.trim().to_string();
    let live = query.chars().count() >= 2;
    let ranked = |item: PaletteItem| item.aliases(&[query.as_str()]);

    // 1. Local FTS5 hits: Enter opens. The same titles follow as explicit Play rows.
    if live {
        let mut hits = Vec::new();
        for it in &s.search_local {
            if seen.insert(it.id.clone()) {
                hits.push((it, clean_display_title(&it.name)));
            }
        }
        for (it, title) in &hits {
            let mut item =
                PaletteItem::new(format!("open:{}", it.id), title, "Matches").icon(&icons::FILE);
            let detail = hit_detail(it);
            if !detail.is_empty() {
                item = item.subtitle(detail);
            }
            out.push(ranked(item));
        }
        for (it, title) in hits
            .iter()
            .filter(|(it, _)| it.item_type != "Season")
            .take(6)
        {
            out.push(ranked(
                PaletteItem::new(
                    format!("play:{}", it.id),
                    format!("Play · {title}"),
                    "Matches",
                )
                .icon(&icons::MONITOR),
            ));
        }

        // 2. Seerr titles missing from the archive. Only a title nobody has asked for can be
        // requested; the rest just say where they stand.
        for sr in s.search_seerr.iter().take(6) {
            let year = sr.year.as_deref().unwrap_or("?");
            let (prefix, state) = match sr.status.as_deref() {
                Some(status) if !requestable(status) => ("seerr-status", status),
                _ => ("seerr", "Request"),
            };
            out.push(ranked(
                PaletteItem::new(
                    format!("{prefix}:{}:{}", sr.media_type, sr.id),
                    format!("Seerr · {} ({year}) [{state}]", sr.title),
                    "Request via Seerr",
                )
                .icon(&icons::PLUS),
            ));
        }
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
        PaletteItem::new("act:shortcuts", "Show keyboard shortcuts", "Help").icon(&icons::KEYBOARD),
    ]);
    out.extend(DirectionTheme::ALL.into_iter().map(|theme| {
        PaletteItem::new(
            format!("theme:{}", theme.id()),
            format!("Theme · {}", theme.label()),
            "Appearance",
        )
        .icon(&icons::PALETTE)
    }));

    out
}

fn hit_detail(it: &MediaItem) -> String {
    let mut parts = Vec::new();
    if let Some(series) = &it.series_name {
        parts.push(series.clone());
    }
    if let Some(code) = it.episode_code() {
        parts.push(code);
    }
    if let Some(year) = it.production_year {
        parts.push(year.to_string());
    }
    if let Some(director) = it
        .people
        .iter()
        .find(|p| p.kind.eq_ignore_ascii_case("director"))
    {
        parts.push(director.name.clone());
    }
    parts.join(" · ")
}

fn requestable(status: &str) -> bool {
    !["available", "pending", "processing"]
        .iter()
        .any(|held| status.to_ascii_lowercase().contains(held))
}

pub fn run(app: &mut App, id: &str, tx: &mut Tx) {
    if let Some(lib_id) = id.strip_prefix("lib:") {
        app.navigate(Route::Library(lib_id.to_string()));
    } else if let Some(item_id) = id.strip_prefix("play:") {
        app.play_item(item_id.to_string(), None);
    } else if let Some(item_id) = id.strip_prefix("open:") {
        app.navigate(Route::Detail(item_id.to_string()));
    } else if id.starts_with("seerr-status:") {
        app.toast("already requested or in your archive", None, tx);
    } else if let Some(theme) = id.strip_prefix("theme:").and_then(DirectionTheme::from_id) {
        app.theme = RunefinTheme::Direction(theme);
        tx.instant();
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
            "act:mal" => app.send(DaemonReq::MalSync {
                apply: false,
                dry_run: true,
            }),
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
            "act:shortcuts" => app.dialog = Some(Dialog::Shortcuts),
            _ => {}
        }
    }
}
