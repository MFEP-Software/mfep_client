use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines().flatten() {
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(&line).unwrap_or(json!({}));
        let cmd = req["cmd"].as_str().unwrap_or("ping");

        if cmd == "__health__" {
            writeln!(
                stdout,
                "{}",
                json!({ "mod": "connector", "status": "ready" })
            )
            .unwrap();
            stdout.flush().unwrap();
            continue;
        }

        let response = match cmd {
            "status" => match forward_to_kernel("kernel_ready", json!({})) {
                Ok(response) => response,
                Err(error) => json!({ "error": error }),
            },
            "ping" | "heartbeat" => {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                json!({
                    "connector": "online",
                    "kernel_bus": "127.0.0.1:19090",
                    "timestamp": ts
                })
            }
            "forward" => {
                let target_action = req["target_action"].as_str().unwrap_or("kernel_stats");
                let inner_payload = req["data"].clone();
                match forward_to_kernel(target_action, inner_payload) {
                    Ok(res) => res,
                    Err(e) => json!({ "error": e }),
                }
            }
            _ => {
                json!({ "addon": "connector", "commands": ["status", "ping", "heartbeat", "forward"] })
            }
        };

        writeln!(stdout, "{}", response).unwrap();
        stdout.flush().unwrap();
    }
}

fn forward_to_kernel(action: &str, payload: Value) -> Result<Value, String> {
    if action.trim().is_empty() {
        return Err("kernel action is required".into());
    }
    let host = std::env::var("KERNEL_TCP_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = std::env::var("KERNEL_TCP_PORT").ok().and_then(|value| value.parse::<u16>().ok()).unwrap_or(19090);
    let address = format!("{host}:{port}").to_socket_addrs().map_err(|error| error.to_string())?.next().ok_or("kernel host did not resolve")?;
    let mut stream = TcpStream::connect_timeout(&address, std::time::Duration::from_secs(2)).map_err(|error| error.to_string())?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(2))).map_err(|error| error.to_string())?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(2))).map_err(|error| error.to_string())?;
    let req = json!({ "action": action, "payload": payload });
    writeln!(stream, "{}", req).map_err(|e| e.to_string())?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).map_err(|e| e.to_string())?;
    serde_json::from_str(&reply).map_err(|e| e.to_string())
}
