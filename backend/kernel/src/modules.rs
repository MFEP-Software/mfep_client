use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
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
    )
}

pub fn find_directory_module_entry(module_dir: &Path) -> Result<Option<PathBuf>, String> {
    let src_dir = module_dir.join("src");
    if !src_dir.is_dir() {
        return Ok(None);
    }

    let mut source_files = fs::read_dir(&src_dir)
        .map_err(|error| english_io_error(&error))?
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
            "java" if directory_module => self.build_java_module(name, &source_path).await?,
            "java" => {
                let mut c = Command::new("java");
                c.arg(&source_path);
                c
            }
            "go" => {
                let mut c = Command::new("go");
                c.arg("run");
                if directory_module {
                    let source_dir = source_path
                        .parent()
                        .ok_or("Go module has no src directory")?;
                    let mut sources = fs::read_dir(source_dir)
                        .map_err(|error| english_io_error(&error))?
                        .filter_map(Result::ok)
                        .map(|entry| entry.path())
                        .filter(|candidate| {
                            candidate.is_file()
                                && !candidate
                                    .file_name()
                                    .and_then(|file_name| file_name.to_str())
                                    .is_some_and(|file_name| file_name.ends_with("_test.go"))
                                && candidate
                                    .extension()
                                    .and_then(|extension| extension.to_str())
                                    .is_some_and(|extension| extension.eq_ignore_ascii_case("go"))
                        })
                        .collect::<Vec<_>>();
                    sources.sort();
                    if sources.is_empty() {
                        return Err(format!(
                            "Go module '{}' has no Go source files in src",
                            name
                        ));
                    }
                    c.args(sources);
                } else {
                    c.arg(&source_path);
                }
                c
            }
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
            "hs" => {
                let mut c = Command::new("runghc");
                c.arg(format!("-i{}", module_root.join("src").display()))
                    .arg(&source_path);
                c
            }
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
            .map_err(|e| format!("Spawn error {}: {}", name, english_io_error(&e)))?;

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

    async fn build_native_module(
        &self,
        name: &str,
        source_path: &Path,
        ext: &str,
    ) -> Result<Command, String> {
        let build_dir = Path::new(&self.data_dir).join("mod_build");
        fs::create_dir_all(&build_dir).map_err(|error| english_io_error(&error))?;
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
                .map_err(|error| english_io_error(&error))?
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
        let module_root = module_root_for_source(source_path);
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
        Ok(Command::new(executable))
    }

    async fn build_java_module(&self, name: &str, source_path: &Path) -> Result<Command, String> {
        let source_dir = source_path
            .parent()
            .ok_or("Java module source has no parent directory")?;
        let output_dir = Path::new(&self.data_dir)
            .join("mod_build")
            .join(name)
            .join("java");
        if output_dir.exists() {
            fs::remove_dir_all(&output_dir).map_err(|error| english_io_error(&error))?;
        }
        fs::create_dir_all(&output_dir).map_err(|error| english_io_error(&error))?;
        let mut sources = collect_files_recursively(source_dir)
            .map_err(|error| english_io_error(&error))?
            .into_iter()
            .filter(|path| {
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("java"))
            })
            .collect::<Vec<_>>();
        sources.sort();
        let output = Command::new("javac")
            .arg("-d")
            .arg(&output_dir)
            .arg("-sourcepath")
            .arg(source_dir)
            .args(sources)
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

        let source = fs::read_to_string(source_path)
            .map_err(|error| format!("Could not read Java entry file: {}", error))?;
        let package = source.lines().find_map(|line| {
            line.trim()
                .strip_prefix("package ")
                .and_then(|value| value.split(';').next())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        });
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
        let qualified_class = package
            .filter(|package| !package.is_empty())
            .map(|package| format!("{}.{}", package, class_name))
            .unwrap_or(class_name);
        let mut command = Command::new("java");
        command.arg("-cp").arg(output_dir).arg(qualified_class);
        Ok(command)
    }

    async fn build_csharp_module(&self, name: &str, source_path: &Path) -> Result<Command, String> {
        let project_dir = Path::new(&self.data_dir).join("mod_build").join(name);
        let output_dir = project_dir.join("output");
        fs::create_dir_all(&project_dir).map_err(|error| english_io_error(&error))?;
        fs::create_dir_all(&output_dir).map_err(|error| english_io_error(&error))?;
        let project_name = format!("{}.csproj", name);
        let project_path = project_dir.join(&project_name);
        let copied_sources = project_dir.join("src");
        if copied_sources.exists() {
            fs::remove_dir_all(&copied_sources).map_err(|error| english_io_error(&error))?;
        }
        fs::create_dir_all(&copied_sources).map_err(|error| english_io_error(&error))?;
        if source_is_in_module_src(source_path) {
            let source_root = source_path
                .ancestors()
                .find(|ancestor| ancestor.file_name().and_then(|name| name.to_str()) == Some("src"))
                .ok_or("C# module source is not under src")?;
            for source in collect_files_recursively(source_root)
                .map_err(|error| english_io_error(&error))?
                .into_iter()
                .filter(|path| {
                    path.extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("cs"))
                })
            {
                let relative = source
                    .strip_prefix(source_root)
                    .map_err(|error| error.to_string())?;
                let destination = copied_sources.join(relative);
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent).map_err(|error| english_io_error(&error))?;
                }
                fs::copy(&source, destination).map_err(|error| english_io_error(&error))?;
            }
        } else {
            fs::copy(source_path, copied_sources.join("Program.cs"))
                .map_err(|error| english_io_error(&error))?;
        }
        let project = format!(
            "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net8.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable><EnableDefaultCompileItems>false</EnableDefaultCompileItems><AssemblyName>{}</AssemblyName></PropertyGroup><ItemGroup><Compile Include=\"src/**/*.cs\" /></ItemGroup></Project>",
            name
        );
        fs::write(&project_path, project).map_err(|error| english_io_error(&error))?;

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

        let mut command = Command::new("dotnet");
        command.arg(output_dir.join(format!("{}.dll", name)));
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

#[cfg(test)]
mod tests {
    use super::{find_directory_module_entry, is_supported_source_extension, ModuleManager};
    use serde_json::json;
    use std::fs;

    #[test]
    fn recognizes_all_requested_plugin_languages() {
        for extension in [
            "py", "js", "mjs", "java", "go", "c", "cc", "cpp", "cs", "rb", "lua", "hs",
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
}
