use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};
use std::time::Duration;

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
        let cmd = req["cmd"].as_str().unwrap_or("ports");

        if cmd == "__health__" {
            writeln!(stdout, "{}", json!({ "mod": "serial", "status": "ready" })).unwrap();
            stdout.flush().unwrap();
            continue;
        }

        let response = match cmd {
            "ports" => match serialport::available_ports() {
                Ok(ports) => {
                    json!({ "ports": ports.into_iter().map(|p| p.port_name).collect::<Vec<_>>() })
                }
                Err(e) => json!({ "error": e.to_string() }),
            },
            "read" | "send_read" => {
                let port_name = req["port"].as_str().unwrap_or("");
                let baud = req["baud"].as_u64().unwrap_or(115200);
                let timeout_ms = req["timeout_ms"].as_u64().unwrap_or(300).clamp(1, 60_000);
                let max_bytes = req["max_bytes"].as_u64().unwrap_or(1024).clamp(1, 4096) as usize;
                if port_name.trim().is_empty() {
                    json!({ "error": "port is required; query ports to choose an available serial device" })
                } else if baud == 0 || baud > u32::MAX as u64 {
                    json!({ "error": "baud must be between 1 and 4294967295" })
                } else if cmd == "send_read" && req["data"].as_str().is_none_or(|data| data.len() > 16384) {
                    json!({ "error": "send_read requires a data string of at most 16384 bytes" })
                } else {
                    match serialport::new(port_name, baud as u32)
                        .timeout(Duration::from_millis(timeout_ms))
                        .open()
                    {
                        Ok(mut port) => {
                            if cmd == "send_read" {
                                let data = req["data"].as_str().unwrap_or("");
                                if let Err(error) = port.write_all(data.as_bytes()) {
                                    json!({ "error": format!("Could not write to {}: {}", port_name, error) })
                                } else {
                                    read_response(&mut port, port_name, max_bytes, timeout_ms)
                                }
                            } else {
                                read_response(&mut port, port_name, max_bytes, timeout_ms)
                            }
                        }
                        Err(error) => json!({ "error": error.to_string() }),
                    }
                }
            }
            _ => json!({ "addon": "serial", "commands": ["ports", "read", "send_read"] }),
        };

        writeln!(stdout, "{}", response).unwrap();
        stdout.flush().unwrap();
    }
}

fn read_response(
    port: &mut Box<dyn serialport::SerialPort>,
    port_name: &str,
    max_bytes: usize,
    timeout_ms: u64,
) -> Value {
    let mut buffer = vec![0_u8; max_bytes];
    match port.read(&mut buffer) {
        Ok(bytes_read) => json!({
            "port": port_name,
            "timed_out": false,
            "received_text": String::from_utf8_lossy(&buffer[..bytes_read]),
            "received_bytes": &buffer[..bytes_read]
        }),
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => json!({
            "port": port_name,
            "timed_out": true,
            "timeout_ms": timeout_ms,
            "received_text": "",
            "received_bytes": []
        }),
        Err(error) => json!({ "error": format!("Could not read from {}: {}", port_name, error) }),
    }
}
