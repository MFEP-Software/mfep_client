use serde_json::{json, Value};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

pub fn handle(cache_dir: &Path, payload: &Value) -> Result<Value, String> {
    match payload["cmd"].as_str() {
        Some("clear") => clear(cache_dir),
        Some(command) => Err(format!("Unsupported cache command: {command}")),
        None => Err("Cache request requires a string `cmd`".to_string()),
    }
}

fn clear(cache_dir: &Path) -> Result<Value, String> {
    let entries = match fs::read_dir(cache_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(json!({ "status": "cleared", "entries_removed": 0 }));
        }
        Err(error) => return Err(format!("Failed to read cache directory: {error}")),
    };

    let mut removed = 0;
    let mut failures = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                failures.push(error.to_string());
                continue;
            }
        };
        let path = entry.path();
        let result = match entry.file_type() {
            Ok(file_type) if file_type.is_dir() || file_type.is_symlink() => {
                fs::remove_dir_all(&path)
            }
            Ok(_) => fs::remove_file(&path),
            Err(error) => Err(error),
        };

        match result {
            Ok(()) => removed += 1,
            Err(error) => {
                failures.push(format!("{}: {error}", entry.file_name().to_string_lossy()))
            }
        }
    }

    if !failures.is_empty() {
        return Err(format!(
            "Cache cleanup removed {removed} entries but failed: {}",
            failures.join("; ")
        ));
    }

    Ok(json!({ "status": "cleared", "entries_removed": removed }))
}

#[cfg(test)]
mod tests {
    use super::handle;
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("mfep-cache-test-{}-{nonce}", std::process::id()))
    }

    #[test]
    fn clears_nested_entries_without_removing_cache_directory() {
        let cache_dir = unique_temp_dir();
        fs::create_dir_all(cache_dir.join("nested")).unwrap();
        fs::write(cache_dir.join("root.tmp"), b"root").unwrap();
        fs::write(cache_dir.join("nested").join("child.tmp"), b"child").unwrap();

        let response = handle(&cache_dir, &json!({ "cmd": "clear" })).unwrap();

        assert_eq!(response["status"], "cleared");
        assert_eq!(response["entries_removed"], 2);
        assert!(cache_dir.is_dir());
        assert_eq!(fs::read_dir(&cache_dir).unwrap().count(), 0);

        fs::remove_dir_all(cache_dir).unwrap();
    }

    #[test]
    fn clearing_a_missing_cache_directory_is_a_no_op() {
        let cache_dir = unique_temp_dir();

        let response = handle(&cache_dir, &json!({ "cmd": "clear" })).unwrap();

        assert_eq!(response["status"], "cleared");
        assert_eq!(response["entries_removed"], 0);
    }
}
