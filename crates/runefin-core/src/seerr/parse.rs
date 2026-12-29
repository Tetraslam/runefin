use super::{R, SeerrError::InvalidResponse};
use crate::{SeerrDetail, SeerrRequestItem, SeerrRequestSummary, SeerrSearchResult, SeerrSeason};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn number(v: &Value) -> Option<i32> {
    v.as_i64()?.try_into().ok()
}

fn id(v: &Value) -> R<i64> {
    v.as_i64().filter(|&n| n > 0).ok_or(InvalidResponse)
}

fn image(v: &Value, size: &str) -> Option<String> {
    let file = v.as_str()?.strip_prefix('/')?;
    let (stem, ext) = file.rsplit_once('.')?;
    if stem.is_empty()
        || file.len() > 128
        || file.contains("..")
        || !matches!(ext, "jpg" | "jpeg" | "png" | "webp")
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
    {
        return None;
    }
    Some(format!("https://image.tmdb.org/t/p/{size}/{file}"))
}

fn year(v: &Value) -> Option<String> {
    let date = v["releaseDate"]
        .as_str()
        .or_else(|| v["firstAirDate"].as_str())?;
    date.get(..4)
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .map(str::to_owned)
}

fn title(v: &Value) -> Option<String> {
    text(&v["title"]).or_else(|| text(&v["name"]))
}

fn media_id(info: &Value) -> Option<String> {
    text(&info["jellyfinMediaId"]).or_else(|| text(&info["jellyfinItemId"]))
}

fn status(v: &Value) -> R<Option<i32>> {
    if v.is_null() {
        Ok(None)
    } else {
        number(v).map(Some).ok_or(InvalidResponse)
    }
}

fn card(v: &Value, kind: &str) -> R<SeerrSearchResult> {
    let info = &v["mediaInfo"];
    let code = status(&info["status"])?;
    let label = match code {
        Some(2) => Some("Pending"),
        Some(3) => Some("Processing"),
        Some(4) => Some("Partially Available"),
        Some(5) => Some("Available"),
        Some(_) => Some("Unknown"),
        None => None,
    };
    let request = info["requests"]
        .as_array()
        .into_iter()
        .flatten()
        .max_by_key(|r| {
            (
                matches!(number(&r["status"]), Some(1 | 2)),
                r["createdAt"].as_str(),
                r["id"].as_i64(),
            )
        });
    Ok(SeerrSearchResult {
        id: id(&v["id"])?,
        media_type: kind.into(),
        title: title(v).ok_or(InvalidResponse)?,
        year: year(v),
        overview: text(&v["overview"]),
        poster_path: image(&v["posterPath"], "w342"),
        status: label.map(str::to_owned),
        backdrop_path: image(&v["backdropPath"], "w1280"),
        vote_average: v["voteAverage"].as_f64(),
        jellyfin_media_id: media_id(info),
        media_status_code: code,
        request_status_code: request.and_then(|r| number(&r["status"])),
        is_in_library: false,
    })
}

pub(super) fn cards(v: &Value, fallback: Option<&str>) -> R<Vec<SeerrSearchResult>> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for item in v["results"].as_array().ok_or(InvalidResponse)? {
        let kind = item["mediaType"]
            .as_str()
            .or(fallback)
            .ok_or(InvalidResponse)?;
        if !matches!(kind, "movie" | "tv") {
            continue;
        }
        let entry = card(item, kind)?;
        if seen.insert((kind, entry.id)) {
            result.push(entry);
        }
    }
    Ok(result)
}

// Queue entries report bytes, not percentages. Weight multi-file downloads by size.
fn progress(info: &Value) -> Option<f64> {
    let downloads = &info["downloadStatus"];
    let rows = downloads
        .as_array()
        .map_or_else(|| std::slice::from_ref(downloads), Vec::as_slice);
    let mut total = 0.;
    let mut done = 0.;
    for row in rows {
        let size = row["size"].as_f64();
        let left = row["sizeLeft"]
            .as_f64()
            .or_else(|| row["sizeleft"].as_f64());
        if let (Some(size), Some(left)) = (size, left)
            && size > 0.
        {
            total += size;
            done += (size - left).clamp(0., size);
        } else if rows.len() == 1 {
            let percent = row["progressPercent"].as_f64().or_else(|| {
                row["progress"]
                    .as_f64()
                    .map(|p| if p <= 1. { p * 100. } else { p })
            })?;
            return Some(percent.clamp(0., 100.));
        }
    }
    (total > 0. && total.is_finite()).then(|| (100. * (done / total)).clamp(0., 100.))
}

