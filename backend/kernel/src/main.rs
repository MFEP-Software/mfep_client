mod kernel;
#[path = "../../mod/log.rs"]
mod log;
mod modules;
#[path = "../../mod/update.rs"]
mod update;

include!(concat!(env!("OUT_DIR"), "/embedded_bundle.rs"));

use kernel::{Kernel, KernelRequest, KernelResponse};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

fn english_io_error(error: &std::io::Error) -> String {
    match error.raw_os_error() {
        Some(10048) => "Address is already in use (OS error 10048)".to_string(),
        Some(10049) => "The network address is invalid (OS error 10049)".to_string(),
        Some(10061) => "Connection refused (OS error 10061)".to_string(),
        Some(code) => format!("I/O error (OS error {})", code),
        None => format!("I/O error: {}", error),
    }
}

struct SystemBootInfo {
    os: String,
    arch: String,
    py_cmd: String,
    pip_cmd: String,
    required_libs: Vec<String>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let is_headless = env::args().any(|a| a == "--headless");
    let (cache_dir, data_dir, config_path) = resolve_storage_paths();

    let boot_info = detect_system_environment();
    let mut boot_logs = Vec::new();
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    boot_logs.push(format!(
        "[{}] BOOT START | OS: {} | ARCH: {} | PY: {} | RUNTIME: single_thread",
        ts, boot_info.os, boot_info.arch, boot_info.py_cmd
    ));

    let libs_ok = verify_and_install_libs(&boot_info, &mut boot_logs);

    let runtime_dir = env::temp_dir().join(format!("mfep_sys_{}", std::process::id()));
    let mod_dir = runtime_dir.join("mod");
    let _ = fs::create_dir_all(&mod_dir);

    for (filename, bytes) in EMBEDDED_MODS {
        let dest = mod_dir.join(filename);
        let _ = fs::write(&dest, bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = fs::metadata(&dest) {
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                let _ = fs::set_permissions(&dest, perms);
            }
        }
        copy_external_modules(&mod_dir);
    }

    let mut kernel = Kernel::new(
        &mod_dir.to_string_lossy(),
        &cache_dir,
        &data_dir,
        &config_path,
        &boot_info.os,
    );
    let mod_results = kernel.boot_and_verify().await;

    let mut all_mods_ok = true;
    for (name, ok, msg) in &mod_results {
        boot_logs.push(format!("MOD INIT [{}]: ok={} | {}", name, ok, msg));
        if !ok {
            all_mods_ok = false;
        }
    }

    let backend_ready = libs_ok && all_mods_ok;
    boot_logs.push(format!("BACKEND_READY = {}", backend_ready));
    write_system_log(&data_dir, &boot_logs);

    let kernel_host = kernel.config["kernel"]["host"]
        .as_str()
        .unwrap_or("127.0.0.1")
        .to_string();
    let kernel_port = kernel.config["kernel"]["port"].as_u64().unwrap_or(19090);
    let bind_addr = format!("{}:{}", kernel_host, kernel_port);

    let shared_kernel = Arc::new(Mutex::new(kernel));

