mod kernel;
#[path = "../../mod/cache.rs"]
mod cache;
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

fn io_error(error: &std::io::Error) -> String {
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

    let runtime_dir = env::temp_dir().join(format!("mfep_sys_{}", std::process::id()));
    let mod_dir = runtime_dir.join("mod");
    let _ = fs::create_dir_all(&mod_dir);

    for (filename, bytes) in EMBEDDED_MODS {
        let dest = mod_dir.join(filename);
        if let Some(parent) = dest.parent() {
            if let Err(error) = fs::create_dir_all(parent) {
                boot_logs.push(format!(
                    "MOD COPY ERROR [{}]: {}",
                    filename,
                    io_error(&error)
                ));
                continue;
            }
        }
        if let Err(error) = fs::write(&dest, bytes) {
            boot_logs.push(format!(
                "MOD COPY ERROR [{}]: {}",
                filename,
                io_error(&error)
            ));
            continue;
        }
        #[cfg(unix)]
        {
            if filename.starts_with("bin/") {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = fs::metadata(&dest) {
                    let mut perms = meta.permissions();
                    perms.set_mode(0o755);
                    let _ = fs::set_permissions(&dest, perms);
                }
            }
        }
    }
    if let Err(error) = copy_external_modules(&mod_dir) {
        boot_logs.push(format!("MOD COPY ERROR: {}", error));
    }

    let toolchains_ok =
        match modules::prepare_toolchains(&mod_dir.to_string_lossy(), &data_dir, true).await {
            Ok(entries) => {
                boot_logs.extend(entries);
                true
            }
            Err(error) => {
                boot_logs.push(format!("TOOLCHAIN SETUP ERROR: {}", error));
                false
            }
        };
    let libs_ok = verify_and_install_libs(&boot_info, &data_dir, &mut boot_logs);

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

    let backend_ready = toolchains_ok && libs_ok && all_mods_ok;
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
    let tcp_cache_dir = cache_dir.clone();
    tokio::spawn(async move {
        match TcpListener::bind(&tcp_bind_clone).await {
            Ok(listener) => {
                let _ = fs::write(
                    Path::new(&tcp_log_dir).join("kernel_tcp.log"),
                    format!("LISTENING {}\n", tcp_bind_clone),
                );
                while let Ok((socket, _)) = listener.accept().await {
                    let k_conn = Arc::clone(&k_tcp);
                    let cache_dir = tcp_cache_dir.clone();
                    tokio::spawn(async move {
                        let (reader, mut writer) = socket.into_split();
                        let mut lines = BufReader::new(reader).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            if line.trim().is_empty() {
                                continue;
                            }
                            let (resp, _) = dispatch_line(&k_conn, &line, &cache_dir).await;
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
                    io_error(&error),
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
            let (resp, exit) = dispatch_line(&shared_kernel, &line, &cache_dir).await;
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

fn verify_and_install_libs(info: &SystemBootInfo, data_dir: &str, logs: &mut Vec<String>) -> bool {
    let python_site_packages = Path::new(data_dir)
        .join("lib")
        .join("python")
        .join("site-packages");
    if let Err(error) = fs::create_dir_all(&python_site_packages) {
        logs.push(format!(
            "LIB SETUP ERROR: could not create local Python package directory ({})",
            io_error(&error)
        ));
        return false;
    }

    let current_pythonpath = env::var_os("PYTHONPATH").unwrap_or_default();
    let pythonpath = match env::join_paths(
        std::iter::once(python_site_packages.clone()).chain(env::split_paths(&current_pythonpath)),
    ) {
        Ok(path) => path,
        Err(error) => {
            logs.push(format!(
                "LIB SETUP ERROR: invalid Python package path ({})",
                error
            ));
            return false;
        }
    };
    env::set_var("PYTHONPATH", pythonpath);

    if !Command::new(&info.py_cmd)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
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
                logs.push(format!(
                    "LIB INSTALL [{}]: installing locally via {}",
                    lib, info.pip_cmd
                ));
                let install = Command::new(&info.py_cmd)
                    .args([
                        "-m",
                        "pip",
                        "install",
                        "--disable-pip-version-check",
                        "--target",
                    ])
                    .arg(&python_site_packages)
                    .arg(lib)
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

fn copy_module_directory(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::create_dir_all(destination)?;
    let mut entries = fs::read_dir(source)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if matches!(entry.file_name().to_str(), Some(".git" | "target")) {
                continue;
            }
            copy_module_directory(&source_path, &destination_path)?;
        } else if file_type.is_file() {
            fs::copy(source_path, destination_path)?;
        }
    }
    Ok(())
}

fn copy_external_modules(destination: &Path) -> Result<(), String> {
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
        let entries = fs::read_dir(&root)
            .map_err(|error| {
                format!(
                    "Could not read module directory: {}",
                    io_error(&error)
                )
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                format!("Could not read module entry: {}", io_error(&error))
            })?;
        for entry in entries {
            let source = entry.path();
            if source.is_file() {
                let Some(extension) = source.extension().and_then(|ext| ext.to_str()) else {
                    continue;
                };
                if extension.eq_ignore_ascii_case("rs")
                    && source
                        .file_stem()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| {
                            matches!(
                                name,
                                "wifi"
                                    | "usb"
                                    | "serial"
                                    | "files"
                                    | "connector"
                                    | "net_diag"
                                    | "cache"
                                    | "log"
                                    | "update"
                            )
                        })
                {
                    continue;
                }
                if !modules::is_supported_source_extension(extension) {
                    continue;
                }
                if let Some(file_name) = source.file_name() {
                    fs::copy(&source, destination.join(file_name)).map_err(|error| {
                        format!(
                            "Could not copy module {}: {}",
                            source.display(),
                            io_error(&error)
                        )
                    })?;
                }
            } else if source.is_dir()
                && source.file_name().and_then(|name| name.to_str()) != Some("bin")
                && source.join("src").is_dir()
            {
                let module_name = source.file_name().ok_or("Invalid module directory")?;
                let module_destination = destination.join(module_name);
                if module_destination.exists() {
                    fs::remove_dir_all(&module_destination).map_err(|error| {
                        format!(
                            "Could not replace module directory {}: {}",
                            module_destination.display(),
                            io_error(&error)
                        )
                    })?;
                }
                copy_module_directory(&source, &module_destination).map_err(|error| {
                    format!(
                        "Could not copy module directory {}: {}",
                        source.display(),
                        io_error(&error)
                    )
                })?;
            }
        }
    }
    Ok(())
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

async fn dispatch_line(
    kernel: &Arc<Mutex<Kernel>>,
    line: &str,
    cache_dir: &str,
) -> (KernelResponse, bool) {
    match serde_json::from_str::<KernelRequest>(line) {
        Ok(req) if req.action == "cache" => {
            let result = crate::cache::handle(Path::new(cache_dir), &req.payload);
            match result {
                Ok(data) => (
                    KernelResponse {
                        status: "ok".into(),
                        source: "addon:cache".into(),
                        data,
                    },
                    false,
                ),
                Err(error) => (
                    KernelResponse {
                        status: "error".into(),
                        source: "addon:cache".into(),
                        data: serde_json::json!({ "error": error }),
                    },
                    false,
                ),
            }
        }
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

#[cfg(test)]
mod tests {
    use super::{copy_module_directory, dispatch_line};
    use crate::kernel::Kernel;
    use serde_json::json;
    use std::fs;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::sync::Mutex;
    use tokio::time::{timeout, Duration};

    #[test]
    fn copies_nested_module_sources_and_data() {
        let root = std::env::temp_dir().join(format!("mfep-module-copy-{}", std::process::id()));
        let source = root.join("source");
        let destination = root.join("destination");
        fs::create_dir_all(source.join("src")).unwrap();
        fs::create_dir_all(source.join("data")).unwrap();
        fs::write(source.join("src").join("usb.go"), "package main").unwrap();
        fs::write(source.join("data").join("0x0.json"), "{}").unwrap();

        copy_module_directory(&source, &destination).unwrap();

        assert_eq!(
            fs::read_to_string(destination.join("src").join("usb.go")).unwrap(),
            "package main"
        );
        assert_eq!(
            fs::read_to_string(destination.join("data").join("0x0.json")).unwrap(),
            "{}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn cache_action_can_be_called_while_a_module_request_holds_the_kernel_lock() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "mfep-cache-dispatch-test-{}-{nonce}",
            std::process::id()
        ));
        let cache_dir = root.join("cache");
        fs::create_dir_all(cache_dir.join("nested")).unwrap();
        fs::write(cache_dir.join("nested").join("item.tmp"), b"cache").unwrap();

        let kernel = Kernel::new(
            "",
            cache_dir.to_str().unwrap(),
            root.to_str().unwrap(),
            root.join("config.json").to_str().unwrap(),
            "test",
        );
        let kernel = Arc::new(Mutex::new(kernel));
        let guard = kernel.lock().await;
        let request = json!({"action":"cache","payload":{"cmd":"clear"}}).to_string();
        let response = timeout(
            Duration::from_secs(2),
            dispatch_line(&kernel, &request, cache_dir.to_str().unwrap()),
        )
        .await
        .expect("cache action waited on the kernel lock");
        drop(guard);

        let (response, exit) = response;
        assert!(!exit);
        assert_eq!(response.status, "ok");
        assert_eq!(response.data["entries_removed"], 1);
        assert_eq!(fs::read_dir(&cache_dir).unwrap().count(), 0);

        fs::remove_dir_all(root).unwrap();
    }
}
