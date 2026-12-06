use serde_json::{Value, json};
use std::env;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Component, Path, PathBuf};
const MAX_FILE_BYTES: u64 = 1_048_576;

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines().flatten() {
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(req) => req,
            Err(error) => {
                writeln!(stdout, "{}", json!({"error":format!("invalid JSON: {error}")})).unwrap();
                stdout.flush().unwrap();
                continue;
            }
        };
        let cmd = req["cmd"].as_str().unwrap_or("list");

        if cmd == "__health__" {
            writeln!(stdout, "{}", json!({ "mod": "files", "status": "ready" })).unwrap();
            stdout.flush().unwrap();
            continue;
        }

        let path = match resolve_target_path(
            req["path"].as_str().unwrap_or("."),
            req["in_cache"].as_bool().unwrap_or(false),
        ) {
            Ok(path) => path,
            Err(error) => {
                writeln!(stdout, "{}", json!({"error":error})).unwrap();
                stdout.flush().unwrap();
                continue;
            }
        };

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
            "read_bytes" => match fs::metadata(&path) {
                Ok(meta) if meta.len() <= MAX_FILE_BYTES => match fs::read(&path) {
                    Ok(b) => json!({ "path": path.to_string_lossy(), "size": b.len(), "bytes": b }),
                    Err(e) => json!({ "error": e.to_string() }),
                },
                Ok(_) => json!({"error":"file exceeds 1 MiB read limit"}),
                Err(e) => json!({"error":e.to_string()}),
            },
            "write_bytes" => {
                let bytes = match parse_bytes(&req["bytes"]) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        writeln!(stdout, "{}", json!({"error":error})).unwrap();
                        stdout.flush().unwrap();
                        continue;
                    }
                };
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

fn resolve_target_path(raw: &str, in_cache: bool) -> Result<PathBuf, String> {
    if in_cache {
        let cache_dir = env::var("MFEP_CACHE_DIR").unwrap_or_else(|_| "backend/cache".to_string());
        let relative = Path::new(raw);
        if relative.is_absolute() || relative.components().any(|part| matches!(part, Component::ParentDir | Component::RootDir | Component::Prefix(_))) {
            return Err("cache paths must be relative and cannot contain parent traversal".into());
        }
        return Ok(Path::new(&cache_dir).join(relative));
    }
    Ok(PathBuf::from(raw))
}

fn parse_bytes(value: &Value) -> Result<Vec<u8>, String> {
    let values = value.as_array().ok_or("bytes must be an array of integers")?;
    if values.len() > MAX_FILE_BYTES as usize {
        return Err("write exceeds 1 MiB limit".into());
    }
    values.iter().map(|value| value.as_u64().filter(|byte| *byte <= 255).map(|byte| byte as u8).ok_or_else(|| "each byte must be an integer from 0 to 255".into())).collect()
}