    let k_tcp = Arc::clone(&shared_kernel);
    let tcp_bind_clone = bind_addr.clone();
    let tcp_log_dir = data_dir.clone();
    tokio::spawn(async move {
        match TcpListener::bind(&tcp_bind_clone).await {
            Ok(listener) => {
                let _ = fs::write(
                    Path::new(&tcp_log_dir).join("kernel_tcp.log"),
                    format!("LISTENING {}\n", tcp_bind_clone),
                );
                while let Ok((socket, _)) = listener.accept().await {
                    let k_conn = Arc::clone(&k_tcp);
                    tokio::spawn(async move {
                        let (reader, mut writer) = socket.into_split();
                        let mut lines = BufReader::new(reader).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            if line.trim().is_empty() {
                                continue;
                            }
                            let (resp, _) = dispatch_line(&k_conn, &line).await;
                            let out = format!("{}\n", serde_json::to_string(&resp).unwrap());
                            if writer.write_all(out.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            }
            Err(error) => {
                let message = format!(
                    "BIND FAILED {}: {}\n",
                    tcp_bind_clone,
                    english_io_error(&error),
                );
                let _ = fs::write(
                    Path::new(&tcp_log_dir).join("kernel_tcp.log"),
                    &message,
                );
            }
        }
    });

    if !is_headless {
        if let Some(frontend_code) = EMBEDDED_FRONTEND {
            let frontend_file = runtime_dir.join("client.py");
            let _ = fs::write(&frontend_file, frontend_code);

            let mut py_child = Command::new(&boot_info.py_cmd)
                .arg(&frontend_file)
                .env("KERNEL_TCP_HOST", &kernel_host)
                .env("KERNEL_TCP_PORT", kernel_port.to_string())
                .env("MFEP_CACHE_DIR", &cache_dir)
                .env("MFEP_DATA_DIR", &data_dir)
                .env("MFEP_CONFIG_PATH", &config_path)
                .env("BACKEND_READY", if backend_ready { "1" } else { "0" })
                .env("TARGET_OS", &boot_info.os)
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("Failed to launch Python client");

            shared_kernel.lock().await.ui_pid = Some(py_child.id());
            let _ = py_child.wait();
            let mut k = shared_kernel.lock().await;
            k.module_manager.shutdown_all().await;
        }
    } else {
        let stdin = BufReader::new(io::stdin());
        let mut lines = stdin.lines();
        let mut stdout = io::stdout();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.trim().is_empty() {
                continue;
            }
            let (resp, exit) = dispatch_line(&shared_kernel, &line).await;
            let out = format!("{}\n", serde_json::to_string(&resp).unwrap());
            let _ = stdout.write_all(out.as_bytes()).await;
            let _ = stdout.flush().await;
            if exit {
                break;
            }
        }
    }

    let _ = fs::remove_dir_all(&runtime_dir);
}

fn detect_system_environment() -> SystemBootInfo {
    if cfg!(target_os = "windows") {
        SystemBootInfo {
            os: "windows".to_string(),
            arch: env::consts::ARCH.to_string(),
            py_cmd: "python".to_string(),
            pip_cmd: "pip".to_string(),
            required_libs: vec!["requests".to_string()],
        }
    } else {
        SystemBootInfo {
            os: "linux".to_string(),
            arch: env::consts::ARCH.to_string(),
            py_cmd: "python3".to_string(),
            pip_cmd: "pip3".to_string(),
            required_libs: vec!["requests".to_string()],
        }
    }
}

fn verify_and_install_libs(info: &SystemBootInfo, logs: &mut Vec<String>) -> bool {
    if Command::new(&info.py_cmd).arg("--version").output().is_err() {
        logs.push(format!("ERROR: '{}' not found in PATH", info.py_cmd));
        return false;
    }

    let mut all_ok = true;
    for lib in &info.required_libs {
        let check = Command::new(&info.py_cmd)
            .args(["-c", &format!("import {}", lib)])
            .output();

        match check {
            Ok(out) if out.status.success() => {
                logs.push(format!("LIB CHECK [{}]: already installed", lib));
            }
            _ => {
                logs.push(format!("LIB INSTALL [{}]: installing via {}", lib, info.pip_cmd));
                let install = Command::new(&info.py_cmd)
                    .args(["-m", "pip", "install", lib])
                    .output();

                match install {
                    Ok(res) if res.status.success() => {
                        logs.push(format!("LIB INSTALL [{}]: success", lib));
                    }
                    Ok(res) => {
                        let err = String::from_utf8_lossy(&res.stderr);
                        logs.push(format!("LIB INSTALL [{}]: failed ({})", lib, err.trim()));
                        all_ok = false;
                    }
                    Err(e) => {
                        logs.push(format!("LIB INSTALL [{}]: error ({})", lib, e));
                        all_ok = false;
                    }
                }
            }
        }
    }
    all_ok
}

fn write_system_log(data_dir: &str, entries: &[String]) {
    let log_path = Path::new(data_dir).join("system_boot.log");
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        for line in entries {
            let _ = writeln!(file, "{}", line);
        }
        let _ = writeln!(file, "----------------------------------------");
    }
}

fn copy_external_modules(destination: &Path) {
    let mut search_roots = Vec::new();
    if let Ok(cwd) = env::current_dir() {
        search_roots.push(cwd.join("backend").join("mod"));
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(profile_dir) = exe.parent() {
            if let Some(target_dir) = profile_dir.parent() {
                if let Some(root_dir) = target_dir.parent() {
                    search_roots.push(root_dir.join("backend").join("mod"));
                }
            }
            search_roots.push(profile_dir.join("mods"));
        }
    }

    let mut visited = Vec::new();
    for root in search_roots {
        let Ok(root) = fs::canonicalize(root) else {
            continue;
        };
        if visited.contains(&root) {
            continue;
        }
        visited.push(root.clone());
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let source = entry.path();
            let Some(extension) = source.extension().and_then(|ext| ext.to_str()) else {
                continue;
            };
            if !source.is_file() || !modules::is_supported_source_extension(extension) {
                continue;
            }
            if let Some(file_name) = source.file_name() {
                let _ = fs::copy(&source, destination.join(file_name));
            }
        }
    }
}

fn resolve_storage_paths() -> (String, String, String) {
    let mut search_roots = Vec::new();
    if let Ok(cwd) = env::current_dir() {
        search_roots.push(cwd);
    }
    if let Ok(mut exe) = env::current_exe() {
        exe.pop();
        search_roots.push(exe);
    }

    for mut base in search_roots {
        for _ in 0..5 {
            let backend_candidate = base.join("backend");
            if backend_candidate.exists() && backend_candidate.is_dir() {
                let cache = backend_candidate.join("cache");
                let data = backend_candidate.join("data");
                let cfg = data.join("config.json");
                let _ = fs::create_dir_all(&cache);
                let _ = fs::create_dir_all(&data);
                return (
                    cache.to_string_lossy().to_string(),
                    data.to_string_lossy().to_string(),
                    cfg.to_string_lossy().to_string(),
                );
            }
            if !base.pop() {
                break;
            }
        }
    }

    let fallback_base = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let cache = fallback_base.join("cache");
    let data = fallback_base.join("data");
    let cfg = data.join("config.json");
    let _ = fs::create_dir_all(&cache);
    let _ = fs::create_dir_all(&data);
    (
        cache.to_string_lossy().to_string(),
        data.to_string_lossy().to_string(),
        cfg.to_string_lossy().to_string(),
    )
}

async fn dispatch_line(kernel: &Arc<Mutex<Kernel>>, line: &str) -> (KernelResponse, bool) {
    match serde_json::from_str::<KernelRequest>(line) {
        Ok(req) => {
            let mut k = kernel.lock().await;
            k.handle_request(req).await
        }
        Err(e) => (
            KernelResponse {
                status: "error".into(),
                source: "kernel".into(),
                data: serde_json::json!({ "error": format!("JSON Error: {}", e) }),
                },
            false,
         ),
    }
}
