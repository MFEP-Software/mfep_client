use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::{self, BufRead, Write};
use std::net::{TcpStream, ToSocketAddrs};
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
                let _ = writeln!(stdout, "{}", json!({"error":format!("invalid JSON: {error}")}));
                let _ = stdout.flush();
                continue;
            }
        };
        let cmd = req["cmd"].as_str().unwrap_or("scan");

        if cmd == "__health__" {
            writeln!(
                stdout,
                "{}",
                json!({ "mod": "net_diag", "status": "ready" })
            )
            .unwrap();
            stdout.flush().unwrap();
            continue;
        }

        if cmd == "resolve" {
            let host = req["host"].as_str().unwrap_or_default();
            let response = resolve_host(host);
            writeln!(stdout, "{}", response).unwrap();
            stdout.flush().unwrap();
            continue;
        }
        if cmd != "scan" {
            writeln!(
                stdout,
                "{}",
                json!({ "mod": "net_diag", "commands": ["scan", "resolve"] })
            )
            .unwrap();
            stdout.flush().unwrap();
            continue;
        }

        let host = req["host"].as_str().unwrap_or("127.0.0.1");
        let timeout_ms = req["timeout_ms"].as_u64().unwrap_or(150).clamp(10, 2_000);
        let ports: Vec<u16> = match req["ports"].as_array() {
            Some(values) if values.len() <= 256 => {
                let mut ports = Vec::with_capacity(values.len());
                let mut invalid = false;
                for value in values {
                    match value.as_u64().filter(|port| (1..=u16::MAX as u64).contains(port)) {
                        Some(port) => ports.push(port as u16),
                        None => invalid = true,
                    }
                }
                if invalid {
                    let _ = writeln!(stdout, "{}", json!({"error":"ports must be integers from 1 to 65535"}));
                    let _ = stdout.flush();
                    continue;
                }
                ports
            }
            Some(_) => {
                let _ = writeln!(stdout, "{}", json!({"error":"scan accepts at most 256 ports"}));
                let _ = stdout.flush();
                continue;
            }
            None => vec![502, 503, 504, 505, 506, 507, 19090],
        };

        let mut open = vec![];
        for port in ports {
            if let Ok(mut addrs) = format!("{}:{}", host, port).to_socket_addrs() {
                if let Some(addr) = addrs.next() {
                    if TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms)).is_ok() {
                        open.push(port);
                    }
                }
            }
        }

        writeln!(stdout, "{}", json!({ "host": host, "open_ports": open, "timeout_ms": timeout_ms })).unwrap();
        stdout.flush().unwrap();
    }
}

fn resolve_host(host: &str) -> Value {
    if host.trim().is_empty() {
        return json!({ "error": "host is required" });
    }

    match (host, 0).to_socket_addrs() {
        Ok(addresses) => {
            let addresses = addresses
                .map(|address| address.ip().to_string())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            if addresses.is_empty() {
                json!({ "host": host, "addresses": [], "error": "No addresses resolved" })
            } else {
                json!({ "host": host, "addresses": addresses })
            }
        }
        Err(error) => json!({ "host": host, "error": error.to_string() }),
    }
}
