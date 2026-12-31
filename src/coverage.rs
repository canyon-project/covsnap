use std::{fs, io::Write, path::Path};

use anyhow::{Context, Result};
use serde_json::{Map, Value, value::RawValue};
use tempfile::NamedTempFile;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const MAPS: [&str; 3] = ["statementMap", "fnMap", "branchMap"];

pub(crate) fn is_coverage(raw: &RawValue) -> bool {
    let Ok(files) = serde_json::from_str::<Map<String, Value>>(raw.get()) else {
        return false;
    };
    !files.is_empty() && files.iter().all(|(path, file)| valid_file(path, file))
}

fn valid_file(path: &str, file: &Value) -> bool {
    let Some(file) = file.as_object() else {
        return false;
    };
    if path.is_empty() || file.get("path").and_then(Value::as_str) != Some(path) {
        return false;
    }
    // Canyon may keep the maps in separate build artifacts and send only counts.
    let maps_optional = file
        .get("buildHash")
        .and_then(Value::as_str)
        .is_some_and(|hash| !hash.is_empty())
        && MAPS.iter().all(|name| !file.contains_key(*name));

    [(MAPS[0], "s"), (MAPS[1], "f"), (MAPS[2], "b")]
        .into_iter()
        .all(|(map, counters)| {
            let Some(counts) = file.get(counters).and_then(Value::as_object) else {
                return false;
            };
            if !maps_optional
                && !file.get(map).and_then(Value::as_object).is_some_and(|map| {
                    map.len() == counts.len() && counts.keys().all(|key| map.contains_key(key))
                })
            {
                return false;
            }
            counts.values().all(|count| {
                if counters == "b" {
                    count.as_array().is_some_and(|v| v.iter().all(is_counter))
                } else {
                    is_counter(count)
                }
            })
        })
}

fn is_counter(value: &Value) -> bool {
    value
        .as_f64()
        .is_some_and(|n| (0.0..=MAX_SAFE_INTEGER).contains(&n) && n.fract() == 0.0)
}

pub(crate) fn save(destination: &Path, raw: &RawValue) -> Result<()> {
    let dir = destination.parent().context("missing output directory")?;
    fs::create_dir_all(dir).context("could not create output directory")?;
    let mut temp = NamedTempFile::new_in(dir).context("could not create temporary snapshot")?;
    temp.write_all(raw.get().as_bytes())
        .context("could not write snapshot")?;
    temp.as_file()
        .sync_all()
        .context("could not sync snapshot")?;
    temp.persist_noclobber(destination)
        .context("could not move snapshot into place")?;
    Ok(())
}
