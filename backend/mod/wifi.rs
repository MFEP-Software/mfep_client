use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::process::Command;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    thread::spawn(|| {
        if let Ok(listener) = TcpListener::bind("127.0.0.1:19091") {
            for stream in listener.incoming().flatten() {
                thread::spawn(|| handle_client_relay(stream));
            }
        }
    });

    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines().flatten() {
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(&line).unwrap_or(json!({}));
        let cmd = req["cmd"].as_str().unwrap_or("ping");

        if cmd == "__health__" {
            writeln!(stdout, "{}", json!({ "mod": "wifi", "status": "ready" })).unwrap();
            stdout.flush().unwrap();
            continue;
        }

        let response = match cmd {
            "status" => wifi_status(),
            "ping" | "heartbeat" => {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                json!({
                    "connector": "online",
                    "kernel_bus": "127.0.0.1:19090",
                    "external_relay": "127.0.0.1:19091",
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
            _ => json!({ "mod": "wifi", "commands": ["status", "ping", "heartbeat", "forward"] }),
        };

        writeln!(stdout, "{}", response).unwrap();
        stdout.flush().unwrap();
    }
}

fn wifi_status() -> Value {
    let (program, args): (&str, &[&str]) = if cfg!(windows) {
        ("netsh", &["wlan", "show", "interfaces"])
    } else {
        (
            "nmcli",
            &[
                "-t",
                "-f",
                "DEVICE,TYPE,STATE,CONNECTION",
                "device",
                "status",
            ],
        )
    };

    match Command::new(program).args(args).output() {
        Ok(output) if output.status.success() => json!({
            "status": "ok",
            "platform": if cfg!(windows) { "windows" } else { "linux" },
            "details": String::from_utf8_lossy(&output.stdout).trim()
        }),
        Ok(output) => json!({
            "error": String::from_utf8_lossy(&output.stderr).trim(),
            "exit_code": output.status.code()
        }),
        Err(error) => json!({ "error": format!("Could not run {}: {}", program, error) }),
    }
}

fn handle_client_relay(mut client_stream: TcpStream) {
    let reader = BufReader::new(client_stream.try_clone().unwrap());
    for line in reader.lines().flatten() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(mut kernel_stream) = TcpStream::connect("127.0.0.1:19090") {
            let _ = writeln!(kernel_stream, "{}", line);
            let mut k_reader = BufReader::new(kernel_stream);
            let mut reply = String::new();
            if k_reader.read_line(&mut reply).is_ok() {
                let _ = client_stream.write_all(reply.as_bytes());
            }
        }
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