fn optional_array(v: &Value) -> R<&[Value]> {
    match v {
        Value::Null => Ok(&[]),
        Value::Array(rows) => Ok(rows),
        _ => Err(InvalidResponse),
    }
}

pub(super) fn can_remove(
    request_status: i32,
    media_status: Option<i32>,
    owner: Option<i64>,
    user: Option<i64>,
) -> bool {
    matches!(request_status, 1 | 2)
        && matches!(media_status, None | Some(1..=4))
        && user.is_some_and(|u| u > 0 && Some(u) == owner)
}

pub(super) fn summary(v: &Value, user: Option<i64>) -> R<SeerrRequestSummary> {
    request_summary(v, user, None)
}

fn request_summary(
    v: &Value,
    user: Option<i64>,
    media_status: Option<i32>,
) -> R<SeerrRequestSummary> {
    let owner = &v["requestedBy"];
    let request_status = number(&v["status"]).ok_or(InvalidResponse)?;
    let owner_id = owner["id"].as_i64();
    let nested_status = status(&v["media"]["status"])?;
    let mut seasons = Vec::new();
    for row in optional_array(&v["seasons"])? {
        let n = number(&row["seasonNumber"])
            .or_else(|| number(row))
            .ok_or(InvalidResponse)?;
        if n > 0 {
            seasons.push(n);
        }
    }
    seasons.sort_unstable();
    seasons.dedup();
    Ok(SeerrRequestSummary {
        id: id(&v["id"])?,
        request_status,
        seasons,
        created_at: text(&v["createdAt"]),
        requested_by: text(&owner["displayName"])
            .or_else(|| text(&owner["username"]))
            .or_else(|| text(&owner["jellyfinUsername"])),
        can_remove: can_remove(request_status, media_status, owner_id, user)
            && can_remove(request_status, nested_status, owner_id, user),
    })
}

pub(super) fn parse_request(v: &Value, user: Option<i64>) -> R<SeerrRequestItem> {
    let request = summary(v, user)?;
    let media = &v["media"];
    let kind = v["type"]
        .as_str()
        .or_else(|| v["mediaType"].as_str())
        .or_else(|| media["mediaType"].as_str());
    let kind = kind
        .filter(|s| matches!(*s, "tv" | "movie"))
        .ok_or(InvalidResponse)?;
    let tmdb_id = id(&media["tmdbId"])?;
    let label = if kind == "movie" { "Movie" } else { "TV" };
    Ok(SeerrRequestItem {
        id: request.id,
        media_type: kind.into(),
        tmdb_id,
        title: title(media)
            .or_else(|| title(v))
            .unwrap_or_else(|| format!("{label} #{tmdb_id}")),
        year: year(media).or_else(|| year(v)),
        poster_path: image(&media["posterPath"], "w342")
            .or_else(|| image(&v["posterPath"], "w342")),
        request_status: request.request_status,
        media_status: status(&media["status"])?,
        requested_by: request.requested_by,
        requested_by_id: id(&v["requestedBy"]["id"]).ok(),
        created_at: request.created_at,
        seasons: request.seasons,
        jellyfin_media_id: media_id(media),
        download_progress: progress(media),
        can_remove: request.can_remove,
    })
}

