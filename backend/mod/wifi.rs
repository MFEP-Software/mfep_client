use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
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

        let response = match cmd {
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
            _ => json!({ "addon": "connector", "commands": ["ping", "heartbeat", "forward"] }),
        };

        writeln!(stdout, "{}", response).unwrap();
        stdout.flush().unwrap();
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
    let mut stream = TcpStream::connect("127.0.0.1:19090").map_err(|e| e.to_string())?;
    let req = json!({ "action": action, "payload": payload });
    writeln!(stream, "{}", req).map_err(|e| e.to_string())?;

    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    reader.read_line(&mut reply).map_err(|e| e.to_string())?;
    serde_json::from_str(&reply).map_err(|e| e.to_string())
}
