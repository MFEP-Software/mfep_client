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
                let vid = u16::from_str_radix(
                    req["vid"]
                        .as_str()
                        .unwrap_or("0483")
                        .trim_start_matches("0x"),
                    16,
                )
                .unwrap_or(0);
                let pid = u16::from_str_radix(
                    req["pid"]
                        .as_str()
                        .unwrap_or("3748")
                        .trim_start_matches("0x"),
                    16,
                )
                .unwrap_or(0);
                let ep = req["endpoint"].as_u64().unwrap_or(0x01) as u8;
                let data: Vec<u8> = req["bytes"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_u64().map(|n| n as u8))
                            .collect()
                    })
                    .unwrap_or_default();

                match rusb::open_device_with_vid_pid(vid, pid) {
                    Some(handle) => {
                        match handle.write_bulk(ep, &data, Duration::from_millis(500)) {
                        Ok(written) => json!({ "status": "ok", "bytes_written": written }),
                        Err(e) => json!({ "error": e.to_string() }),
                        }
                    }
                    None => {
                        json!({ "error": format!("USB device {:04X}:{:04X} not found", vid, pid) })
                    }
                }
            }
            "swd_flash" => json!({
                "status": "swd_interface_ready",
                "protocol": req["protocol"].as_str().unwrap_or("SWD"),
                "lines": ["SWDIO", "SWCLK", "GND", "VCC"],
                "chip": req["chip"].as_str().unwrap_or("STM32F401"),
                "firmware": req["firmware"].as_str().unwrap_or("")
            }),
            _ => json!({ "addon": "usb", "commands": ["list", "usb_transfer", "swd_flash"] }),
        };

        writeln!(stdout, "{}", response).unwrap();
        stdout.flush().unwrap();
    }
}
