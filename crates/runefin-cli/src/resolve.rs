use super::*;
use anyhow::ensure;

pub(super) fn finite(raw: &str) -> Result<f64> {
    let value = raw.parse::<f64>()?;
    ensure!(value.is_finite(), "expected finite seconds");
    Ok(value)
}

pub(super) fn nonnegative(raw: &str) -> Result<f64> {
    let value = finite(raw)?;
    ensure!(value >= 0.0, "expected nonnegative seconds");
    Ok(value)
}

pub(super) fn seek(raw: &str) -> Result<String> {
    finite(raw)?;
    Ok(raw.to_owned())
}

pub(super) fn subtitle(raw: &str) -> Result<i32> {
    if raw == "off" {
        return Ok(-1);
    }
    let value = raw.parse::<i32>()?;
    ensure!(value >= -1, "expected a subtitle index or off");
    Ok(value)
}

pub(super) fn parse_deeplink(uri: &str) -> Result<Value> {
    // Check the original path before a URL parser can normalize away dot segments.
    let rest = uri
        .strip_prefix("runefin://")
        .context("expected runefin:// URL")?;
    ensure!(
        !uri.contains('#') && !uri.contains(char::is_control),
        "invalid deeplink"
    );
    if rest == "admin" || rest == "admin/" {
        return Ok(json!({"cmd":"navigate","route":"admin"}));
    }
    let (host, path) = rest.split_once('/').context("missing item ID")?;
    ensure!(matches!(host, "item" | "play"), "unsupported deeplink host");
    let (raw, at) = if let Some((raw, query)) = path.split_once('?') {
        ensure!(host == "play", "only play accepts at");
        let secs = query.strip_prefix("at=").context("expected ?at=seconds")?;
        (raw, Some(nonnegative(secs)?))
    } else {
        (path, None)
    };
    for (i, _) in raw.match_indices('%') {
        ensure!(
            raw.as_bytes()
                .get(i + 1..i + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit)),
            "invalid percent escape"
        );
    }
    let id = urlencoding::decode(raw).context("invalid item ID encoding")?;
    ensure!(
        !matches!(id.trim(), "" | "." | "..")
            && !id.contains(['/', '\\'])
            && !id.contains(char::is_control),
        "invalid item ID"
    );
    Ok(if host == "play" {
        json!({"cmd":"play","item_id":id,"start_secs":at})
    } else {
        json!({"cmd":"navigate","route":"detail","item_id":id})
    })
}

pub(super) async fn resolve_item(api: &Api, raw: &str, series_only: bool) -> Result<String> {
    let raw = raw.trim();
    ensure!(
        !matches!(raw, "" | "." | ".."),
        "expected an item ID or title"
    );
    let encoded = urlencoding::encode(raw);
    match api.get(&format!("/items/{encoded}")).await {
        Ok(detail) => {
            ensure!(
                detail["item"]["id"] == raw,
                "unexpected item in runefind reply"
            );
            ensure!(
                !series_only || detail["item"]["item_type"] == "Series",
                "expected a series ID"
            );
            return Ok(raw.to_owned());
        }
        Err(err)
            if err.downcast_ref::<reqwest::StatusCode>()
                == Some(&reqwest::StatusCode::NOT_FOUND) => {}
        Err(err) => return Err(err),
    }
    let results = api.get(&format!("/search?q={encoded}&limit=501")).await?;
    let rows = results["local"]
        .as_array()
        .context("missing local search results")?;
    ensure!(rows.len() <= 500, "too many matches; use an item ID");
    let mut candidates: Vec<_> = rows
        .iter()
        .filter(|r| !series_only || r["item_type"] == "Series")
        .collect();
    let title = raw.to_lowercase();
    let exact = |r: &&Value| {
        r["name"]
            .as_str()
            .is_some_and(|n| n.to_lowercase() == title)
    };
    if candidates.iter().any(exact) {
        candidates.retain(exact);
    }
    ensure!(
        !candidates.is_empty(),
        "no matching {}",
        if series_only { "series" } else { "item" }
    );
    ensure!(
        candidates.len() == 1,
        "ambiguous title; specify one of these IDs: {}",
        candidates
            .iter()
            .take(10)
            .filter_map(|r| r["id"].as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(candidates[0]["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("missing item ID")?
        .to_owned())
}
