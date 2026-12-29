use serde_json::Value;

// Keep upstream metadata on one terminal line, even for multi-paragraph synopses.
fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.replace(char::is_control, " "),
        Value::Number(n) => n.to_string(),
        _ => "–".into(),
    }
}

fn list(v: &Value) -> String {
    v.as_array()
        .into_iter()
        .flatten()
        .map(text)
        .collect::<Vec<_>>()
        .join(", ")
}

fn media_status(v: &Value) -> &'static str {
    match v.as_i64() {
        Some(2) => "Pending",
        Some(3) => "Processing",
        Some(4) => "Partially Available",
        Some(5) => "Available",
        _ => "Unknown",
    }
}

fn request_status(v: &Value) -> &'static str {
    match v.as_i64() {
        Some(1) => "Pending",
        Some(2) => "Approved",
        Some(3) => "Declined",
        Some(4) => "Failed",
        Some(5) => "Completed",
        _ => "Unknown",
    }
}

pub(crate) fn seerr_status(v: &Value) {
    let state = if v["active"] == true {
        "active"
    } else if v["configured"] == true {
        "inactive"
    } else {
        "not configured"
    };
    let user = if v["seerr_user_id"].is_null() {
        "unlinked".into()
    } else {
        format!("user #{}", v["seerr_user_id"])
    };
    println!(
        "Seerr: {state}  version {}  source {}  {user}",
        text(&v["version"]),
        text(&v["source"])
    );
    if v["error"].is_string() {
        println!("  {}", text(&v["error"]));
    }
}

pub(crate) fn seerr_discover(v: &Value) {
    seerr_status(&v["status"]);
    for (key, label) in [
        ("trending", "Trending"),
        ("movies", "Movies"),
        ("tv", "TV"),
        ("upcoming_movies", "Upcoming movies"),
        ("upcoming_tv", "Upcoming TV"),
    ] {
        if let Some(rows) = v.get(key) {
            println!("\n{label}:");
            seerr_cards(rows);
        }
    }
}

fn local(v: &Value) -> String {
    if v["jellyfin_media_id"].is_string() {
        format!("  Jellyfin: {}", text(&v["jellyfin_media_id"]))
    } else if v["is_in_library"] == true {
        "  in library".into()
    } else {
        String::new()
    }
}

fn progress(v: &Value) -> String {
    let percent = v["download_progress"]
        .as_f64()
        .filter(|p| p.is_finite())
        .map(|p| {
            let text = format!("{p:.1}");
            format!("{}%", text.strip_suffix(".0").unwrap_or(&text))
        });
    let eta = v["download_eta"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(|_| text(&v["download_eta"]));
    let detail = match (percent, eta) {
        (Some(p), Some(e)) => format!("{p} · {e}"),
        (Some(p), None) => p,
        (None, Some(e)) => e,
        (None, None) => return String::new(),
    };
    format!("  {detail}")
}

fn heading(v: &Value) -> String {
    let rating = v["vote_average"]
        .as_f64()
        .map_or_else(String::new, |r| format!("  {r:.1}/10"));
    format!(
        "{} ({}){rating}{}",
        text(&v["title"]),
        text(&v["year"]),
        local(v)
    )
}

pub(crate) fn seerr_cards(v: &Value) {
    if v.as_array().is_some_and(Vec::is_empty) {
        println!("  no results");
        return;
    }
    for card in v.as_array().into_iter().flatten() {
        let status = if card["status"].is_string() {
            text(&card["status"])
        } else if card["media_status_code"].is_number() {
            media_status(&card["media_status_code"]).into()
        } else {
            "–".into()
        };
        let id = format!("{}:{}", text(&card["media_type"]), card["id"]);
        println!("  {id:<15}  {status:<19}  {}", heading(card));
    }
}

pub(crate) fn seerr_detail(v: &Value) {
    println!("{}  [{}:{}]", heading(v), text(&v["media_type"]), v["id"]);
    let status = match v["media_status"].as_i64() {
        None | Some(1) => "Not requested",
        _ => media_status(&v["media_status"]),
    };
    println!("  {status}{}", progress(v));
    for (label, key) in [
        ("Status", "status_text"),
        ("Runtime (min)", "runtime_mins"),
        ("Tagline", "tagline"),
        ("Overview", "overview"),
    ] {
        if !v[key].is_null() {
            println!("{label}: {}", text(&v[key]));
        }
    }
    for (label, key) in [
        ("Genres", "genres"),
        ("Directors", "directors"),
        ("Cast", "cast"),
    ] {
        let values = list(&v[key]);
        if !values.is_empty() {
            println!("{label}: {values}");
        }
    }
    if let Some(seasons) = v["seasons"].as_array().filter(|s| !s.is_empty()) {
        println!("Seasons:");
        for s in seasons {
            println!(
                "  S{:02}  {}  {} episodes  {}  {}",
                s["season_number"].as_i64().unwrap_or_default(),
                text(&s["name"]),
                s["episode_count"],
                text(&s["air_date"]),
                media_status(&s["media_status"])
            );
        }
    }
    println!("Profiles:");
    if let Some(profiles) = v["profiles"].as_array().filter(|p| !p.is_empty()) {
        for p in profiles {
            println!(
                "  {}  #{}  server {}{}{}",
                text(&p["name"]),
                p["profile_id"],
                p["server_id"],
                if p["is_default"] == true {
                    "  default"
                } else {
                    ""
                },
                if p["is_4k"] == true { "  4K" } else { "" }
            );
        }
    } else {
        println!("  none returned");
    }
    if v["profiles_error"].is_string() {
        println!("  {}", text(&v["profiles_error"]));
    }
    if v["requests"].as_array().is_some_and(|r| !r.is_empty()) {
        println!("Requests:");
        seerr_requests(&v["requests"]);
    }
    println!("Similar:");
    seerr_cards(&v["similar"]);
}

pub(crate) fn seerr_receipt(v: &Value) {
    let mut parts = vec![format!(
        "request #{}  {}",
        v["id"],
        request_status(&v["request_status"])
    )];
    if v["tmdb_id"].is_number() {
        parts.push(format!(
            "{}:{}  {}",
            text(&v["media_type"]),
            v["tmdb_id"],
            heading(v)
        ));
        parts.push(format!(
            "{}{}",
            media_status(&v["media_status"]),
            progress(v)
        ));
    }
    let seasons = list(&v["seasons"]);
    if !seasons.is_empty() {
        parts.push(format!("seasons {seasons}"));
    }
    for key in ["requested_by", "created_at"] {
        if v[key].is_string() {
            parts.push(text(&v[key]));
        }
    }
    if v["can_remove"] == true {
        parts.push("cancellable".into());
    }
    println!("  {}", parts.join("  "));
}

pub(crate) fn seerr_requests(v: &Value) {
    if v.as_array().is_some_and(Vec::is_empty) {
        println!("  no requests");
    }
    for row in v.as_array().into_iter().flatten() {
        seerr_receipt(row);
    }
}

pub(crate) fn seerr_cancel(v: &Value) {
    println!("cancelled request #{}", v["id"]);
}

#[cfg(test)]
mod tests {
    use super::progress;
    use serde_json::json;

    #[test]
    fn download_fields_are_independently_optional() {
        assert_eq!(progress(&json!({})), "");
        assert_eq!(progress(&json!({"download_eta":"<1m left"})), "  <1m left");
        assert_eq!(progress(&json!({"download_progress":0.0})), "  0%");
        assert_eq!(
            progress(&json!({"download_progress":42.5,"download_eta":"6m left"})),
            "  42.5% · 6m left"
        );
    }
}
