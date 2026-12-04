use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::timeout;

fn english_io_error(error: &std::io::Error) -> String {
    match error.raw_os_error() {
        Some(193) => "Executable format is not valid for this operating system (OS error 193)".to_string(),
        Some(10048) => "Address is already in use (OS error 10048)".to_string(),
        Some(2) => "File or executable not found (OS error 2)".to_string(),
        Some(5) => "Access denied (OS error 5)".to_string(),
        Some(32) => "The file is being used by another process (OS error 32)".to_string(),
        Some(111) => "Connection refused (OS error 111)".to_string(),
        Some(code) => format!("I/O error (OS error {})", code),
        None => format!("I/O error: {}", error),
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ResourcePolicy {
    pub max_ram_mb: Option<f64>,
    pub max_cpu_percent: Option<f32>,
    pub max_threads: Option<usize>,
    pub max_bandwidth_kbps: Option<u64>,
}

impl Default for ResourcePolicy {
    fn default() -> Self {
        Self {
            max_ram_mb: Some(24.0),
            max_cpu_percent: Some(15.0),
            max_threads: Some(1),
            max_bandwidth_kbps: Some(1024),
        }
    }
}

pub struct ModuleProcess {
    pub name: String,
    pub pid: u32,
    pub path: String,
    pub ext: String,
    pub local_port: Option<u16>,
    pub verified: bool,
    pub policy: ResourcePolicy,
    pub child: Child,
    pub stdin: ChildStdin,
    pub stdout: BufReader<ChildStdout>,
    pub port_task: Option<JoinHandle<()>>,
}

pub struct ModuleManager {
    pub modules: HashMap<String, Arc<Mutex<ModuleProcess>>>,
    pub policies: HashMap<String, ResourcePolicy>,
    pub cache_dir: String,
    pub data_dir: String,
    pub config: Value,
}

impl ModuleManager {
    pub fn new(cache_dir: &str, data_dir: &str, config: Value) -> Self {
        Self {
            modules: HashMap::new(),
            policies: HashMap::new(),
            cache_dir: cache_dir.to_string(),
            data_dir: data_dir.to_string(),
            config,
        }
    }

    pub fn update_config(&mut self, config: Value) {
        self.config = config;
    }

    fn policy_from_config(&self, name: &str) -> ResourcePolicy {
        if let Some(existing) = self.policies.get(name) {
            return existing.clone();
        }
        let mod_cfg = &self.config["modules"][name];
        let def_cfg = &self.config["kernel"]["default_policy"];

        ResourcePolicy {
            max_ram_mb: mod_cfg["max_ram_mb"]
                .as_f64()
                .or_else(|| def_cfg["max_ram_mb"].as_f64())
                .or(Some(24.0)),
            max_cpu_percent: mod_cfg["max_cpu_percent"]
                .as_f64()
                .or_else(|| def_cfg["max_cpu_percent"].as_f64())
                .map(|v| v as f32)
                .or(Some(15.0)),
            max_threads: mod_cfg["max_threads"]
                .as_u64()
                .or_else(|| def_cfg["max_threads"].as_u64())
                .map(|v| v as usize)
                .or(Some(1)),
            max_bandwidth_kbps: mod_cfg["max_bandwidth_kbps"]
                .as_u64()
                .or_else(|| def_cfg["max_bandwidth_kbps"].as_u64()),
        }
    }

    pub async fn boot_and_verify_all(&mut self, dir_path: &str) -> Vec<(String, bool, String)> {
        let mut results = Vec::new();
        let path = Path::new(dir_path);

        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                let file_path = entry.path();
                if file_path.is_file() {
                    if let Some(stem) = file_path.file_stem().and_then(|s| s.to_str()) {
                        let ext = file_path.extension().and_then(|e| e.to_str()).unwrap_or("");
                        if matches!(ext, "pdb" | "d") {
                            continue;
                        }

                        if self.config["modules"][stem]["enabled"].as_bool() == Some(false) {
                            results.push((stem.to_string(), true, "Disabled in config".to_string()));
                            continue;
                        }

                        match self.spawn_module(stem, &file_path, ext).await {
                            Ok(pid) => {
                                let ping = json!({ "cmd": "__health__" });
                                match timeout(Duration::from_secs(3), self.dispatch(stem, &ping)).await {
                                    Ok(Ok(reply)) => {
                                        if let Some(m_arc) = self.modules.get(stem) {
                                            let mut m = m_arc.lock().await;
                                            m.verified = true;
                                        }
                                        results.push((
                                            stem.to_string(),
                                            true,
                                            format!("PID {} verified ({})", pid, reply),
                                        ));
                                    }
                                    Ok(Err(e)) => {
                                        results.push((
                                            stem.to_string(),
                                            false,
                                            format!("Health error: {}", e),
                                        ));
                                    }
                                    Err(_) => {
                                        results.push((
                                            stem.to_string(),
                                            false,
                                            "Health timeout".to_string(),
                                        ));
                                    }
                                }
                            }
                            Err(e) => {
                                results.push((stem.to_string(), false, e));
                            }
                        }
                    }
                }
            }
        }
        results
    }

    pub async fn spawn_module(&mut self, name: &str, path: &Path, ext: &str) -> Result<u32, String> {
        let policy = self.policy_from_config(name);
        self.policies.insert(name.to_string(), policy.clone());

        let mod_cfg = &self.config["modules"][name];
        let bind_ip = mod_cfg["bind_ip"].as_str().unwrap_or("127.0.0.1").to_string();
        let local_port = mod_cfg["local_port"].as_u64().map(|p| p as u16);

        let mut cmd = match ext {
            "py" => {
                let py_bin = if cfg!(windows) { "python" } else { "python3" };
                let mut c = Command::new(py_bin);
                c.arg("-u").arg(path);
                c
            }
            "go" => {
                let mut c = Command::new("go");
                c.arg("run").arg(path);
                c
            }
            "ts" => {
                let mut c = Command::new("bun");
                c.arg("run").arg(path);
                c
            }
            _ => Command::new(path),
        };

        cmd.env("MFEP_CACHE_DIR", &self.cache_dir)
            .env("MFEP_DATA_DIR", &self.data_dir)
            .env("MOD_NAME", name)
            .env("MOD_CONFIG", mod_cfg.to_string());

        if let Some(threads) = policy.max_threads {
            cmd.env("TOKIO_WORKER_THREADS", threads.to_string())
                .env("OMP_NUM_THREADS", threads.to_string())
                .env("RAYON_NUM_THREADS", threads.to_string());
        }
        if let Some(bw) = policy.max_bandwidth_kbps {
            cmd.env("KERNEL_MAX_BW_KBPS", bw.to_string());
        }

        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Spawn error {}: {}", name, english_io_error(&e)))?;

        let pid = child.id().unwrap_or(0);
        let stdin = child.stdin.take().ok_or("No stdin")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("No stdout")?);

        let proc_arc = Arc::new(Mutex::new(ModuleProcess {
            name: name.to_string(),
            pid,
            path: path.to_string_lossy().to_string(),
            ext: ext.to_string(),
            local_port,
            verified: false,
            policy,
            child,
            stdin,
            stdout,
            port_task: None,
        }));

        if let Some(port) = local_port {
            let addr = format!("{}:{}", bind_ip, port);
            let proc_clone = Arc::clone(&proc_arc);
            let handle = tokio::spawn(async move {
                if let Ok(listener) = TcpListener::bind(&addr).await {
                    while let Ok((socket, _)) = listener.accept().await {
                        let p_inner = Arc::clone(&proc_clone);
                        tokio::spawn(async move {
                            let (reader, mut writer) = socket.into_split();
                            let mut lines = BufReader::new(reader).lines();
                            while let Ok(Some(line)) = lines.next_line().await {
                                if line.trim().is_empty() {
                                    continue;
                                }
                                let payload: Value = serde_json::from_str(&line).unwrap_or(json!({}));
                                let reply = Self::dispatch_arc(&p_inner, &payload)
                                    .await
                                    .unwrap_or_else(|e| json!({ "error": e }));
                                let out = format!("{}\n", reply);
                                if writer.write_all(out.as_bytes()).await.is_err() {
                                    break;
                                }
                            }
                        });
                    }
                }
            });
            proc_arc.lock().await.port_task = Some(handle);
        }

        self.modules.insert(name.to_string(), proc_arc);
        Ok(pid)
    }

    pub async fn reboot_module(&mut self, name: &str) -> Result<Value, String> {
        let (path_str, ext_str) = if let Some(old_arc) = self.modules.remove(name) {
            let mut old = old_arc.lock().await;
            if let Some(task) = old.port_task.take() {
                task.abort();
            }
            let _ = old.child.kill().await;
            (old.path.clone(), old.ext.clone())
        } else {
            return Err(format!("Module '{}' not found for reboot", name));
        };

        let new_pid = self
            .spawn_module(name, Path::new(&path_str), &ext_str)
            .await?;
        let ping = json!({ "cmd": "__health__" });
        let health = timeout(Duration::from_secs(3), self.dispatch(name, &ping))
            .await
            .map_err(|_| "Health timeout after reboot".to_string())??;

        if let Some(m_arc) = self.modules.get(name) {
            m_arc.lock().await.verified = true;
        }

        Ok(json!({
            "module": name,
            "status": "rebooted",
            "new_pid": new_pid,
            "health": health
        }))
    }

    pub async fn dispatch(&self, name: &str, payload: &Value) -> Result<Value, String> {
        let proc_arc = self
            .modules
            .get(name)
            .cloned()
            .ok_or_else(|| format!("Addon '{}' not loaded", name))?;

        Self::dispatch_arc(&proc_arc, payload).await
    }

    async fn dispatch_arc(proc_arc: &Arc<Mutex<ModuleProcess>>, payload: &Value) -> Result<Value, String> {
        let mut module = proc_arc.lock().await;
        let req_str = format!("{}\n", payload.to_string());

        if let Some(max_kbps) = module.policy.max_bandwidth_kbps {
            if req_str.len() as u64 > max_kbps * 1024 {
                return Err(format!("Bandwidth limit ({} KB/s) exceeded", max_kbps));
            }
        }

        module
            .stdin
            .write_all(req_str.as_bytes())
            .await
            .map_err(|e| english_io_error(&e))?;
        module.stdin.flush().await.map_err(|e| english_io_error(&e))?;

        let mut line = String::new();
        module
            .stdout
            .read_line(&mut line)
            .await
            .map_err(|e| english_io_error(&e))?;

        serde_json::from_str(&line).map_err(|_| format!("Invalid response: {}", line.trim()))
    }

    pub async fn shutdown_all(&mut self) {
        for (_, m_arc) in self.modules.drain() {
            let mut m = m_arc.lock().await;
            if let Some(task) = m.port_task.take() {
                task.abort();
            }
            let _ = m.child.kill().await;
        }
    }

    pub fn list_active(&self) -> Vec<Value> {
        let mut list = Vec::new();
        for m_arc in self.modules.values() {
            if let Ok(m) = m_arc.try_lock() {
                list.push(json!({
                    "name": m.name,
                    "pid": m.pid,
                    "local_port": m.local_port,
                    "verified": m.verified,
                    "policy": m.policy
                }));
            }
        }
        list
    }
}