fn seasons(v: &Value, info: &Value) -> R<Vec<SeerrSeason>> {
    let mut states = HashMap::new();
    for row in optional_array(&info["seasons"])? {
        let n = number(&row["seasonNumber"]).ok_or(InvalidResponse)?;
        if states
            .insert(n, number(&row["status"]).ok_or(InvalidResponse)?)
            .is_some()
        {
            return Err(InvalidResponse);
        }
    }
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for row in optional_array(&v["seasons"])? {
        let n = number(&row["seasonNumber"]).ok_or(InvalidResponse)?;
        if n == 0 {
            continue;
        }
        if n < 0 || !seen.insert(n) {
            return Err(InvalidResponse);
        }
        result.push(SeerrSeason {
            season_number: n,
            name: text(&row["name"]).unwrap_or_else(|| format!("Season {n}")),
            episode_count: number(&row["episodeCount"]).unwrap_or_default(),
            air_date: text(&row["airDate"]),
            media_status: states.get(&n).copied(),
        });
    }
    Ok(result)
}

pub(super) fn parse_detail(
    v: &Value,
    kind: &str,
    expected: i64,
    user: Option<i64>,
) -> R<SeerrDetail> {
    let entry = card(v, kind)?;
    let info = &v["mediaInfo"];
    if entry.id != expected
        || !(info.is_null() || info.is_object())
        || v["mediaType"].as_str().is_some_and(|s| s != kind)
        || info["tmdbId"].as_i64().is_some_and(|n| n != expected)
    {
        return Err(InvalidResponse);
    }
    let names = |rows: &Value| {
        rows.as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| text(&r["name"]))
            .collect()
    };
    let credits = &v["credits"];
    let requests = optional_array(&info["requests"])?
        .iter()
        .map(|r| request_summary(r, user, entry.media_status_code))
        .collect::<R<_>>()?;
    Ok(SeerrDetail {
        id: entry.id,
        media_type: entry.media_type,
        title: entry.title,
        tagline: text(&v["tagline"]),
        year: entry.year,
        overview: entry.overview,
        runtime_mins: number(&v["runtime"]).or_else(|| number(&v["episodeRunTime"][0])),
        vote_average: entry.vote_average,
        status_text: text(&v["status"]),
        media_status: entry.media_status_code,
        jellyfin_media_id: entry.jellyfin_media_id,
        poster_path: entry.poster_path,
        backdrop_path: entry.backdrop_path,
        genres: names(&v["genres"]),
        cast: names(&credits["cast"]),
        directors: credits["crew"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["job"] == "Director")
            .filter_map(|r| text(&r["name"]))
            .collect(),
        seasons: seasons(v, info)?,
        requests,
        similar: Vec::new(),
        download_progress: progress(info),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn removal_requires_known_state_and_matching_owner() {
        for code in [1, 2] {
            for state in [None, Some(1), Some(2), Some(3), Some(4)] {
                assert!(can_remove(code, state, Some(24), Some(24)));
                assert!(!can_remove(code, state, None, None));
                assert!(!can_remove(code, state, Some(24), Some(25)));
            }
            for state in [Some(5), Some(99)] {
                assert!(!can_remove(code, state, Some(24), Some(24)));
            }
        }
        for code in [0, 3, 4, 5, 99] {
            assert!(!can_remove(code, None, Some(24), Some(24)));
        }
    }

    #[test]
    fn partial_downloads_weighted_by_bytes_and_clamped() {
        let info =
            json!({"downloadStatus":[{"size":100,"sizeLeft":0},{"size":300,"sizeleft":200}]});
        assert_eq!(progress(&info), Some(50.));
        for (left, expected) in [(-10, 100.), (20, 0.)] {
            assert_eq!(
                progress(&json!({"downloadStatus":[{"size":10,"sizeLeft":left}]})),
                Some(expected)
            );
        }
        assert_eq!(
            progress(&json!({"downloadStatus":[{"size":0,"sizeLeft":0}]})),
            None
        );
    }

    #[test]
    fn prefer_latest_active_request_and_reject_unsafe_art() {
        let row = json!({"id":7,"name":"Planets","posterPath":"/../p.jpg",
            "backdropPath":"/p.jpg?api_key=bad",
            "mediaInfo":{"status":42,"requests":[{"id":5,"status":3},{"id":4,"status":2},{"id":2,"status":1}]}});
        let result = card(&row, "tv").unwrap();
        assert_eq!(result.request_status_code, Some(2));
        assert_eq!(result.media_status_code, Some(42));
        assert!(result.poster_path.is_none() && result.backdrop_path.is_none());
    }
}
