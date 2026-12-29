use super::*;

use anyhow::{bail, ensure};
use serde_json::Map;

pub(super) fn project_discover(bundle: &Value, shelf: Option<&str>) -> Result<Value> {
    let Some(shelf) = shelf else {
        return Ok(bundle.clone());
    };
    let fields = bundle.as_object().context("invalid Discover bundle")?;
    let keys: &[&str] = match shelf {
        "trending" => &["status", "trending"],
        "movies" => &["status", "movies"],
        "tv" => &["status", "tv"],
        "upcoming" => &["status", "upcoming_movies", "upcoming_tv"],
        other => bail!("unknown Discover shelf '{other}'"),
    };
    let mut out = Map::new();
    for key in keys {
        let value = fields
            .get(*key)
            .with_context(|| format!("Discover bundle is missing '{key}'"))?;
        out.insert((*key).to_owned(), value.clone());
    }
    Ok(Value::Object(out))
}

// Distinguish explicit `all` from an omitted flag until we validate the media type.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Seasons(pub Option<Vec<i32>>);

pub(super) fn parse_seasons(raw: &str) -> Result<Seasons> {
    let raw = raw.trim();
    ensure!(
        !raw.is_empty(),
        "expected --seasons all or comma-separated positive numbers"
    );
    if raw == "all" {
        return Ok(Seasons(None));
    }
    let mut seasons = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        ensure!(!part.is_empty(), "empty season number");
        let season: i32 = part
            .parse()
            .with_context(|| format!("invalid season '{part}'"))?;
        ensure!(season > 0, "season numbers must be positive");
        seasons.push(season);
    }
    seasons.sort_unstable();
    ensure!(
        seasons.windows(2).all(|pair| pair[0] < pair[1]),
        "season numbers must be unique"
    );
    Ok(Seasons(Some(seasons)))
}

pub(super) fn resolve_profile(profiles: &Value, choice: &str) -> Result<(i64, i64)> {
    let rows = profiles.as_array().context("invalid Seerr profile list")?;
    let choice = choice.trim();
    ensure!(!choice.is_empty(), "profile must not be blank");
    let numeric = if let Ok(id) = choice.parse::<i64>() {
        ensure!(id > 0, "profile ID must be positive");
        Some(id)
    } else {
        None
    };
    let mut matches: Vec<(i64, i64)> = Vec::new();
    for row in rows {
        let matched = match numeric {
            Some(id) => row["profile_id"].as_i64() == Some(id),
            None => row["name"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(choice)),
        };
        if !matched {
            continue;
        }
        let server_id = row["server_id"]
            .as_i64()
            .context("profile is missing server_id")?;
        let profile_id = row["profile_id"]
            .as_i64()
            .context("profile is missing profile_id")?;
        ensure!(server_id >= 0, "profile has an invalid server_id");
        ensure!(profile_id > 0, "profile has an invalid profile_id");
        matches.push((server_id, profile_id));
    }
    matches.sort_unstable();
    matches.dedup();
    match matches.as_slice() {
        [] => bail!("profile '{choice}' not found"),
        [pair] => Ok(*pair),
        _ => bail!("profile '{choice}' is ambiguous"),
    }
}

pub(super) fn request_body(
    media_type: &str,
    tmdb_id: i64,
    seasons: Option<Vec<i32>>,
    profile: Option<(i64, i64)>,
) -> Result<Value> {
    ensure!(
        matches!(media_type, "movie" | "tv"),
        "media type must be movie or tv"
    );
    ensure!(tmdb_id > 0, "TMDB ID must be positive");
    if media_type == "movie" {
        ensure!(seasons.is_none(), "movie requests cannot include seasons");
    }
    if let Some(ref list) = seasons {
        ensure!(!list.is_empty(), "season list must not be empty");
        ensure!(
            list.iter().all(|season| *season > 0),
            "season numbers must be positive"
        );
        ensure!(
            list.windows(2).all(|pair| pair[0] < pair[1]),
            "season numbers must be unique and sorted"
        );
    }
    let mut body = json!({"media_type": media_type, "tmdb_id": tmdb_id});
    if let Some(seasons) = seasons {
        body["seasons"] = json!(seasons);
    }
    if let Some((server_id, profile_id)) = profile {
        ensure!(server_id >= 0, "invalid server ID");
        ensure!(profile_id > 0, "invalid profile ID");
        body["server_id"] = json!(server_id);
        body["profile_id"] = json!(profile_id);
    }
    Ok(body)
}

pub(super) fn ensure_request_receipt(receipt: &Value) -> Result<()> {
    let receipt = receipt
        .as_object()
        .context("missing Seerr request receipt")?;
    ensure!(
        receipt
            .get("id")
            .and_then(Value::as_i64)
            .is_some_and(|id| id > 0),
        "Seerr request was not confirmed with a request ID"
    );
    ensure!(
        receipt
            .get("request_status")
            .and_then(Value::as_i64)
            .is_some(),
        "Seerr request receipt is missing its status"
    );
    Ok(())
}

