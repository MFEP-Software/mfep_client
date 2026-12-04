use serde_json::{json, Value};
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
        let req: Value = serde_json::from_str(&line).unwrap_or(json!({}));
        let cmd = req["cmd"].as_str().unwrap_or("scan");

        if cmd == "__health__" {
            writeln!(stdout, "{}", json!({ "mod": "net_diag", "status": "ready" })).unwrap();
            stdout.flush().unwrap();
            continue;
        }

        let host = req["host"].as_str().unwrap_or("127.0.0.1");
        let ports: Vec<u16> = req["ports"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_u64().map(|p| p as u16)).collect())
            .unwrap_or_else(|| vec![502, 503, 504, 505, 506, 507, 19090]);

        let mut open = vec![];
        for port in ports {
            if let Ok(mut addrs) = format!("{}:{}", host, port).to_socket_addrs() {
                if let Some(addr) = addrs.next() {
                    if TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok() {
                        open.push(port);
                    }
                }
            }
        }

        writeln!(stdout, "{}", json!({ "host": host, "open_ports": open })).unwrap();
        stdout.flush().unwrap();
    }
}
