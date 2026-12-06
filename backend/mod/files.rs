use serde_json::{Value, json};
use std::env;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines().flatten() {
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(&line).unwrap_or(json!({}));
        let cmd = req["cmd"].as_str().unwrap_or("list");

        if cmd == "__health__" {
            writeln!(stdout, "{}", json!({ "mod": "files", "status": "ready" })).unwrap();
            stdout.flush().unwrap();
            continue;
        }

        let path = resolve_target_path(
            req["path"].as_str().unwrap_or("."),
            req["in_cache"].as_bool().unwrap_or(false),
        );

        let response = match cmd {
            "list" => match fs::read_dir(&path) {
                Ok(entries) => {
                    let mut items = Vec::new();
                    let mut error = None;
                    for entry in entries {
                        match entry.and_then(|entry| {
                            let metadata = entry.metadata()?;
                            Ok(json!({
                                "name": entry.file_name().to_string_lossy(),
                                "is_dir": metadata.is_dir(),
                                "is_file": metadata.is_file(),
                                "size": metadata.len()
                            }))
                        }) {
                            Ok(item) => items.push(item),
                            Err(err) => error = Some(err.to_string()),
                        }
                    }
                    match error {
                        Some(error) => json!({ "error": error }),
                        None => {
                            items.sort_by(|left: &Value, right: &Value| {
                                left["name"].as_str().cmp(&right["name"].as_str())
                            });
                            json!({ "path": path.to_string_lossy(), "items": items })
                        }
                    }
                }
                Err(e) => json!({ "error": e.to_string() }),
            },
            "stat" => match fs::metadata(&path) {
                Ok(metadata) => json!({
                    "path": path.to_string_lossy(),
                    "is_file": metadata.is_file(),
                    "is_dir": metadata.is_dir(),
                    "size": metadata.len(),
                    "readonly": metadata.permissions().readonly()
                }),
                Err(error) => json!({ "error": error.to_string() }),
            },
            "read_bytes" => match fs::read(&path) {
                Ok(b) => json!({ "path": path.to_string_lossy(), "size": b.len(), "bytes": b }),
                Err(e) => json!({ "error": e.to_string() }),
            },
            "write_bytes" => {
                let bytes: Vec<u8> = req["bytes"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_u64().map(|n| n as u8))
                            .collect()
                    })
                    .unwrap_or_default();
                match fs::write(&path, &bytes) {
                    Ok(_) => {
                        json!({ "status": "ok", "path": path.to_string_lossy(), "written": bytes.len() })
                    }
                    Err(e) => json!({ "error": e.to_string() }),
                }
            }
            "delete" => match fs::remove_file(&path) {
                Ok(_) => json!({ "status": "deleted", "path": path.to_string_lossy() }),
                Err(e) => json!({ "error": e.to_string() }),
            },
            _ => {
                json!({ "addon": "files", "commands": ["list", "stat", "read_bytes", "write_bytes", "delete"] })
            }
        };

        writeln!(stdout, "{}", response).unwrap();
        stdout.flush().unwrap();
    }
}

fn resolve_target_path(raw: &str, in_cache: bool) -> PathBuf {
    if in_cache {
        let cache_dir = env::var("MFEP_CACHE_DIR").unwrap_or_else(|_| "backend/cache".to_string());
        return Path::new(&cache_dir).join(raw);
    }
    PathBuf::from(raw)
}
