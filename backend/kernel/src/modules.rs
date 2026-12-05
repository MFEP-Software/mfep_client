use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::timeout;

fn io_error(error: &std::io::Error) -> String {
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

pub fn is_supported_source_extension(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "py" | "js"
            | "mjs"
            | "cjs"
            | "java"
            | "go"
            | "c"
            | "cc"
            | "cpp"
            | "cxx"
            | "cs"
            | "rb"
            | "lua"
            | "hs"
            | "rs"
    )
}

pub fn find_directory_module_entry(module_dir: &Path) -> Result<Option<PathBuf>, String> {
    let src_dir = module_dir.join("src");
    if !src_dir.is_dir() {
        return Ok(None);
    }

    let mut source_files = fs::read_dir(&src_dir)
        .map_err(|error| io_error(&error))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(is_supported_source_extension)
        })
        .collect::<Vec<_>>();
    source_files.sort();
    if source_files.is_empty() {
        return Err(format!(
            "Module directory '{}' has no supported source file directly inside src",
            module_dir.display()
        ));
    }

    let module_name = module_dir
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("Invalid module directory name: {}", module_dir.display()))?;
    let matching_entries = source_files
        .iter()
        .filter(|path| {
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| {
                    stem.eq_ignore_ascii_case(module_name) || stem.eq_ignore_ascii_case("main")
                })
        })
        .cloned()
        .collect::<Vec<_>>();

    match matching_entries.as_slice() {
        [entry] => Ok(Some(entry.clone())),
        [] if source_files.len() == 1 => Ok(source_files.pop()),
        [] => Err(format!(
            "Module directory '{}' has multiple source files in src; name the entry file '{}' or 'main'",
            module_dir.display(),
            module_name
        )),
        _ => Err(format!(
            "Module directory '{}' has multiple possible entry files in src",
            module_dir.display()
        )),
    }
}

fn collect_files_recursively(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut pending = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if matches!(entry.file_name().to_str(), Some(".git" | "target")) {
                    continue;
                }
                pending.push(entry.path());
            } else if file_type.is_file() {
                files.push(entry.path());
            }
        }
    }
    files.sort();
    Ok(files)
}

fn module_root_for_source(source_path: &Path) -> PathBuf {
    for ancestor in source_path.ancestors().skip(1) {
        if ancestor.file_name().and_then(|name| name.to_str()) == Some("src") {
            if let Some(module_root) = ancestor.parent() {
                return module_root.to_path_buf();
            }
        }
    }
    source_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

fn source_is_in_module_src(source_path: &Path) -> bool {
    source_path
        .ancestors()
        .skip(1)
        .any(|ancestor| ancestor.file_name().and_then(|name| name.to_str()) == Some("src"))
}

fn build_fingerprint(
    name: &str,
    language: &str,
    module_root: &Path,
    inputs: &[PathBuf],
) -> Result<String, String> {
    let mut inputs = inputs.to_vec();
    inputs.sort();
    inputs.dedup();

    let mut hasher = Sha256::new();
    for field in [name.as_bytes(), language.as_bytes()] {
        hasher.update((field.len() as u64).to_le_bytes());
        hasher.update(field);
    }
    for path in inputs {
        let contents = fs::read(&path).map_err(|error| {
            format!(
                "Could not read module build input '{}': {}",
                path.display(),
                io_error(&error)
            )
        })?;
        let relative_path = path.strip_prefix(module_root).unwrap_or(&path);
        let relative_path = relative_path.to_string_lossy();
        hasher.update((relative_path.len() as u64).to_le_bytes());
        hasher.update(relative_path.as_bytes());
        hasher.update((contents.len() as u64).to_le_bytes());
        hasher.update(contents);
    }

    Ok(format!("{:x}", hasher.finalize()))
}

fn build_stamp_path(executable: &Path) -> PathBuf {
    let mut path = executable.as_os_str().to_os_string();
    path.push(".mfep-fingerprint");
    PathBuf::from(path)
}

fn is_cached_build(executable: &Path, fingerprint: &str) -> bool {
    executable.is_file()
        && fs::read_to_string(build_stamp_path(executable))
            .is_ok_and(|cached| cached == fingerprint)
}

fn save_build_fingerprint(executable: &Path, fingerprint: &str) -> Result<(), String> {
    fs::write(build_stamp_path(executable), fingerprint)
        .map_err(|error| format!("Could not write module build cache: {}", io_error(&error)))
}

fn source_files_in(directory: &Path, extension: &str) -> Result<Vec<PathBuf>, String> {
    let mut sources = collect_files_recursively(directory)
        .map_err(|error| format!("Could not list module sources: {}", io_error(&error)))?
        .into_iter()
        .filter(|path| {
            path.extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case(extension))
        })
        .collect::<Vec<_>>();
    sources.sort();
    Ok(sources)
}

