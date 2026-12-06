use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::time::Duration;

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines().flatten() {
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(&line).unwrap_or(json!({}));
        let cmd = req["cmd"].as_str().unwrap_or("list");

        if cmd == "__health__" {
            writeln!(stdout, "{}", json!({ "mod": "usb", "status": "ready" })).unwrap();
            stdout.flush().unwrap();
            continue;
        }

        let response = match cmd {
            "list" => match rusb::devices() {
                Ok(devices) => {
                    let list: Vec<Value> = devices
                        .iter()
                        .filter_map(|d| {
                            let desc = d.device_descriptor().ok()?;
                            Some(json!({
                                "bus": d.bus_number(),
                                "address": d.address(),
                                "vid": format!("0x{:04X}", desc.vendor_id()),
                                "pid": format!("0x{:04X}", desc.product_id()),
                                "class": desc.class_code(),
                                "subclass": desc.sub_class_code(),
                                "protocol": desc.protocol_code(),
                            }))
                        })
                        .collect();
                    json!({ "usb_devices": list })
                }
                Err(e) => json!({ "error": e.to_string() }),
            },
            "usb_transfer" => {
                let parse_id = |field: &str| -> Result<u16, String> {
                    let value = req[field].as_str().ok_or_else(|| format!("{field} must be a four-digit hexadecimal string"))?;
                    let value = value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")).unwrap_or(value);
                    if value.len() != 4 { return Err(format!("{field} must contain exactly four hexadecimal digits")); }
                    u16::from_str_radix(value, 16).map_err(|_| format!("{field} is not valid hexadecimal"))
                };
                let transfer = (|| -> Result<Value, String> {
                    let vid = parse_id("vid")?;
                    let pid = parse_id("pid")?;
                    let endpoint = req["endpoint"].as_u64().ok_or("endpoint must be an integer from 1 to 15")?;
                    if !(1..=15).contains(&endpoint) { return Err("bulk OUT endpoint must be from 1 to 15".into()); }
                    let values = req["bytes"].as_array().ok_or("bytes must be an array of integers")?;
                    if values.is_empty() || values.len() > 16_384 { return Err("bytes must contain 1 to 16384 items".into()); }
                    let mut data = Vec::with_capacity(values.len());
                    for value in values {
                        let byte = value.as_u64().filter(|byte| *byte <= 255).ok_or("every bytes item must be in the range 0 to 255")?;
                        data.push(byte as u8);
                    }
                    match rusb::open_device_with_vid_pid(vid, pid) {
                    Some(handle) => {
                        let written = handle.write_bulk(endpoint as u8, &data, Duration::from_millis(500)).map_err(|e| e.to_string())?;
                        if written != data.len() { return Err(format!("short USB write: {written}/{} bytes", data.len())); }
                        Ok(json!({ "status": "ok", "bytes_written": written }))
                        }
                    None => {
                        Err(format!("USB device {:04X}:{:04X} not found", vid, pid))
                    }
                    }
                })();
                transfer.unwrap_or_else(|error| json!({"error": error}))
            }
            _ => json!({ "addon": "usb", "commands": ["list", "usb_transfer"] }),
        };

        writeln!(stdout, "{}", response).unwrap();
        stdout.flush().unwrap();
    }
}
