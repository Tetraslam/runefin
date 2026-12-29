use super::*;

mod seerr;
pub(super) use seerr::*;

#[derive(clap::Args, Default)]
pub(super) struct Page {
    /// Maximum rows (1–500, default 25 for search, otherwise unlimited)
    #[arg(long, value_parser=clap::value_parser!(u16).range(1..=500))]
    pub limit: Option<u16>,
    #[arg(long, default_value_t = 0)]
    pub offset: u32,
    /// Return only summary fields for library items
    #[arg(long)]
    pub compact: bool,
}

impl Page {
    pub fn apply(&self, value: &mut Value) -> Result<()> {
        let items = value.as_array_mut().context("missing item list")?;
        items.drain(..items.len().min(self.offset as usize));
        if let Some(n) = self.limit {
            items.truncate(usize::from(n));
        }
        if self.compact {
            items.iter_mut().for_each(compact);
        }
        Ok(())
    }
}

pub(super) fn compact(item: &mut Value) {
    let Some(fields) = item.as_object_mut() else {
        return;
    };
    fields.retain(|k, _| {
        matches!(
            k.as_str(),
            "id" | "name"
                | "item_type"
                | "production_year"
                | "series_name"
                | "season_number"
                | "episode_number"
                | "runtime_secs"
                | "played"
                | "position_secs"
        )
    });
    if let Some(year) = fields.remove("production_year") {
        fields.insert("year".into(), year);
    }
}

pub(super) fn shelf(
    items: &mut Value,
    unwatched: bool,
    favorites: bool,
    sort: Option<&str>,
) -> Result<()> {
    let rows = items.as_array_mut().context("missing home shelf")?;
    if favorites {
        rows.retain(|v| v["is_favorite"] == true);
    }
    if unwatched {
        rows.retain(|v| v["played"] == false);
    }
    if let Some(sort) = sort {
        rows.sort_by(|a, b| {
            let order = match sort {
                "recent" | "date" => b["date_created"].as_str().cmp(&a["date_created"].as_str()),
                "year" => b["production_year"]
                    .as_i64()
                    .cmp(&a["production_year"].as_i64()),
                "runtime" => a["runtime_secs"]
                    .as_f64()
                    .unwrap_or_default()
                    .total_cmp(&b["runtime_secs"].as_f64().unwrap_or_default()),
                _ => std::cmp::Ordering::Equal,
            };
            let title = |v: &Value| v["name"].as_str().unwrap_or_default().to_lowercase();
            order
                .then_with(|| title(a).cmp(&title(b)))
                .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
        });
    }
    Ok(())
}

pub(super) fn segments(rows: &[Value]) {
    if rows.is_empty() {
        println!("  no segments");
        return;
    }
    println!(
        "  {:12}  {:>8} -> {:<8}  {:>8}  source",
        "kind", "start", "end", "duration"
    );
    for seg in rows {
        let start = seg["start_secs"].as_f64().unwrap_or_default();
        let end = seg["end_secs"].as_f64().unwrap_or_default();
        println!(
            "  {:12}  {:>8} -> {:<8}  {:>8}  {}",
            seg["kind"].as_str().unwrap_or(""),
            format_duration(start),
            format_duration(end),
            format_duration((end - start).max(0.0)),
            seg["source"].as_str().unwrap_or("")
        );
    }
}

pub(super) fn decision(v: &Value) {
    let index = |key: &str, fallback: &str| {
        v[key]
            .as_i64()
            .map_or_else(|| fallback.to_owned(), |i| i.to_string())
    };
    println!(
        "audio={} sub={} ({}) — {}",
        index("audio_index", "default"),
        index("subtitle_index", "off"),
        v["source"].as_str().unwrap_or_default(),
        v["reason"].as_str().unwrap_or_default()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shelf_filter_and_sort_precede_paging_and_projection() {
        let mut items = json!([
            {"id":"a","played":true,"is_favorite":true,"production_year":2027},
            {"id":"d","played":false,"is_favorite":false,"production_year":2026},
            {"id":"c","played":false,"is_favorite":true,"production_year":2025,"path":"sensitive"},
            {"id":"b","played":false,"is_favorite":true,"production_year":2025}
        ]);
        shelf(&mut items, true, true, Some("year")).unwrap();
        Page {
            limit: Some(1),
            offset: 1,
            compact: true,
        }
        .apply(&mut items)
        .unwrap();
        assert_eq!(items, json!([{"id":"c","played":false,"year":2025}]));
    }
}
