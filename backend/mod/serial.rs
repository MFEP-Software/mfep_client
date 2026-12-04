use serde_json::{json, Value};
use std::io::{self, BufRead, Read, Write};
use std::time::Duration;

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines().flatten() {
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(&line).unwrap_or(json!({}));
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
            "send_read" => {
                let port_name = req["port"].as_str().unwrap_or("COM3");
                let baud = req["baud"].as_u64().unwrap_or(115200) as u32;
                let data = req["data"].as_str().unwrap_or("");

                match serialport::new(port_name, baud)
                    .timeout(Duration::from_millis(300))
                    .open()
                {
                    Ok(mut port) => {
                        let _ = port.write_all(data.as_bytes());
                        let mut buf = vec![0u8; 1024];
                        let n = port.read(&mut buf).unwrap_or(0);
                        json!({
                            "port": port_name,
                            "received_text": String::from_utf8_lossy(&buf[..n]),
                            "received_bytes": &buf[..n]
                        })
                    }
                    Err(e) => json!({ "error": e.to_string() }),
                }
            }
            _ => json!({ "addon": "serial", "commands": ["ports", "send_read"] }),
        };

        writeln!(stdout, "{}", response).unwrap();
        stdout.flush().unwrap();
    }
}
