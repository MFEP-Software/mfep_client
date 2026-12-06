use serde_json::{Value, json};
use std::{
    io::BufReader,
    io::{self, BufRead, Write},
    net::TcpStream,
    time::Duration,
};
fn main() {
    let cfg: Value = std::env::var("MOD_CONFIG")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(json!({}));
    let armed = cfg["armed"].as_bool().unwrap_or(false);
    let limit = cfg["max_speed"].as_f64().unwrap_or(0.35).clamp(0.0, 1.0);
    let ttl = cfg["command_ttl_ms"]
        .as_u64()
        .unwrap_or(300)
        .clamp(100, 1000);
    let mut out = io::stdout();
    for line in io::stdin().lock().lines().flatten() {
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(&line).unwrap_or(json!({}));
        let res = match req["cmd"].as_str().unwrap_or("status") {
            "__health__" => json!({"status":"ready","module":"drive","armed":armed}),
            "status" => {
                json!({"status":"ready","armed":armed,"max_speed":limit,"command_ttl_ms":ttl})
            }
            "stop" => send(json!({"kind":"drive","cmd":"stop","ttl_ms":ttl})),
            "set_speed" => {
                if !armed {
                    json!({"error":"drive is disarmed; explicitly arm it in the module configuration"})
                } else {
                    let left = req["left"].as_f64();
                    let right = req["right"].as_f64();
                    match (left, right) {
                        (Some(l), Some(r)) if l.is_finite() && r.is_finite() => send(
                            json!({"kind":"drive","cmd":"set_speed","left":l.clamp(-limit,limit),"right":r.clamp(-limit,limit),"ttl_ms":ttl}),
                        ),
                        _ => json!({"error":"left and right must be finite numbers"}),
                    }
                }
            }
            _ => json!({"error":"unknown command","commands":["status","set_speed","stop"]}),
        };
        let _ = writeln!(out, "{}", res);
        let _ = out.flush();
    }
}
fn send(packet: Value) -> Value {
    let host = std::env::var("KERNEL_TCP_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = std::env::var("KERNEL_TCP_PORT").unwrap_or_else(|_| "19090".into());
    let Ok(addr) = format!("{}:{}", host, port).parse() else {
        return json!({"error":"invalid kernel endpoint"});
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
        return json!({"error":"kernel is unreachable"});
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let request = json!({"action":"packet_manager","payload":{"cmd":"send","transport":"wifi","packet":packet}});
    if writeln!(stream, "{}", request).is_err() {
        return json!({"error":"kernel write failed"});
    }
    let mut response = String::new();
    if BufReader::new(stream).read_line(&mut response).is_err() {
        return json!({"error":"kernel response failed"});
    }
    serde_json::from_str(&response).unwrap_or(json!({"error":"invalid kernel response"}))
}