pub(super) fn ensure_cancel_receipt(receipt: &Value, request_id: i64) -> Result<()> {
    let receipt = receipt
        .as_object()
        .context("missing Seerr cancellation receipt")?;
    ensure!(
        receipt.get("cancelled") == Some(&Value::Bool(true)),
        "Seerr did not confirm the cancellation"
    );
    ensure!(
        receipt.get("id").and_then(Value::as_i64) == Some(request_id),
        "Seerr cancelled a different request"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discover_projects_selected_shelves_and_keeps_status() {
        let bundle = json!({
            "status": {"configured": true, "active": true},
            "trending": [{"id": 1}],
            "movies": [{"id": 2}],
            "tv": [{"id": 3}],
            "upcoming_movies": [{"id": 4}],
            "upcoming_tv": [{"id": 5}],
        });
        assert_eq!(project_discover(&bundle, None).unwrap(), bundle);
        assert_eq!(
            project_discover(&bundle, Some("movies")).unwrap(),
            json!({"status": bundle["status"], "movies": [{"id": 2}]})
        );
        assert_eq!(
            project_discover(&bundle, Some("upcoming")).unwrap(),
            json!({
                "status": bundle["status"],
                "upcoming_movies": [{"id": 4}],
                "upcoming_tv": [{"id": 5}],
            })
        );
        assert!(project_discover(&bundle, Some("bogus")).is_err());
        assert!(project_discover(&json!({"status": {}}), Some("tv")).is_err());
    }

    #[test]
    fn seasons_parse_all_sorts_and_rejects_invalid() {
        assert_eq!(parse_seasons(" all ").unwrap(), Seasons(None));
        assert_eq!(parse_seasons(" 2, 1 ").unwrap(), Seasons(Some(vec![1, 2])));
        for bad in ["", " ", "all,1", "0", "-1", "1,,2", "1,", "1,1,3", "one"] {
            assert!(parse_seasons(bad).is_err(), "{bad:?} should be rejected");
        }
        assert!(parse_seasons("2,1,2").is_err());
    }

    #[test]
    fn profile_resolves_by_exact_name_or_numeric_id() {
        let profiles = json!([
            {"server_id": 0, "profile_id": 8, "name": "Standard", "is_default": true},
            {"server_id": 0, "profile_id": 9, "name": "Cinema", "is_default": false},
            {"server_id": 1, "profile_id": 9, "name": "Cinema", "is_default": false},
        ]);
        assert_eq!(resolve_profile(&profiles, "standard").unwrap(), (0, 8));
        assert_eq!(resolve_profile(&profiles, "  Standard ").unwrap(), (0, 8));
        assert_eq!(resolve_profile(&profiles, "8").unwrap(), (0, 8));
        assert!(resolve_profile(&profiles, "cinema").is_err());
        assert!(resolve_profile(&profiles, "9").is_err());
        assert!(resolve_profile(&profiles, "imax").is_err());
        assert!(resolve_profile(&profiles, "0").is_err());
        assert_eq!(
            resolve_profile(
                &json!([{"server_id": 1, "profile_id": 9, "name": "Cinema"}]),
                "Cinema"
            )
            .unwrap(),
            (1, 9)
        );
    }

    #[test]
    fn request_body_builds_expected_wire_payload() {
        assert_eq!(
            request_body("movie", 693134, None, Some((0, 8))).unwrap(),
            json!({"media_type": "movie", "tmdb_id": 693134, "server_id": 0, "profile_id": 8})
        );
        assert_eq!(
            request_body("tv", 1396, Some(vec![1, 2]), None).unwrap(),
            json!({"media_type": "tv", "tmdb_id": 1396, "seasons": [1, 2]})
        );
        assert!(request_body("movie", 1, Some(vec![1]), None).is_err());
        assert!(request_body("tv", 1, Some(vec![2, 1]), None).is_err());
        assert!(request_body("tv", 1, Some(vec![1, 1]), None).is_err());
    }

    #[test]
    fn receipts_require_confirmed_ids_and_statuses() {
        assert!(ensure_request_receipt(&json!({"id": 4, "request_status": 1})).is_ok());
        assert!(ensure_request_receipt(&json!({"id": 0, "request_status": 1})).is_err());
        assert!(ensure_request_receipt(&json!({"id": 4})).is_err());
        assert!(ensure_request_receipt(&json!({"cancelled": true})).is_err());
        assert!(ensure_cancel_receipt(&json!({"id": 4, "cancelled": true}), 4).is_ok());
        assert!(ensure_cancel_receipt(&json!({"id": 4, "cancelled": false}), 4).is_err());
        assert!(ensure_cancel_receipt(&json!({"id": 5, "cancelled": true}), 4).is_err());
    }
}
