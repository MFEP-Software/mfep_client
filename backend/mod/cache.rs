use serde_json::{Value, json};
use std::env;
use std::fs;
use std::io::{self, BufRead, ErrorKind, Write};
use std::path::{Path, PathBuf};

pub fn handle(cache_dir: &Path, payload: &Value) -> Result<Value, String> {
    match payload["cmd"].as_str() {
        Some("__health__") => Ok(json!({"status": "ready", "module": "cache"})),
        Some("clear") => clear(cache_dir),
        Some("stats") => stats(cache_dir),
        Some(command) => Err(format!("Unsupported cache command: {command}")),
        None => Err("Cache request requires a string `cmd` (clear or stats)".to_string()),
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("Cache module stopped: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let cache_dir = env::var_os("MFEP_CACHE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("backend/cache"));
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut output = stdout.lock();

    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(request) => match handle(&cache_dir, &request) {
                Ok(response) => response,
                Err(error) => json!({ "error": error }),
            },
            Err(error) => json!({ "error": format!("Invalid JSON request: {error}") }),
        };
        writeln!(output, "{response}")?;
        output.flush()?;
    }
    Ok(())
}

fn stats(cache_dir: &Path) -> Result<Value, String> {
    match fs::metadata(cache_dir) {
        Ok(metadata) if metadata.is_dir() => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(json!({ "files": 0, "directories": 0, "bytes": 0 }));
        }
        Ok(_) => return Err("Cache path is not a directory".to_string()),
        Err(error) => return Err(format!("Failed to inspect cache directory: {error}")),
    }

    fn accumulate(
        path: &Path,
        files: &mut u64,
        directories: &mut u64,
        bytes: &mut u64,
    ) -> Result<(), String> {
        for entry in fs::read_dir(path)
            .map_err(|error| format!("Failed to read cache directory: {error}"))?
        {
            let entry = entry.map_err(|error| format!("Failed to read cache entry: {error}"))?;
            let file_type = entry
                .file_type()
                .map_err(|error| format!("Failed to inspect cache entry: {error}"))?;
            if file_type.is_file() {
                *files += 1;
                *bytes += entry
                    .metadata()
                    .map_err(|error| format!("Failed to inspect cache entry: {error}"))?
                    .len();
            } else if file_type.is_dir() {
                *directories += 1;
                accumulate(&entry.path(), files, directories, bytes)?;
            }
        }
        Ok(())
    }

    let mut files = 0_u64;
    let mut directories = 0_u64;
    let mut total_bytes = 0_u64;
    accumulate(cache_dir, &mut files, &mut directories, &mut total_bytes)?;

    Ok(json!({ "files": files, "directories": directories, "bytes": total_bytes }))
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

    #[test]
    fn reports_recursive_cache_usage() {
        let cache_dir = unique_temp_dir();
        fs::create_dir_all(cache_dir.join("nested")).unwrap();
        fs::write(cache_dir.join("root.tmp"), b"root").unwrap();
        fs::write(cache_dir.join("nested").join("child.tmp"), b"child").unwrap();

        let response = handle(&cache_dir, &json!({ "cmd": "stats" })).unwrap();

        assert_eq!(response["files"], 2);
        assert_eq!(response["directories"], 1);
        assert_eq!(response["bytes"], 9);
        fs::remove_dir_all(cache_dir).unwrap();
    }
}
