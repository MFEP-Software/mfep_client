use serde_json::{Value, json};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

fn io_error(action: &str, error: &std::io::Error) -> String {
    format!(
        "Could not {} application log (OS error {:?})",
        action,
        error.raw_os_error()
    )
}

pub fn handle(data_dir: &str, payload: &Value) -> Result<Value, String> {
    let path = Path::new(data_dir).join("application.log");
    let command = payload["cmd"].as_str().unwrap_or("read");
    match command {
        "__health__" => Ok(json!({"status": "ready", "module": "log"})),
        "write" => {
            let message = payload["message"]
                .as_str()
                .ok_or("Missing required 'message' string")?;
            if message.trim().is_empty() {
                return Err("Log message cannot be empty".to_string());
            }
            if message.len() > 16_384 {
                return Err("Log message exceeds the 16384-byte limit".to_string());
            }
            let level = payload["level"].as_str().unwrap_or("INFO").to_uppercase();
            if !matches!(level.as_str(), "DEBUG" | "INFO" | "WARN" | "ERROR") {
                return Err("Log level must be DEBUG, INFO, WARN, or ERROR".to_string());
            }
            fs::create_dir_all(data_dir)
                .map_err(|error| io_error("create the log directory for", &error))?;
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let entry = json!({
                "timestamp": timestamp,
                "level": level,
                "message": message,
                "source": payload["source"].as_str().unwrap_or("client")
            });
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|error| io_error("open", &error))?;
            writeln!(file, "{}", entry).map_err(|error| io_error("write to", &error))?;
            Ok(json!({"written": true, "entry": entry}))
        }
        "read" | "export" => {
            let file = match fs::File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(json!({"entries": [], "path": path}));
                }
                Err(error) => return Err(io_error("read", &error)),
            };
            let limit = payload["limit"].as_u64().unwrap_or(100).clamp(1, 1000) as usize;
            let lines = BufReader::new(file)
                .lines()
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| io_error("read", &error))?;
            let level_filter = payload["level"].as_str().map(str::to_uppercase);
            let source_filter = payload["source"].as_str();
            let parsed_entries = lines
                .iter()
                .map(|line| serde_json::from_str::<Value>(line))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| format!("Application log contains invalid JSON: {}", error))?;
            let entries = parsed_entries
                .into_iter()
                .rev()
                .filter(|entry| {
                    level_filter
                        .as_deref()
                        .map_or(true, |level| entry["level"].as_str() == Some(level))
                        && source_filter
                            .map_or(true, |source| entry["source"].as_str() == Some(source))
                })
                .take(limit)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>();
            if command == "export" {
                return Ok(json!({
                    "entries": entries,
                    "text": entries.iter().map(Value::to_string).collect::<Vec<_>>().join("\n"),
                    "path": path
                }));
            }
            Ok(json!({"entries": entries, "path": path}))
        }
        "clear" => {
            fs::create_dir_all(data_dir)
                .map_err(|error| io_error("create the log directory for", &error))?;
            fs::write(&path, "").map_err(|error| io_error("clear", &error))?;
            Ok(json!({"cleared": true, "path": path}))
        }
        _ => Err("Supported log commands: write, read, export, clear".to_string()),
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("Log module stopped: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let data_dir = env::var("MFEP_DATA_DIR").unwrap_or_else(|_| "backend/data".to_string());
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut output = stdout.lock();

    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(request) => match handle(&data_dir, &request) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_reads_and_clears_log_entries() {
        let data_dir = std::env::temp_dir().join(format!("mfep-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data_dir);
        let data_dir = data_dir.to_string_lossy().to_string();

        let written = handle(
            &data_dir,
            &json!({"cmd": "write", "level": "warn", "message": "Test message"}),
        )
        .unwrap();
        assert_eq!(written["written"], true);

        let read = handle(&data_dir, &json!({"cmd": "read", "limit": 1})).unwrap();
        assert_eq!(read["entries"].as_array().unwrap().len(), 1);
        assert_eq!(read["entries"][0]["level"], "WARN");

        handle(
            &data_dir,
            &json!({"cmd": "write", "level": "ERROR", "source": "kernel", "message": "Second message"}),
        )
        .unwrap();
        let filtered = handle(
            &data_dir,
            &json!({"cmd": "read", "level": "error", "source": "kernel"}),
        )
        .unwrap();
        assert_eq!(filtered["entries"].as_array().unwrap().len(), 1);
        assert_eq!(filtered["entries"][0]["message"], "Second message");

        handle(&data_dir, &json!({"cmd": "clear"})).unwrap();
        let read = handle(&data_dir, &json!({"cmd": "read"})).unwrap();
        assert!(read["entries"].as_array().unwrap().is_empty());
        fs::remove_dir_all(data_dir).unwrap();
    }
}