fn is_launchable_module_file(_path: &Path, extension: &str) -> bool {
    if is_supported_source_extension(extension) {
        return true;
    }
    if cfg!(windows) && extension.eq_ignore_ascii_case("exe") {
        return true;
    }
    if matches!(extension.to_ascii_lowercase().as_str(), "pyd" | "jar") {
        return true;
    }
    #[cfg(unix)]
    if extension.is_empty() {
        use std::os::unix::fs::PermissionsExt;
        return fs::metadata(_path)
            .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false);
    }
    false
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
            let entries = entries.flatten().collect::<Vec<_>>();
            let directory_module_names = entries
                .iter()
                .filter_map(|entry| {
                    let module_path = entry.path();
                    (module_path.is_dir()
                        && module_path.file_name().and_then(|name| name.to_str()) != Some("bin")
                        && module_path.join("src").is_dir())
                    .then(|| {
                        module_path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or_default()
                            .to_string()
                    })
                })
                .collect::<HashSet<_>>();
            let mut module_sources = Vec::new();
            for entry in entries {
                let module_path = entry.path();
                if module_path.is_file() {
                    let Some(stem) = module_path.file_stem().and_then(|stem| stem.to_str()) else {
                        continue;
                    };
                    let ext = module_path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .unwrap_or_default()
                        .to_string();
                    if !is_launchable_module_file(&module_path, &ext) {
                        continue;
                    }
                    if directory_module_names.contains(stem) {
                        continue;
                    }
                    module_sources.push((stem.to_string(), module_path, ext));
                } else if module_path.is_dir()
                    && module_path.file_name().and_then(|name| name.to_str()) != Some("bin")
                {
                    let module_name = module_path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or_default()
                        .to_string();
                    match find_directory_module_entry(&module_path) {
                        Ok(Some(source_path)) => {
                            let ext = source_path
                                .extension()
                                .and_then(|ext| ext.to_str())
                                .unwrap_or_default()
                                .to_string();
                            module_sources.push((module_name, source_path, ext));
                        }
                        Ok(None) => {}
                        Err(error) => results.push((module_name, false, error)),
                    }
                }
            }
            let occupied_names = module_sources
                .iter()
                .map(|(name, _, _)| name.clone())
                .chain(directory_module_names.iter().cloned())
                .collect::<HashSet<_>>();
            if let Ok(binary_entries) = fs::read_dir(path.join("bin")) {
                for entry in binary_entries.flatten() {
                    let binary_path = entry.path();
                    if !binary_path.is_file() {
                        continue;
                    }
                    let Some(name) = binary_path.file_stem().and_then(|stem| stem.to_str()) else {
                        continue;
                    };
                    let ext = binary_path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .unwrap_or_default()
                        .to_string();
                    if !occupied_names.contains(name) && is_launchable_module_file(&binary_path, &ext)
                    {
                        module_sources.push((name.to_string(), binary_path, ext));
                    }
                }
            }
            module_sources
                .sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
            let mut loaded_names = HashSet::new();

            for (name, file_path, ext) in module_sources {
                if matches!(ext.as_str(), "pdb" | "d") {
                    continue;
                }
                if matches!(name.as_str(), "cache" | "log" | "update") {
                    results.push((
                        name,
                        false,
                        "Module name is reserved for a built-in module".to_string(),
                    ));
                    continue;
                }

                if !loaded_names.insert(name.clone()) {
                    results.push((
                        name,
                        false,
                        "Duplicate module name; use a unique source filename or module directory"
                            .to_string(),
                    ));
                    continue;
                }

                if self.modules.contains_key(&name) {
                    results.push((name, true, "Already loaded".to_string()));
                    continue;
                }

                if self.config["modules"][&name]["enabled"].as_bool() == Some(false) {
                    results.push((name, true, "Disabled in config".to_string()));
                    continue;
                }

                match self.spawn_module(&name, &file_path, &ext).await {
                    Ok(pid) => {
                        let ping = json!({ "cmd": "__health__" });
                        match timeout(Duration::from_secs(3), self.dispatch(&name, &ping)).await {
                            Ok(Ok(reply)) => {
                                if let Some(m_arc) = self.modules.get(&name) {
                                    let mut m = m_arc.lock().await;
                                    m.verified = true;
                                }
                                results.push((
                                    name,
                                    true,
                                    format!("PID {} verified ({})", pid, reply),
                                ));
                            }
                            Ok(Err(e)) => {
                                results.push((name, false, format!("Health error: {}", e)));
                            }
                            Err(_) => {
                                results.push((name, false, "Health timeout".to_string()));
                            }
                        }
                    }
                    Err(e) => {
                        results.push((name, false, e));
                    }
                }
            }
        }
        results
    }

    pub async fn spawn_module(&mut self, name: &str, path: &Path, ext: &str) -> Result<u32, String> {
        let policy = self.policy_from_config(name);
        self.policies.insert(name.to_string(), policy.clone());

        let source_path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let module_root = module_root_for_source(&source_path);
        let directory_module = source_is_in_module_src(&source_path);
        let mod_cfg = &self.config["modules"][name];
        let bind_ip = mod_cfg["bind_ip"].as_str().unwrap_or("127.0.0.1").to_string();
        let kernel_cfg = &self.config["kernel"];
        let kernel_host = kernel_cfg["host"].as_str().unwrap_or("127.0.0.1");
        let kernel_port = kernel_cfg["port"].as_u64().unwrap_or(19090);
        let local_port = mod_cfg["local_port"].as_u64().map(|p| p as u16);

        let normalized_ext = ext.to_ascii_lowercase();
        let mut cmd = match normalized_ext.as_str() {
            "py" => {
                let py_bin = if cfg!(windows) { "python" } else { "python3" };
                let mut c = Command::new(py_bin);
                c.arg("-u").arg(&source_path);
                c
            }
            "js" | "mjs" | "cjs" => {
                let mut c = Command::new("node");
                c.arg(&source_path);
                c
            }
            "java" => self.build_java_module(name, &source_path).await?,
            "go" => self.build_go_module(name, &source_path).await?,
            "rs" => self.build_rust_module(name, &source_path).await?,
            "c" | "cc" | "cpp" | "cxx" => {
                self.build_native_module(name, &source_path, normalized_ext.as_str())
                    .await?
            }
            "cs" => self.build_csharp_module(name, &source_path).await?,
            "rb" => {
                let mut c = Command::new("ruby");
                c.arg(&source_path);
                c
            }
            "lua" => {
                let mut c = Command::new("lua");
                c.arg(&source_path);
                c
            }
            "hs" => self.build_haskell_module(name, &source_path).await?,
            _ => Command::new(&source_path),
        };

        cmd.env("MFEP_CACHE_DIR", &self.cache_dir)
            .env("MFEP_DATA_DIR", &self.data_dir)
            .env("MOD_NAME", name)
            .env("MOD_CONFIG", mod_cfg.to_string())
            .env("KERNEL_TCP_HOST", kernel_host)
            .env("KERNEL_TCP_PORT", kernel_port.to_string());

        if directory_module {
            cmd.env("MOD_SRC_DIR", module_root.join("src"))
                .current_dir(&module_root);
        }

        if normalized_ext == "lua" && directory_module {
            let src_dir = module_root.join("src");
            let lua_path = format!(
                "{};{};;",
                src_dir.join("?.lua").display(),
                src_dir.join("?").join("init.lua").display()
            );
            cmd.env("LUA_PATH", lua_path);
        }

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
            .map_err(|e| format!("Spawn error {}: {}", name, io_error(&e)))?;

        let pid = child.id().unwrap_or(0);
        let stdin = child.stdin.take().ok_or("No stdin")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("No stdout")?);

        let proc_arc = Arc::new(Mutex::new(ModuleProcess {
            name: name.to_string(),
            pid,
            path: source_path.to_string_lossy().to_string(),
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

    async fn build_go_module(&self, name: &str, source_path: &Path) -> Result<Command, String> {
        let module_root = module_root_for_source(source_path);
        let directory_module = source_is_in_module_src(source_path);
        let source_dir = if directory_module {
            source_path
                .parent()
                .ok_or("Go module has no src directory")?
        } else {
            module_root.as_path()
        };
        let mut sources = source_files_in(source_dir, "go")?
            .into_iter()
            .filter(|path| {
                path.parent() == Some(source_dir)
                    && !path
                        .file_name()
                        .and_then(|file_name| file_name.to_str())
                        .is_some_and(|file_name| file_name.ends_with("_test.go"))
            })
            .collect::<Vec<_>>();
        sources.sort();
        if sources.is_empty() {
            return Err(format!("Go module '{}' has no Go source files", name));
        }

        let mut inputs = sources.clone();
        for manifest in ["go.mod", "go.sum"] {
            let path = module_root.join(manifest);
            if path.is_file() {
                inputs.push(path);
            }
        }
        let fingerprint = build_fingerprint(name, "go", &module_root, &inputs)?;
        let build_dir = Path::new(&self.data_dir).join("mod_build").join(name);
        fs::create_dir_all(&build_dir).map_err(|error| io_error(&error))?;
        let executable = build_dir.join(if cfg!(windows) {
            format!("{}.exe", name)
        } else {
            name.to_string()
        });

        if !is_cached_build(&executable, &fingerprint) {
            let mut build = Command::new("go");
            build
                .arg("build")
                .arg("-o")
                .arg(&executable)
                .current_dir(&module_root);
            if directory_module && module_root.join("go.mod").is_file() {
                build.arg("./src");
            } else {
                build.args(&sources);
            }
            let output = build
                .output()
                .await
                .map_err(|error| format!("Could not start the Go compiler: {}", error))?;
            if !output.status.success() {
                return Err(format!(
                    "Go compilation failed: {}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            save_build_fingerprint(&executable, &fingerprint)?;
        }

        Ok(Command::new(executable))
    }

    async fn build_haskell_module(
        &self,
        name: &str,
        source_path: &Path,
    ) -> Result<Command, String> {
        let module_root = module_root_for_source(source_path);
        let source_dir = if source_is_in_module_src(source_path) {
            module_root.join("src")
        } else {
            source_path
                .parent()
                .ok_or("Haskell module source has no parent directory")?
                .to_path_buf()
        };
        let sources = source_files_in(&source_dir, "hs")?;
        if sources.is_empty() {
            return Err(format!("Haskell module '{}' has no .hs source files", name));
        }
        let fingerprint = build_fingerprint(name, "haskell", &module_root, &sources)?;
        let build_dir = Path::new(&self.data_dir).join("mod_build").join(name);
        fs::create_dir_all(&build_dir).map_err(|error| io_error(&error))?;
        let executable = build_dir.join(if cfg!(windows) {
            format!("{}.exe", name)
        } else {
            name.to_string()
        });

        if !is_cached_build(&executable, &fingerprint) {
            let object_dir = build_dir.join("ghc");
            fs::create_dir_all(&object_dir).map_err(|error| io_error(&error))?;
            let output = Command::new("ghc")
                .arg(format!("-i{}", source_dir.display()))
                .arg("-outputdir")
                .arg(&object_dir)
                .arg("-o")
                .arg(&executable)
                .arg(source_path)
                .output()
                .await
                .map_err(|error| {
                    format!("Could not start the Haskell compiler (ghc): {}", error)
                })?;
            if !output.status.success() {
                return Err(format!(
                    "Haskell compilation failed: {}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            save_build_fingerprint(&executable, &fingerprint)?;
        }

        Ok(Command::new(executable))
    }

    async fn build_rust_module(&self, name: &str, source_path: &Path) -> Result<Command, String> {
        let module_root = module_root_for_source(source_path);
        let build_dir = Path::new(&self.data_dir).join("mod_build").join(name);
        fs::create_dir_all(&build_dir).map_err(|error| io_error(&error))?;
        let manifest_path = module_root.join("Cargo.toml");

        if manifest_path.is_file() {
            let metadata = Command::new("cargo")
                .args(["metadata", "--format-version", "1", "--no-deps"])
                .arg("--manifest-path")
                .arg(&manifest_path)
                .current_dir(&module_root)
                .output()
                .await
                .map_err(|error| format!("Could not start Cargo for Rust module: {}", error))?;
            if !metadata.status.success() {
                return Err(format!(
                    "Could not read Rust module Cargo metadata: {}{}",
                    String::from_utf8_lossy(&metadata.stdout),
                    String::from_utf8_lossy(&metadata.stderr)
                ));
            }
            let metadata: Value = serde_json::from_slice(&metadata.stdout)
                .map_err(|error| format!("Cargo returned invalid metadata: {}", error))?;
            let canonical_manifest =
                fs::canonicalize(&manifest_path).unwrap_or_else(|_| manifest_path.clone());
            let package = metadata["packages"]
                .as_array()
                .and_then(|packages| {
                    packages.iter().find(|package| {
                        package["manifest_path"]
                            .as_str()
                            .map(Path::new)
                            .and_then(|path| fs::canonicalize(path).ok())
                            .as_ref()
                            == Some(&canonical_manifest)
                    })
                })
                .ok_or("Cargo metadata did not include the Rust module package")?;
            let binaries = package["targets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|target| {
                    target["kind"]
                        .as_array()
                        .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"))
                })
                .collect::<Vec<_>>();
            let target = binaries
                .iter()
                .find(|target| {
                    target["name"].as_str() == Some(name)
                        || target["name"].as_str() == Some("main")
                })
                .or_else(|| (binaries.len() == 1).then(|| &binaries[0]))
                .ok_or_else(|| {
                    format!(
                        "Rust module '{}' must define a binary target named '{}' or have exactly one binary target",
                        name, name
                    )
                })?;
            let target_name = target["name"]
                .as_str()
                .ok_or("Rust binary target has no name")?;
            let target_dir = build_dir.join("cargo-target");
            let executable = target_dir.join("release").join(if cfg!(windows) {
                format!("{}.exe", target_name)
            } else {
                target_name.to_string()
            });
            let inputs =
                collect_files_recursively(&module_root).map_err(|error| io_error(&error))?;
            let fingerprint = build_fingerprint(name, "rust-cargo", &module_root, &inputs)?;

            if !is_cached_build(&executable, &fingerprint) {
                let output = Command::new("cargo")
                    .arg("build")
                    .arg("--release")
                    .arg("--manifest-path")
                    .arg(&manifest_path)
                    .arg("--target-dir")
                    .arg(&target_dir)
                    .arg("--bin")
                    .arg(target_name)
                    .current_dir(&module_root)
                    .output()
                    .await
                    .map_err(|error| format!("Could not start Cargo build: {}", error))?;
                if !output.status.success() {
                    return Err(format!(
                        "Rust module compilation failed: {}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    ));
                }
                save_build_fingerprint(&executable, &fingerprint)?;
            }
            return Ok(Command::new(executable));
        }

        let inputs = collect_files_recursively(&module_root).map_err(|error| io_error(&error))?;
        let fingerprint = build_fingerprint(name, "rustc", &module_root, &inputs)?;
        let executable = build_dir.join(if cfg!(windows) {
            format!("{}.exe", name)
        } else {
            name.to_string()
        });

        if !is_cached_build(&executable, &fingerprint) {
            let output = Command::new("rustc")
                .arg("--edition=2021")
                .arg(source_path)
                .arg("-o")
                .arg(&executable)
                .current_dir(&module_root)
                .output()
                .await
                .map_err(|error| format!("Could not start rustc for module: {}", error))?;
            if !output.status.success() {
                return Err(format!(
                    "Rust module compilation failed: {}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            save_build_fingerprint(&executable, &fingerprint)?;
        }

        Ok(Command::new(executable))
    }

    async fn build_native_module(
        &self,
        name: &str,
        source_path: &Path,
        ext: &str,
    ) -> Result<Command, String> {
        let module_root = module_root_for_source(source_path);
        let build_dir = Path::new(&self.data_dir).join("mod_build").join(name);
        fs::create_dir_all(&build_dir).map_err(|error| io_error(&error))?;
        let executable = build_dir.join(if cfg!(windows) {
            format!("{}.exe", name)
        } else {
            name.to_string()
        });
        let compiler = if matches!(ext, "cpp" | "cc" | "cxx") {
            "g++"
        } else {
            "gcc"
        };
        let source_dir = source_path
            .parent()
            .ok_or("Module source has no parent directory")?;
        let mut sources = if source_is_in_module_src(source_path) {
            fs::read_dir(source_dir)
                .map_err(|error| io_error(&error))?
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|candidate| {
                    if !candidate.is_file() {
                        return false;
                    }
                    let Some(candidate_ext) = candidate.extension().and_then(|ext| ext.to_str())
                    else {
                        return false;
                    };
                    if matches!(ext, "cpp" | "cc" | "cxx") {
                        matches!(
                            candidate_ext.to_ascii_lowercase().as_str(),
                            "cpp" | "cc" | "cxx"
                        )
                    } else {
                        candidate_ext.eq_ignore_ascii_case("c")
                    }
                })
                .collect::<Vec<_>>()
        } else {
            vec![source_path.to_path_buf()]
        };
        sources.sort();
        let mut inputs = if source_is_in_module_src(source_path) {
            collect_files_recursively(&module_root)
                .map_err(|error| io_error(&error))?
                .into_iter()
                .filter(|path| {
                    path.extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| {
                            matches!(
                                ext.to_ascii_lowercase().as_str(),
                                "c" | "cc" | "cpp" | "cxx" | "h" | "hpp" | "inc"
                            )
                        })
                })
                .collect::<Vec<_>>()
        } else {
            vec![source_path.to_path_buf()]
        };
        inputs.extend(sources.iter().cloned());
        let fingerprint = build_fingerprint(name, ext, &module_root, &inputs)?;

        if is_cached_build(&executable, &fingerprint) {
            return Ok(Command::new(executable));
        }

        let mut build = Command::new(compiler);
        build
            .args(&sources)
            .arg("-I")
            .arg(source_dir)
            .arg("-I")
            .arg(&module_root)
            .arg("-o")
            .arg(&executable);
        let output = build
            .output()
            .await
            .map_err(|error| format!("Could not start {} compiler: {}", compiler, error))?;
        if !output.status.success() {
            return Err(format!(
                "{} compilation failed: {}{}",
                compiler,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        save_build_fingerprint(&executable, &fingerprint)?;
        Ok(Command::new(executable))
    }

    async fn build_java_module(&self, name: &str, source_path: &Path) -> Result<Command, String> {
        let module_root = module_root_for_source(source_path);
        let source_dir = if source_is_in_module_src(source_path) {
            module_root.join("src")
        } else {
            source_path
                .parent()
                .ok_or("Java module source has no parent directory")?
                .to_path_buf()
        };
        let output_dir = Path::new(&self.data_dir)
            .join("mod_build")
            .join(name)
            .join("java");
        let mut sources = source_files_in(&source_dir, "java")?;
        if !source_is_in_module_src(source_path) {
            sources.retain(|source| source == source_path);
        }
        if sources.is_empty() {
            return Err(format!("Java module '{}' has no .java source files", name));
        }

        let source = fs::read_to_string(source_path)
            .map_err(|error| format!("Could not read Java entry file: {}", error))?;
        let fingerprint = build_fingerprint(name, "java", &module_root, &sources)?;
        let class_name = source
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                if line.starts_with("//") || line.starts_with('*') {
                    return None;
                }
                ["class ", "record ", "enum "]
                    .iter()
                    .find_map(|keyword| line.split_once(keyword).map(|(_, rest)| rest))
                    .and_then(|rest| {
                        rest.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
                            .find(|token| !token.is_empty())
                    })
                    .map(str::to_string)
            })
            .next()
            .or_else(|| {
                source_path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .map(str::to_string)
            })
            .ok_or("Could not determine Java module class name")?;
        let package = source.lines().find_map(|line| {
            line.trim()
                .strip_prefix("package ")
                .and_then(|value| value.split(';').next())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        });
        let qualified_class = package
            .filter(|package| !package.is_empty())
            .map(|package| format!("{}.{}", package, class_name))
            .unwrap_or(class_name);
        let separator = std::path::MAIN_SEPARATOR.to_string();
        let class_file = output_dir.join(format!(
            "{}.class",
            qualified_class.replace('.', &separator)
        ));

        if !is_cached_build(&class_file, &fingerprint) {
            if output_dir.exists() {
                fs::remove_dir_all(&output_dir).map_err(|error| io_error(&error))?;
            }
            fs::create_dir_all(&output_dir).map_err(|error| io_error(&error))?;
            let output = Command::new("javac")
                .arg("-d")
                .arg(&output_dir)
                .arg("-sourcepath")
                .arg(&source_dir)
                .args(&sources)
                .output()
                .await
                .map_err(|error| format!("Could not start the Java compiler: {}", error))?;
            if !output.status.success() {
                return Err(format!(
                    "Java compilation failed: {}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            save_build_fingerprint(&class_file, &fingerprint)?;
        }

        let mut command = Command::new("java");
        command.arg("-cp").arg(output_dir).arg(qualified_class);
        Ok(command)
    }

    async fn build_csharp_module(&self, name: &str, source_path: &Path) -> Result<Command, String> {
        let project_dir = Path::new(&self.data_dir).join("mod_build").join(name);
        let output_dir = project_dir.join("output");
        let project_name = format!("{}.csproj", name);
        let project_path = project_dir.join(&project_name);
        let copied_sources = project_dir.join("src");
        let source_root = if source_is_in_module_src(source_path) {
            source_path
                .ancestors()
                .find(|ancestor| ancestor.file_name().and_then(|name| name.to_str()) == Some("src"))
                .ok_or("C# module source is not under src")?
                .to_path_buf()
        } else {
            source_path
                .parent()
                .ok_or("C# module source has no parent directory")?
                .to_path_buf()
        };
        let sources = if source_is_in_module_src(source_path) {
            collect_files_recursively(&source_root)
                .map_err(|error| io_error(&error))?
                .into_iter()
                .filter(|path| {
                    path.extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("cs"))
                })
                .collect::<Vec<_>>()
        } else {
            vec![source_path.to_path_buf()]
        };
        if sources.is_empty() {
            return Err(format!("C# module '{}' has no .cs source files", name));
        }
        let module_root = module_root_for_source(source_path);
        let fingerprint = build_fingerprint(name, "csharp", &module_root, &sources)?;
        let assembly = output_dir.join(format!("{}.dll", name));

        if !is_cached_build(&assembly, &fingerprint) {
            fs::create_dir_all(&project_dir).map_err(|error| io_error(&error))?;
            fs::create_dir_all(&output_dir).map_err(|error| io_error(&error))?;
            if copied_sources.exists() {
                fs::remove_dir_all(&copied_sources).map_err(|error| io_error(&error))?;
            }
            fs::create_dir_all(&copied_sources).map_err(|error| io_error(&error))?;
            for source in &sources {
                let relative = source
                    .strip_prefix(&source_root)
                    .unwrap_or_else(|_| Path::new("Program.cs"));
                let destination = copied_sources.join(relative);
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent).map_err(|error| io_error(&error))?;
                }
                fs::copy(source, destination).map_err(|error| io_error(&error))?;
            }
            let project = format!(
                "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net8.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable><EnableDefaultCompileItems>false</EnableDefaultCompileItems><AssemblyName>{}</AssemblyName></PropertyGroup><ItemGroup><Compile Include=\"src/**/*.cs\" /></ItemGroup></Project>",
                name
            );
            fs::write(&project_path, project).map_err(|error| io_error(&error))?;

            let output = Command::new("dotnet")
                .arg("build")
                .arg(&project_path)
                .arg("--configuration")
                .arg("Release")
                .arg("--output")
                .arg(&output_dir)
                .output()
                .await
                .map_err(|error| format!("Could not start the .NET SDK: {}", error))?;
            if !output.status.success() {
                return Err(format!(
                    "C# compilation failed: {}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            save_build_fingerprint(&assembly, &fingerprint)?;
        }

        let mut command = Command::new("dotnet");
        command.arg(assembly);
        Ok(command)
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
            .map_err(|e| io_error(&e))?;
        module.stdin.flush().await.map_err(|e| io_error(&e))?;

        let mut line = String::new();
        module
            .stdout
            .read_line(&mut line)
            .await
            .map_err(|e| io_error(&e))?;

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

#[cfg(test)]
mod tests {
    use super::{
        build_fingerprint, find_directory_module_entry, is_supported_source_extension,
        ModuleManager,
    };
    use serde_json::json;
    use std::fs;
    use std::process::Command;

    fn compiler_available(compiler: &str, version_arg: &str) -> bool {
        Command::new(compiler)
            .arg(version_arg)
            .output()
            .is_ok_and(|output| output.status.success())
    }

    fn assert_build_was_reused(executable: &std::path::Path, first_time: std::time::SystemTime) {
        assert_eq!(
            fs::metadata(executable).unwrap().modified().unwrap(),
            first_time,
            "unchanged module inputs should reuse the compiled artifact"
        );
    }

    #[test]
    fn recognizes_all_requested_plugin_languages() {
        for extension in [
            "py", "js", "mjs", "cjs", "java", "go", "c", "cc", "cpp", "cxx", "cs", "rb", "lua",
            "hs", "rs",
        ] {
            assert!(is_supported_source_extension(extension), "{extension}");
        }
        assert!(!is_supported_source_extension("md"));
    }

    #[test]
    fn finds_named_entry_file_inside_module_src() {
        let root = std::env::temp_dir().join(format!("mfep-module-layout-{}", std::process::id()));
        let module_dir = root.join("usb");
        let src_dir = module_dir.join("src");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(module_dir.join("data")).unwrap();
        fs::write(src_dir.join("usb.go"), "package main").unwrap();
        fs::write(src_dir.join("helper.go"), "package main").unwrap();
        fs::write(module_dir.join("data").join("0x0.json"), "{}").unwrap();

        assert_eq!(
            find_directory_module_entry(&module_dir).unwrap(),
            Some(src_dir.join("usb.go"))
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn build_fingerprint_is_root_independent_and_tracks_source_changes() {
        let root =
            std::env::temp_dir().join(format!("mfep-build-fingerprint-{}", std::process::id()));
        let first_root = root.join("first");
        let second_root = root.join("second");
        fs::create_dir_all(first_root.join("src")).unwrap();
        fs::create_dir_all(second_root.join("src")).unwrap();
        let first_source = first_root.join("src").join("main.rs");
        let second_source = second_root.join("src").join("main.rs");
        fs::write(&first_source, "fn main() {}").unwrap();
        fs::write(&second_source, "fn main() {}").unwrap();

        let first = build_fingerprint(
            "example",
            "rustc",
            &first_root,
            std::slice::from_ref(&first_source),
        )
        .unwrap();
        let same = build_fingerprint(
            "example",
            "rustc",
            &second_root,
            std::slice::from_ref(&second_source),
        )
        .unwrap();
        assert_eq!(first, same);

        fs::write(&second_source, "fn main() { println!(\"changed\"); }").unwrap();
        let changed = build_fingerprint(
            "example",
            "rustc",
            &second_root,
            std::slice::from_ref(&second_source),
        )
        .unwrap();
        assert_ne!(first, changed);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn boots_and_dispatches_a_python_source_plugin() {
        let root = std::env::temp_dir().join(format!("mfep-plugin-smoke-{}", std::process::id()));
        let modules_dir = root.join("modules");
        let data_dir = root.join("data");
        fs::create_dir_all(&modules_dir).unwrap();
        fs::write(
            modules_dir.join("smoke.py"),
            "import json, sys\nfor line in sys.stdin:\n request = json.loads(line)\n response = {'status': 'ready', 'module': 'smoke'} if request.get('cmd') == '__health__' else {'echo': request}\n print(json.dumps(response), flush=True)\n",
        )
        .unwrap();
        let config = json!({
            "kernel": {"default_policy": {}},
            "modules": {"smoke": {"enabled": true}}
        });
        let mut manager = ModuleManager::new("", data_dir.to_str().unwrap(), config);

        let results = manager
            .boot_and_verify_all(modules_dir.to_str().unwrap())
            .await;
        assert_eq!(results.len(), 1);
        assert!(results[0].1, "{}", results[0].2);
        let reply = manager
            .dispatch("smoke", &json!({"cmd": "echo"}))
            .await
            .unwrap();
        assert_eq!(reply["echo"]["cmd"], "echo");

        manager.shutdown_all().await;
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn boots_directory_module_with_helpers_and_data() {
        let root = std::env::temp_dir().join(format!("mfep-folder-plugin-{}", std::process::id()));
        let modules_dir = root.join("modules");
        let module_dir = modules_dir.join("complex");
        let src_dir = module_dir.join("src");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(module_dir.join("data")).unwrap();
        fs::write(src_dir.join("helper.py"), "value = 'helper-loaded'\n").unwrap();
        fs::write(
            src_dir.join("complex.py"),
            "import json, sys\nfrom pathlib import Path\nimport helper\nfor line in sys.stdin:\n request = json.loads(line)\n if request.get('cmd') == '__health__':\n  response = {'status': 'ready', 'module': 'complex', 'helper': helper.value, 'data': Path('data/0x0.json').read_text()}\n else:\n  response = {'echo': request}\n print(json.dumps(response), flush=True)\n",
        )
        .unwrap();
        fs::write(
            module_dir.join("data").join("0x0.json"),
            "{\"device\":\"usb\"}",
        )
        .unwrap();
        let binary_dir = modules_dir.join("bin");
        fs::create_dir_all(&binary_dir).unwrap();
        #[cfg(windows)]
        fs::write(binary_dir.join("complex.exe"), "folder module should win").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let fallback = binary_dir.join("complex");
            fs::write(&fallback, "folder module should win").unwrap();
            let mut permissions = fs::metadata(&fallback).unwrap().permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(fallback, permissions).unwrap();
        }

        let config = json!({
            "kernel": {"default_policy": {}},
            "modules": {"complex": {"enabled": true}}
        });
        let mut manager =
            ModuleManager::new("", root.join("runtime-data").to_str().unwrap(), config);
        let results = manager
            .boot_and_verify_all(modules_dir.to_str().unwrap())
            .await;

        assert_eq!(results.len(), 1);
        assert!(results[0].1, "{}", results[0].2);
        assert_eq!(results[0].0, "complex");
        let health = manager
            .dispatch("complex", &json!({"cmd": "__health__"}))
            .await
            .unwrap();
        assert_eq!(health["helper"], "helper-loaded");
        assert_eq!(health["data"], "{\"device\":\"usb\"}");

        manager.shutdown_all().await;
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn compiles_multifile_rust_module_once_and_reuses_the_build() {
        let root = std::env::temp_dir().join(format!("mfep-rust-module-{}", std::process::id()));
        let modules_dir = root.join("modules");
        let module_dir = modules_dir.join("rust_smoke");
        let src_dir = module_dir.join("src");
        let data_dir = root.join("runtime-data");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(
            src_dir.join("main.rs"),
            "mod dataloader;\nuse std::io::{self, BufRead};\nfn main() { for line in io::stdin().lock().lines() { if line.is_err() { break; } println!(\"{}\", dataloader::health()); } }\n",
        )
        .unwrap();
        fs::write(
            src_dir.join("dataloader.rs"),
            "pub fn health() -> &'static str { r#\"{\"status\":\"ready\",\"module\":\"rust_smoke\"}\"# }\n",
        )
        .unwrap();

        let config = json!({
            "kernel": {"default_policy": {}},
            "modules": {"rust_smoke": {"enabled": true}}
        });
        let mut manager = ModuleManager::new("", data_dir.to_str().unwrap(), config.clone());
        let results = manager
            .boot_and_verify_all(modules_dir.to_str().unwrap())
            .await;
        assert_eq!(results.len(), 1);
        assert!(results[0].1, "{}", results[0].2);

        let repeated = manager
            .boot_and_verify_all(modules_dir.to_str().unwrap())
            .await;
        assert!(repeated[0].1);
        assert_eq!(repeated[0].2, "Already loaded");

        let executable = data_dir
            .join("mod_build")
            .join("rust_smoke")
            .join(if cfg!(windows) {
                "rust_smoke.exe"
            } else {
                "rust_smoke"
            });
        let first_build_time = fs::metadata(&executable).unwrap().modified().unwrap();
        manager.shutdown_all().await;

        let mut manager = ModuleManager::new("", data_dir.to_str().unwrap(), config);
        let results = manager
            .boot_and_verify_all(modules_dir.to_str().unwrap())
            .await;
        assert!(results[0].1, "{}", results[0].2);
        assert_eq!(
            fs::metadata(&executable).unwrap().modified().unwrap(),
            first_build_time,
            "unchanged Rust sources should reuse the compiled binary"
        );
        manager.shutdown_all().await;
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn compiles_go_module_helpers_and_reads_module_data() {
        if std::process::Command::new("go")
            .arg("version")
            .output()
            .is_err()
        {
            eprintln!("Skipping Go module build test because Go is not installed");
            return;
        }

        let root = std::env::temp_dir().join(format!("mfep-go-module-{}", std::process::id()));
        let modules_dir = root.join("modules");
        let module_dir = modules_dir.join("coolmod");
        let src_dir = module_dir.join("src");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(module_dir.join("data")).unwrap();
        fs::write(
            src_dir.join("main.go"),
            "package main\nimport (\"bufio\"; \"encoding/json\"; \"os\")\nfunc main() { scanner := bufio.NewScanner(os.Stdin); for scanner.Scan() { _ = json.NewEncoder(os.Stdout).Encode(map[string]string{\"status\":\"ready\", \"module\":moduleName(), \"data\":moduleData()}) } }\n",
        )
        .unwrap();
        fs::write(
            src_dir.join("dataloader.go"),
            "package main\nimport \"os\"\nfunc moduleName() string { return \"coolmod\" }\nfunc moduleData() string { data, err := os.ReadFile(\"data/data_coolmod.json\"); if err != nil { return err.Error() }; return string(data) }\n",
        )
        .unwrap();
        fs::write(
            module_dir.join("data").join("data_coolmod.json"),
            "{\"ok\":true}",
        )
        .unwrap();

        let config = json!({
            "kernel": {"default_policy": {}},
            "modules": {"coolmod": {"enabled": true}}
        });
        let mut manager =
            ModuleManager::new("", root.join("runtime-data").to_str().unwrap(), config);
        let results = manager
            .boot_and_verify_all(modules_dir.to_str().unwrap())
            .await;
        assert_eq!(results.len(), 1);
        assert!(results[0].1, "{}", results[0].2);
        let health = manager
            .dispatch("coolmod", &json!({"cmd": "__health__"}))
            .await
            .unwrap();
        assert_eq!(health["module"], "coolmod");
        assert_eq!(health["data"], "{\"ok\":true}");

        manager.shutdown_all().await;
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn compiles_rust_module_with_its_own_cargo_manifest() {
        let root =
            std::env::temp_dir().join(format!("mfep-rust-cargo-module-{}", std::process::id()));
        let modules_dir = root.join("modules");
        let module_dir = modules_dir.join("cargo_smoke");
        let src_dir = module_dir.join("src");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(
            module_dir.join("Cargo.toml"),
            "[package]\nname = \"cargo_smoke\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            src_dir.join("main.rs"),
            "use std::io::{self, BufRead};\nfn main() { for line in io::stdin().lock().lines() { if line.is_err() { break; } println!(\"{}\", r#\"{\"status\":\"ready\",\"module\":\"cargo_smoke\"}\"#); } }\n",
        )
        .unwrap();
        let config = json!({
            "kernel": {"default_policy": {}},
            "modules": {"cargo_smoke": {"enabled": true}}
        });
        let mut manager =
            ModuleManager::new("", root.join("runtime-data").to_str().unwrap(), config);
        let results = manager
            .boot_and_verify_all(modules_dir.to_str().unwrap())
            .await;
        assert_eq!(results.len(), 1);
        assert!(results[0].1, "{}", results[0].2);
        manager.shutdown_all().await;
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn compiles_available_native_toolchains_and_caches_their_outputs() {
        let root = std::env::temp_dir().join(format!("mfep-compiler-cache-{}", std::process::id()));
        let data_dir = root.join("runtime-data");
        let manager = ModuleManager::new(
            "",
            data_dir.to_str().unwrap(),
            json!({"kernel": {"default_policy": {}}, "modules": {}}),
        );

        for (name, compiler, extension, source) in [
            (
                "c_smoke",
                "gcc",
                "c",
                "#include <stdio.h>\nint main(void) { char line[8]; while (fgets(line, sizeof line, stdin)) puts(\"{}\\\"status\\\":\\\"ready\\\"{}\"); return 0; }\n",
            ),
            (
                "cpp_smoke",
                "g++",
                "cpp",
                "#include <iostream>\n#include <string>\nint main() { std::string line; while (std::getline(std::cin, line)) std::cout << \"{}\\\"status\\\":\\\"ready\\\"{}\" << std::endl; }\n",
            ),
        ] {
            if !compiler_available(compiler, "--version") {
                eprintln!("Skipping {compiler} build test because it is not installed");
                continue;
            }
            let module_dir = root.join("modules").join(name);
            let src_dir = module_dir.join("src");
            fs::create_dir_all(&src_dir).unwrap();
            let source_path = src_dir.join(format!("{name}.{extension}"));
            fs::write(&source_path, source).unwrap();

            manager
                .build_native_module(name, &source_path, extension)
                .await
                .unwrap();
            let executable = data_dir
                .join("mod_build")
                .join(name)
                .join(if cfg!(windows) {
                    format!("{name}.exe")
                } else {
                    name.to_string()
                });
            assert!(executable.is_file());
            let first_time = fs::metadata(&executable).unwrap().modified().unwrap();
            manager
                .build_native_module(name, &source_path, extension)
                .await
                .unwrap();
            assert_build_was_reused(&executable, first_time);
        }

        if compiler_available("javac", "-version") {
            let name = "java_smoke";
            let module_dir = root.join("modules").join(name);
            let src_dir = module_dir.join("src");
            fs::create_dir_all(&src_dir).unwrap();
            let source_path = src_dir.join(format!("{name}.java"));
            fs::write(
                &source_path,
                "import java.io.*;\npublic class java_smoke { public static void main(String[] args) throws Exception { var input = new BufferedReader(new InputStreamReader(System.in)); while (input.readLine() != null) System.out.println(\"{\\\"status\\\":\\\"ready\\\",\\\"module\\\":\\\"java_smoke\\\"}\"); } }\n",
            )
            .unwrap();
            manager.build_java_module(name, &source_path).await.unwrap();
            let class_file = data_dir
                .join("mod_build")
                .join(name)
                .join("java")
                .join("java_smoke.class");
            let first_time = fs::metadata(&class_file).unwrap().modified().unwrap();
            manager.build_java_module(name, &source_path).await.unwrap();
            assert_build_was_reused(&class_file, first_time);
        } else {
            eprintln!("Skipping Java build test because javac is not installed");
        }

        if compiler_available("dotnet", "--version") {
            let name = "csharp_smoke";
            let module_dir = root.join("modules").join(name);
            let src_dir = module_dir.join("src");
            fs::create_dir_all(&src_dir).unwrap();
            let source_path = src_dir.join("main.cs");
            fs::write(
                &source_path,
                "using System;\nwhile (Console.ReadLine() != null) Console.WriteLine(\"{\\\"status\\\":\\\"ready\\\",\\\"module\\\":\\\"csharp_smoke\\\"}\");\n",
            )
            .unwrap();
            manager
                .build_csharp_module(name, &source_path)
                .await
                .unwrap();
            let assembly = data_dir
                .join("mod_build")
                .join(name)
                .join("output")
                .join("csharp_smoke.dll");
            let first_time = fs::metadata(&assembly).unwrap().modified().unwrap();
            manager
                .build_csharp_module(name, &source_path)
                .await
                .unwrap();
            assert_build_was_reused(&assembly, first_time);
        } else {
            eprintln!("Skipping C# build test because dotnet is not installed");
        }

        if compiler_available("ghc", "--version") {
            let name = "haskell_smoke";
            let module_dir = root.join("modules").join(name);
            let src_dir = module_dir.join("src");
            fs::create_dir_all(&src_dir).unwrap();
            let source_path = src_dir.join("main.hs");
            fs::write(
                &source_path,
                "main = interact (const \"{\\\"status\\\":\\\"ready\\\",\\\"module\\\":\\\"haskell_smoke\\\"}\\n\")\n",
            )
            .unwrap();
            manager
                .build_haskell_module(name, &source_path)
                .await
                .unwrap();
            let executable = data_dir
                .join("mod_build")
                .join(name)
                .join(if cfg!(windows) {
                    "haskell_smoke.exe"
                } else {
                    "haskell_smoke"
                });
            let first_time = fs::metadata(&executable).unwrap().modified().unwrap();
            manager
                .build_haskell_module(name, &source_path)
                .await
                .unwrap();
            assert_build_was_reused(&executable, first_time);
        } else {
            eprintln!("Skipping Haskell build test because ghc is not installed");
        }

        fs::remove_dir_all(root).unwrap();
    }
}
