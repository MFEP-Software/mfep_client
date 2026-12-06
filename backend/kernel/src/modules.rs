use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::timeout;

fn io_error(error: &std::io::Error) -> String {
    match error.raw_os_error() {
        Some(193) => {
            "Executable format is not valid for this operating system (OS error 193)".to_string()
        }
        Some(10048) => "Address is already in use (OS error 10048)".to_string(),
        Some(2) => "File or executable not found (OS error 2)".to_string(),
        Some(5) => "Access denied (OS error 5)".to_string(),
        Some(32) => "The file is being used by another process (OS error 32)".to_string(),
        Some(111) => "Connection refused (OS error 111)".to_string(),
        Some(code) => format!("I/O error (OS error {})", code),
        None => format!("I/O error: {}", error),
    }
}

pub(crate) fn is_reserved_builtin_module(name: &str) -> bool {
    matches!(name, "cache" | "log" | "update")
}

pub(crate) fn set_startup_env_var(name: &str, value: impl AsRef<std::ffi::OsStr>) {
    // SAFETY: startup runs on the current-thread runtime and calls this before
    // starting module/server tasks, so MFEP has no concurrent environment access.
    unsafe {
        env::set_var(name, value);
    }
}

struct ToolchainSpec {
    extension: &'static str,
    tool: &'static str,
    version: &'static str,
    executable_groups: &'static [&'static [&'static str]],
}

const TOOLCHAINS: &[ToolchainSpec] = &[
    ToolchainSpec {
        extension: "py",
        tool: "python",
        version: "3.13",
        executable_groups: &[&["python", "python3"]],
    },
    ToolchainSpec {
        extension: "js",
        tool: "node",
        version: "22",
        executable_groups: &[&["node"]],
    },
    ToolchainSpec {
        extension: "mjs",
        tool: "node",
        version: "22",
        executable_groups: &[&["node"]],
    },
    ToolchainSpec {
        extension: "cjs",
        tool: "node",
        version: "22",
        executable_groups: &[&["node"]],
    },
    ToolchainSpec {
        extension: "ts",
        tool: "node",
        version: "22",
        executable_groups: &[&["node"], &["tsc"]],
    },
    ToolchainSpec {
        extension: "tsx",
        tool: "node",
        version: "22",
        executable_groups: &[&["node"], &["tsc"]],
    },
    ToolchainSpec {
        extension: "java",
        tool: "java",
        version: "21",
        executable_groups: &[&["java"], &["javac"]],
    },
    ToolchainSpec {
        extension: "go",
        tool: "go",
        version: "1.25",
        executable_groups: &[&["go"]],
    },
    ToolchainSpec {
        extension: "c",
        tool: "clang",
        version: "18",
        executable_groups: &[&["gcc", "clang"]],
    },
    ToolchainSpec {
        extension: "cc",
        tool: "clang",
        version: "18",
        executable_groups: &[&["g++", "clang++"]],
    },
    ToolchainSpec {
        extension: "cpp",
        tool: "clang",
        version: "18",
        executable_groups: &[&["g++", "clang++"]],
    },
    ToolchainSpec {
        extension: "cxx",
        tool: "clang",
        version: "18",
        executable_groups: &[&["g++", "clang++"]],
    },
    ToolchainSpec {
        extension: "rb",
        tool: "ruby",
        version: "3.4",
        executable_groups: &[&["ruby"]],
    },
    ToolchainSpec {
        extension: "rs",
        tool: "rust",
        version: "stable",
        executable_groups: &[&["rustc"], &["cargo"]],
    },
    ToolchainSpec {
        extension: "hs",
        tool: "ghc",
        version: "9.6",
        executable_groups: &[&["ghc"]],
    },
    ToolchainSpec {
        extension: "cs",
        tool: "dotnet",
        version: "8",
        executable_groups: &[&["dotnet"]],
    },
];

const RUNTIME_DEPENDENCY_GROUPS: &[&str] = &[
    "python",
    "javascript",
    "java",
    "go",
    "c",
    "cpp",
    "ruby",
    "rust",
    "haskell",
    "csharp",
    "haskell",
    "csharp",
];

const INSTALLABLE_RUNTIME_DEPENDENCY_GROUPS: &[&str] = &["python", "javascript", "ruby"];

fn toolchain_for_extension(extension: &str) -> Option<&'static ToolchainSpec> {
    TOOLCHAINS
        .iter()
        .find(|toolchain| toolchain.extension.eq_ignore_ascii_case(extension))
}

fn toolchain_is_available(toolchain: &ToolchainSpec) -> bool {
    toolchain.executable_groups.iter().all(|alternatives| {
        alternatives.iter().any(|executable| {
            if *executable == "tsc" {
                env::var_os("MFEP_TYPESCRIPT_CLI").is_some_and(|path| Path::new(&path).is_file())
                    || program_available(executable)
            } else {
                program_available(executable)
            }
        })
    })
}

fn validate_runtime_project_config(config_path: &Path) -> Result<(), String> {
    let config = fs::read_to_string(config_path).map_err(|error| {
        format!(
            "Could not read runtime project config: {}",
            io_error(&error)
        )
    })?;
    for toolchain in TOOLCHAINS {
        let expected = format!("{} = \"{}\"", toolchain.tool, toolchain.version);
        if !config.lines().any(|line| line.trim() == expected) {
            return Err(format!(
                "Runtime project config {} is missing `{}`",
                config_path.display(),
                expected
            ));
        }
    }
    Ok(())
}

fn read_runtime_dependencies(path: &Path) -> Result<HashMap<String, Vec<String>>, String> {
    let raw = fs::read_to_string(path).map_err(|error| {
        format!(
            "Could not read runtime dependencies config: {}",
            io_error(&error)
        )
    })?;
    let config: Value = serde_json::from_str(&raw)
        .map_err(|error| format!("Runtime dependencies config is invalid JSON: {}", error))?;
    let config = config
        .as_object()
        .ok_or("Runtime dependencies config must be a JSON object")?;
    let mut dependencies = HashMap::new();
    for (language, packages) in config {
        if matches!(language.as_str(), "csharp" | "lua" | "haskell") {
            if packages.as_array().is_some_and(Vec::is_empty) {
                continue;
            }
            return Err(format!(
                "Runtime dependency group '{}' is no longer supported; remove it from the config",
                language
            ));
        }
        if !RUNTIME_DEPENDENCY_GROUPS.contains(&language.as_str()) {
            return Err(format!(
                "Unknown runtime dependency group '{}'; supported groups are: {}",
                language,
                RUNTIME_DEPENDENCY_GROUPS.join(", ")
            ));
        }
        let packages = packages.as_array().ok_or_else(|| {
            format!(
                "Runtime dependency group '{}' must be an array of package specs",
                language
            )
        })?;
        let mut specs = Vec::new();
        for package in packages {
            let package = package.as_str().ok_or_else(|| {
                format!(
                    "Runtime dependency group '{}' contains a non-string package spec",
                    language
                )
            })?;
            if package.trim().is_empty() || package.starts_with('-') {
                return Err(format!(
                    "Runtime dependency group '{}' contains an invalid package spec",
                    language
                ));
            }
            specs.push(package.to_string());
        }
        if !specs.is_empty() && !INSTALLABLE_RUNTIME_DEPENDENCY_GROUPS.contains(&language.as_str())
        {
            return Err(format!(
                "Runtime dependency group '{}' has packages configured, but package installation is not supported for that language yet",
                language
            ));
        }
        dependencies.insert(language.to_string(), specs);
    }
    Ok(dependencies)
}

fn ensure_runtime_dependencies_config(
    default_path: &Path,
    data_dir: &Path,
) -> Result<PathBuf, String> {
    fs::create_dir_all(data_dir).map_err(|error| {
        format!(
            "Could not create runtime config directory: {}",
            io_error(&error)
        )
    })?;
    let config_path = data_dir.join("runtime-dependencies.json");
    if !config_path.is_file() {
        fs::copy(default_path, &config_path).map_err(|error| {
            format!(
                "Could not initialize runtime dependencies config: {}",
                io_error(&error)
            )
        })?;
    }
    Ok(config_path)
}

fn ruby_gem_spec(package: &str) -> Result<(&str, Option<&str>), String> {
    let (name, version) = package
        .rsplit_once(':')
        .map_or((package, None), |(name, version)| (name, Some(version)));
    if name.is_empty()
        || name.starts_with('-')
        || version.is_some_and(str::is_empty)
        || name.chars().any(char::is_whitespace)
        || version.is_some_and(|version| version.chars().any(char::is_whitespace))
    {
        return Err(format!(
            "Invalid Ruby gem spec '{}'; use name or name:version",
            package
        ));
    }
    Ok((name, version))
}

async fn install_runtime_dependency_group(
    language: &str,
    packages: &[String],
    install_dir: &Path,
) -> Result<bool, String> {
    if packages.is_empty() {
        return Ok(false);
    }
    fs::create_dir_all(install_dir).map_err(|error| {
        format!(
            "Could not create {} dependency directory: {}",
            language,
            io_error(&error)
        )
    })?;
    let manifest = serde_json::to_vec(packages)
        .map_err(|error| format!("Could not encode {} dependencies: {}", language, error))?;
    let fingerprint = format!("{:x}", Sha256::digest(manifest));
    let marker = install_dir.join(".mfep-dependencies-sha256");
    if fs::read_to_string(&marker).is_ok_and(|value| value == fingerprint) {
        return Ok(false);
    }

    match language {
        "python" => {
            let python = if cfg!(windows) { "python" } else { "python3" };
            let output = Command::new(python)
                .args([
                    "-m",
                    "pip",
                    "install",
                    "--disable-pip-version-check",
                    "--upgrade",
                    "--target",
                ])
                .arg(install_dir)
                .args(packages)
                .output()
                .await
                .map_err(|error| {
                    format!(
                        "Could not start Python package install: {}",
                        io_error(&error)
                    )
                })?;
            ensure_package_install_succeeded(language, output)?;
        }
        "javascript" => {
            let output = script_command("npm")
                .args(["install", "--no-save", "--no-package-lock", "--prefix"])
                .arg(install_dir)
                .args(packages)
                .output()
                .await
                .map_err(|error| {
                    format!("Could not start npm package install: {}", io_error(&error))
                })?;
            ensure_package_install_succeeded(language, output)?;
        }
        "ruby" => {
            for package in packages {
                let mut install = script_command("gem");
                install
                    .args(["install", "--install-dir"])
                    .arg(install_dir)
                    .args(["--no-document"]);
                let (name, version) = ruby_gem_spec(package)?;
                if let Some(version) = version {
                    install.args(["--version", version]);
                }
                install.arg(name);
                let output = install
                    .env("GEM_HOME", install_dir)
                    .env("GEM_PATH", install_dir)
                    .output()
                    .await
                    .map_err(|error| {
                        format!("Could not start Ruby gem install: {}", io_error(&error))
                    })?;
                ensure_package_install_succeeded(language, output)?;
            }
        }
        _ => {
            return Err(format!(
                "No package installer is configured for '{}'",
                language
            ));
        }
    }
    fs::write(&marker, fingerprint).map_err(|error| {
        format!(
            "Could not save {} dependency install state: {}",
            language,
            io_error(&error)
        )
    })?;
    Ok(true)
}

fn ensure_package_install_succeeded(
    language: &str,
    output: std::process::Output,
) -> Result<(), String> {
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "{} dependency installation failed: {}{}",
        language,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

fn append_env_path(name: &str, directory: &Path) -> Result<(), String> {
    let current = env::var_os(name).unwrap_or_default();
    let mut paths = vec![directory.to_path_buf()];
    paths.extend(env::split_paths(&current).filter(|path| path != directory));
    let joined = env::join_paths(paths)
        .map_err(|error| format!("Could not prepare {} environment path: {}", name, error))?;
    set_startup_env_var(name, joined);
    Ok(())
}

fn prepend_env_path(name: &str, directory: &Path) -> Result<std::ffi::OsString, String> {
    let current = env::var_os(name).unwrap_or_default();
    let mut paths = vec![directory.to_path_buf()];
    paths.extend(env::split_paths(&current).filter(|path| path != directory));
    env::join_paths(paths)
        .map_err(|error| format!("Could not prepare {} environment path: {}", name, error))
}

fn program_available(executable: &str) -> bool {
    let mut command = if cfg!(windows) && matches!(executable, "npm" | "gem") {
        let mut command = std::process::Command::new("cmd.exe");
        command.arg("/C").arg(format!("{}.cmd", executable));
        command
    } else {
        std::process::Command::new(executable)
    };
    command
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn script_command(name: &str) -> Command {
    if cfg!(windows) && matches!(name, "npm" | "gem") {
        let mut command = Command::new("cmd.exe");
        command.arg("/C").arg(format!("{}.cmd", name));
        command
    } else {
        Command::new(name)
    }
}

async fn install_mise_tool(
    mise_path: &Path,
    runtime_project: &Path,
    config_path: &Path,
    data_dir: &Path,
    config_dir: &Path,
    tool: &str,
) -> Result<(), String> {
    let output = tokio::process::Command::new(mise_path)
        .args(["install", tool])
        .current_dir(runtime_project)
        .env("MISE_DATA_DIR", data_dir)
        .env("MISE_CONFIG_DIR", config_dir)
        .env("MISE_CONFIG_FILE", config_path)
        .env("MISE_YES", "1")
        .output()
        .await
        .map_err(|error| {
            format!(
                "Could not start Mise to install '{}': {}",
                tool,
                io_error(&error)
            )
        })?;
    if !output.status.success() {
        return Err(format!(
            "Mise could not install '{}': {}{}",
            tool,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

async fn apply_mise_environment(
    mise_path: &Path,
    runtime_project: &Path,
    config_path: &Path,
    data_dir: &Path,
    config_dir: &Path,
) -> Result<(), String> {
    let output = tokio::process::Command::new(mise_path)
        .args(["env", "--json"])
        .current_dir(runtime_project)
        .env("MISE_DATA_DIR", data_dir)
        .env("MISE_CONFIG_DIR", config_dir)
        .env("MISE_CONFIG_FILE", config_path)
        .env("MISE_YES", "1")
        .output()
        .await
        .map_err(|error| {
            format!(
                "Could not read the local Mise environment: {}",
                io_error(&error)
            )
        })?;
    if !output.status.success() {
        return Err(format!(
            "Mise could not prepare the runtime project environment: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let variables: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("Mise returned invalid environment JSON: {}", error))?;
    let variables = variables
        .as_object()
        .ok_or("Mise returned an invalid environment object")?;
    for (name, value) in variables {
        if let Some(value) = value.as_str() {
            set_startup_env_var(name, value);
        }
    }
    set_startup_env_var("MISE_DATA_DIR", data_dir);
    set_startup_env_var("MISE_CONFIG_DIR", config_dir);
    set_startup_env_var("MISE_CONFIG_FILE", config_path);
    Ok(())
}

pub async fn prepare_toolchains(modules_dir: &str, data_dir: &str) -> Result<Vec<String>, String> {
    let lib_dir = Path::new(data_dir).join("lib");
    let runtime_project = Path::new(modules_dir).join("runtime");
    let config_path = runtime_project.join("mise.toml");
    validate_runtime_project_config(&config_path)?;

    let mut logs = Vec::new();
    let mut errors = Vec::new();

    let ts_dir = lib_dir.join("typescript");
    let ts_cli = ts_dir
        .join("node_modules")
        .join("typescript")
        .join("bin")
        .join("tsc");
    if !ts_cli.is_file() {
        if program_available("npm") {
            match install_runtime_dependency_group(
                "javascript",
                &["typescript@5.9.3".to_string()],
                &ts_dir,
            )
            .await
            {
                Ok(_) => {
                    logs.push("TOOLCHAIN [typescript]: installed TypeScript 5.9.3".to_string())
                }
                Err(error) => errors.push(error),
            }
        } else {
            errors.push("TypeScript needs npm; Node.js/npm is unavailable".to_string());
        }
    }
    if ts_cli.is_file() {
        set_startup_env_var("MFEP_TYPESCRIPT_CLI", &ts_cli);
        if let Err(error) = append_env_path("PATH", &ts_dir.join("node_modules").join(".bin")) {
            errors.push(error);
        }
        if let Err(error) = append_env_path("NODE_PATH", &ts_dir.join("node_modules")) {
            errors.push(error);
        }
    }

    let mut missing = TOOLCHAINS
        .iter()
        .filter(|toolchain| !toolchain_is_available(toolchain))
        .collect::<Vec<_>>();
    missing.sort_by_key(|toolchain| toolchain.tool);
    missing.dedup_by_key(|toolchain| toolchain.tool);

    let mise_tools = missing
        .iter()
        .map(|toolchain| toolchain.tool)
        .collect::<Vec<_>>();

    if mise_tools.is_empty() {
        logs.push("TOOLCHAINS: all supported runtimes are available on PATH".to_string());
    } else {
        let bin_dir = lib_dir.join("bin");
        let mise_data_dir = lib_dir.join("mise-data");
        let mise_config_dir = lib_dir.join("mise-config");
        let directories = fs::create_dir_all(&bin_dir)
            .and_then(|_| fs::create_dir_all(&mise_data_dir))
            .and_then(|_| fs::create_dir_all(&mise_config_dir));
        if let Err(error) = directories {
            errors.push(format!(
                "Could not create local Mise directories: {}",
                io_error(&error)
            ));
        } else {
            match ensure_mise(&bin_dir).await {
                Ok(mise_path) => {
                    for tool in &mise_tools {
                        match install_mise_tool(
                            &mise_path,
                            &runtime_project,
                            &config_path,
                            &mise_data_dir,
                            &mise_config_dir,
                            tool,
                        )
                        .await
                        {
                            Ok(()) => {
                                logs.push(format!("TOOLCHAIN [{}]: installed via Mise", tool))
                            }
                            Err(error) => errors.push(error),
                        }
                    }
                    if let Err(error) = apply_mise_environment(
                        &mise_path,
                        &runtime_project,
                        &config_path,
                        &mise_data_dir,
                        &mise_config_dir,
                    )
                    .await
                    {
                        errors.push(error);
                    }
                }
                Err(error) => errors.push(error),
            }
        }
    }

    let unavailable = TOOLCHAINS
        .iter()
        .filter(|toolchain| !toolchain_is_available(toolchain))
        .map(|toolchain| toolchain.extension)
        .collect::<HashSet<_>>();
    let statuses = TOOLCHAINS
        .iter()
        .map(|toolchain| {
            (
                toolchain.extension.to_string(),
                json!(toolchain_is_available(toolchain)),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    set_startup_env_var(
        "MFEP_TOOLCHAIN_STATUS",
        serde_json::Value::Object(statuses).to_string(),
    );
    let toolchains_unavailable = !unavailable.is_empty();
    if !unavailable.is_empty() {
        let mut unavailable = unavailable.into_iter().collect::<Vec<_>>();
        unavailable.sort_unstable();
        errors.push(format!(
            "Language toolchains still unavailable after setup: {}",
            unavailable.join(", ")
        ));
    }

    let dependencies_config = ensure_runtime_dependencies_config(
        &runtime_project.join("dependencies.json"),
        Path::new(data_dir),
    );
    let dependencies_config = match dependencies_config {
        Ok(path) => {
            logs.push(format!("LIBRARY CONFIG: {}", path.display()));
            Some(path)
        }
        Err(error) => {
            errors.push(error);
            None
        }
    };
    if let Some(dependencies_config) = dependencies_config {
        match read_runtime_dependencies(&dependencies_config) {
            Ok(dependencies) => {
                for language in ["python", "javascript", "ruby"] {
                    if let Some(packages) = dependencies.get(language) {
                        let install_dir = match language {
                            "python" => lib_dir.join("python").join("site-packages"),
                            _ => lib_dir.join("dependencies").join(language),
                        };
                        match install_runtime_dependency_group(language, packages, &install_dir)
                            .await
                        {
                            Ok(true) => logs.push(format!(
                                "LIBRARIES [{}]: installed {} package(s) into {}",
                                language,
                                packages.len(),
                                install_dir.display()
                            )),
                            Ok(false) => {}
                            Err(error) => {
                                errors.push(error);
                                continue;
                            }
                        }
                        let path_result = match language {
                            "python" => append_env_path("PYTHONPATH", &install_dir),
                            "javascript" => {
                                append_env_path("NODE_PATH", &install_dir.join("node_modules"))
                            }
                            "ruby" => {
                                set_startup_env_var("GEM_HOME", &install_dir);
                                append_env_path("GEM_PATH", &install_dir).and_then(|()| {
                                    append_env_path("PATH", &install_dir.join("bin"))
                                })
                            }
                            _ => Ok(()),
                        };
                        if let Err(error) = path_result {
                            errors.push(error);
                        }
                    }
                }
            }
            Err(error) => errors.push(error),
        }
    }

    if !toolchains_unavailable {
        match run_runtime_smoke_tests(&runtime_project).await {
            Ok(()) => {
                logs.push("RUNTIME SMOKE TESTS: all supported runtimes passed".to_string())
            }
            Err(error) => errors.push(format!("Runtime smoke tests failed: {}", error)),
        }
    } else {
        logs.push(
            "RUNTIME SMOKE TESTS: skipped because required toolchains are unavailable".to_string(),
        );
    }

    if errors.is_empty() {
        Ok(logs)
    } else {
        Err(format!("{}; logs: {}", errors.join("; "), logs.join(" | ")))
    }
}

async fn verify_runtime_command(
    language: &str,
    command: &mut Command,
    expect_marker: bool,
) -> Result<(), String> {
    command.kill_on_drop(true);
    let output = timeout(Duration::from_secs(120), command.output())
        .await
        .map_err(|_| format!("{} runtime smoke test timed out", language))?
        .map_err(|error| {
            format!(
                "Could not start {} runtime smoke test: {}",
                language,
                io_error(&error)
            )
        })?;
    if !output.status.success() {
        return Err(format!(
            "{} runtime smoke test failed: {}{}",
            language,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    if expect_marker && !String::from_utf8_lossy(&output.stdout).contains("MFEP_RUNTIME_OK") {
        return Err(format!(
            "{} runtime smoke test did not print its success marker",
            language
        ));
    }
    Ok(())
}

fn runtime_executable(directory: &Path, name: &str) -> PathBuf {
    directory.join(if cfg!(windows) {
        format!("{}.exe", name)
    } else {
        name.to_string()
    })
}

fn typescript_compiler() -> Command {
    if let Some(cli) = env::var_os("MFEP_TYPESCRIPT_CLI") {
        let mut command = Command::new("node");
        command.arg(cli);
        command
    } else {
        Command::new("tsc")
    }
}

async fn run_runtime_smoke_tests(runtime_project: &Path) -> Result<(), String> {
    let smoke_dir = runtime_project.join("smoke");
    let source = |path: &str| smoke_dir.join(path);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let workspace =
        env::temp_dir().join(format!("mfep-runtime-smoke-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&workspace).map_err(|error| {
        format!(
            "Could not create runtime smoke workspace: {}",
            io_error(&error)
        )
    })?;

    let result = async {
        let python = if cfg!(windows) { "python" } else { "python3" };
        let mut command = Command::new(python);
        command.arg(source("python.py"));
        verify_runtime_command("Python", &mut command, true).await?;

        let mut command = Command::new("node");
        command.arg(source("javascript.js"));
        verify_runtime_command("JavaScript", &mut command, true).await?;

        let ts_dir = workspace.join("typescript");
        fs::create_dir_all(&ts_dir).map_err(|error| {
            format!(
                "Could not create TypeScript smoke workspace: {}",
                io_error(&error)
            )
        })?;
        let mut command = typescript_compiler();
        command
            .args(["--target", "ES2022", "--module", "commonjs", "--outDir"])
            .arg(&ts_dir)
            .arg(source("typescript.ts"));
        verify_runtime_command("TypeScript compiler", &mut command, false).await?;
        let mut command = Command::new("node");
        command.arg(ts_dir.join("typescript.js"));
        verify_runtime_command("TypeScript", &mut command, true).await?;

        let java_classes = workspace.join("java");
        fs::create_dir_all(&java_classes).map_err(|error| {
            format!(
                "Could not create Java smoke workspace: {}",
                io_error(&error)
            )
        })?;
        let mut command = Command::new("javac");
        command
            .arg("-d")
            .arg(&java_classes)
            .arg(source("java/Main.java"));
        verify_runtime_command("Java compiler", &mut command, false).await?;
        let mut command = Command::new("java");
        command.arg("-cp").arg(&java_classes).arg("Main");
        verify_runtime_command("Java", &mut command, true).await?;

        let mut command = Command::new("go");
        command.arg("run").arg(source("go/main.go"));
        verify_runtime_command("Go", &mut command, true).await?;

        let c_compiler = if program_available("clang") {
            "clang"
        } else {
            "gcc"
        };
        let c_binary = runtime_executable(&workspace, "c-smoke");
        let mut command = Command::new(c_compiler);
        if cfg!(windows) && c_compiler == "gcc" && program_available("ld.bfd.exe") {
            command.arg("-fuse-ld=bfd");
        }
        command.arg(source("c/main.c")).arg("-o").arg(&c_binary);
        verify_runtime_command("C compiler", &mut command, false).await?;
        let mut command = Command::new(&c_binary);
        verify_runtime_command("C", &mut command, true).await?;

        let cpp_compiler = if program_available("clang++") {
            "clang++"
        } else {
            "g++"
        };
        let cpp_binary = runtime_executable(&workspace, "cpp-smoke");
        let mut command = Command::new(cpp_compiler);
        if cfg!(windows) && cpp_compiler == "g++" && program_available("ld.bfd.exe") {
            command.arg("-fuse-ld=bfd");
        }
        command
            .arg("-std=c++17")
            .arg(source("cpp/main.cpp"))
            .arg("-o")
            .arg(&cpp_binary);
        verify_runtime_command("C++ compiler", &mut command, false).await?;
        let mut command = Command::new(&cpp_binary);
        verify_runtime_command("C++", &mut command, true).await?;

        let mut command = Command::new("ruby");
        command.arg(source("ruby.rb"));
        verify_runtime_command("Ruby", &mut command, true).await?;

        let rust_binary = runtime_executable(&workspace, "rust-smoke");
        let mut command = Command::new("rustc");
        command
            .arg("--edition=2021")
            .arg(source("rust.rs"))
            .arg("-o")
            .arg(&rust_binary);
        verify_runtime_command("Rust compiler", &mut command, false).await?;
        let mut command = Command::new(&rust_binary);
        verify_runtime_command("Rust", &mut command, true).await?;

        Ok::<(), String>(())
    }
    .await;

    let cleanup = fs::remove_dir_all(&workspace).map_err(|error| {
        format!(
            "Could not remove runtime smoke workspace: {}",
            io_error(&error)
        )
    });
    result?;
    cleanup?;
    Ok(())
}

async fn ensure_mise(bin_dir: &Path) -> Result<PathBuf, String> {
    let local_path = bin_dir.join(if cfg!(windows) { "mise.exe" } else { "mise" });
    if local_path.is_file()
        && std::process::Command::new(&local_path)
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
    {
        return Ok(local_path);
    }
    if std::process::Command::new("mise")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        return Ok(PathBuf::from("mise"));
    }

    let platform_asset = if cfg!(windows) && cfg!(target_arch = "x86_64") {
        "windows-x64.exe"
    } else if cfg!(target_os = "linux") && cfg!(target_arch = "x86_64") {
        "linux-x64"
    } else {
        return Err(
            "Automatic toolchain installation supports Windows and Linux x86_64 only".to_string(),
        );
    };
    let client = reqwest::Client::builder()
        .user_agent("MFEP-Toolchain-Installer")
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|error| format!("Could not create Mise download client: {}", error))?;
    let release: Value = client
        .get("https://api.github.com/repos/jdx/mise/releases/latest")
        .send()
        .await
        .map_err(|error| format!("Could not check the official Mise release: {}", error))?
        .error_for_status()
        .map_err(|error| format!("Could not check the official Mise release: {}", error))?
        .json()
        .await
        .map_err(|error| format!("Could not parse the official Mise release: {}", error))?;
    let tag = release["tag_name"]
        .as_str()
        .ok_or("The official Mise release did not contain a tag")?;
    let asset_name = format!("mise-{}-{}", tag, platform_asset);
    let asset = release["assets"]
        .as_array()
        .and_then(|assets| {
            assets
                .iter()
                .find(|asset| asset["name"].as_str() == Some(&asset_name))
        })
        .ok_or_else(|| {
            format!(
                "The official Mise release has no asset for {}",
                platform_asset
            )
        })?;
    let url = asset["browser_download_url"]
        .as_str()
        .ok_or("The official Mise release asset has no download URL")?;
    let digest = asset["digest"]
        .as_str()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .ok_or("The official Mise release asset has no SHA-256 digest")?;
    let bytes = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("Could not download Mise: {}", error))?
        .error_for_status()
        .map_err(|error| format!("Could not download Mise: {}", error))?
        .bytes()
        .await
        .map_err(|error| format!("Could not read the Mise download: {}", error))?;
    if bytes.len() > 100 * 1024 * 1024 {
        return Err("The Mise download exceeded the 100 MiB safety limit".to_string());
    }
    let actual_digest = format!("{:x}", Sha256::digest(&bytes));
    if actual_digest != digest {
        return Err("The downloaded Mise executable failed SHA-256 verification".to_string());
    }
    fs::write(&local_path, &bytes)
        .map_err(|error| format!("Could not save local Mise: {}", io_error(&error)))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&local_path, fs::Permissions::from_mode(0o755)).map_err(|error| {
            format!("Could not make local Mise executable: {}", io_error(&error))
        })?;
    }
    Ok(local_path)
}

pub fn is_supported_source_extension(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "py" | "js"
            | "mjs"
            | "cjs"
            | "ts"
            | "tsx"
            | "java"
            | "go"
            | "c"
            | "cc"
            | "cpp"
            | "cxx"
            | "rb"
            | "rs"
            | "hs"
            | "cs"
    )
}

fn is_disabled_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".disabled"))
}

fn read_json(path: &Path) -> Result<Value, String> {
    let raw = fs::read_to_string(path)
        .map_err(|error| format!("Could not read {}: {}", path.display(), io_error(&error)))?;
    let value: Value = serde_json::from_str(&raw)
        .map_err(|error| format!("Invalid JSON in {}: {}", path.display(), error))?;
    if !value.is_object() {
        return Err(format!("{} must contain a JSON object", path.display()));
    }
    Ok(value)
}

fn mod_metadata(module_root: &Path) -> Result<Value, String> {
    let path = module_root.join("cfg").join("metadata.json");
    if path.is_file() {
        read_json(&path)
    } else {
        Ok(json!({}))
    }
}

fn mod_deps(module_root: &Path) -> Result<Value, String> {
    let path = module_root.join("cfg").join("deps.json");
    if path.is_file() {
        read_json(&path)
    } else {
        Ok(json!({}))
    }
}

fn package_list(deps: &Value, language: &str) -> Result<Vec<String>, String> {
    let value = deps
        .get("packages")
        .and_then(|items| items.get(language))
        .or_else(|| {
            deps.get("dependencies")
                .and_then(|items| items.get(language))
        })
        .or_else(|| deps.get(language));
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let values = value.as_array().ok_or_else(|| {
        format!(
            "Module dependency list '{}' in deps.json must be an array",
            language
        )
    })?;
    values
        .iter()
        .map(|value| {
            value
                .as_str()
                .filter(|value| !value.trim().is_empty() && !value.starts_with('-'))
                .map(str::to_string)
                .ok_or_else(|| format!("Invalid '{}' package in deps.json", language))
        })
        .collect()
}

fn dep_list<'a>(value: &'a Value, names: &[&str], label: &str) -> Result<Vec<&'a str>, String> {
    let Some(value) = names.iter().find_map(|name| value.get(*name)) else {
        return Ok(Vec::new());
    };
    let values = value
        .as_array()
        .ok_or_else(|| format!("Module dependency field '{}' must be an array", label))?;
    values
        .iter()
        .map(|value| {
            value
                .as_str()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    format!(
                        "Module dependency field '{}' contains an invalid value",
                        label
                    )
                })
        })
        .collect()
}

fn module_local_path(root: &Path, value: &str, label: &str) -> Result<PathBuf, String> {
    let relative = Path::new(value);
    if relative.is_absolute()
        || relative.components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(format!("{} '{}' must stay inside the module", label, value));
    }
    Ok(root.join(relative))
}

fn rust_package_deps(deps: &Value) -> Result<Vec<(String, String)>, String> {
    let value = deps
        .get("packages")
        .and_then(|items| items.get("rust"))
        .or_else(|| deps.get("dependencies").and_then(|items| items.get("rust")))
        .or_else(|| deps.get("rust"));
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let mut packages = Vec::new();
    if let Some(items) = value.as_object() {
        for (name, version) in items {
            let version = version
                .as_str()
                .or_else(|| version.get("version").and_then(Value::as_str))
                .ok_or_else(|| format!("Rust dependency '{}' needs a version string", name))?;
            packages.push((name.clone(), version.to_string()));
        }
    } else if let Some(items) = value.as_array() {
        for item in items {
            let spec = item
                .as_str()
                .ok_or("Rust dependency list must contain strings")?;
            let (name, version) = spec
                .rsplit_once('@')
                .map_or((spec, "*"), |(name, version)| (name, version));
            packages.push((name.to_string(), version.to_string()));
        }
    } else {
        return Err("Rust dependencies in deps.json must be an object or array".to_string());
    }

    for (name, version) in &packages {
        if name.is_empty()
            || !name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
            || version.is_empty()
            || !version.chars().all(|ch| {
                ch.is_ascii_alphanumeric()
                    || matches!(
                        ch,
                        '.' | '-' | '_' | '+' | '*' | '^' | '~' | '>' | '<' | '='
                    )
            })
        {
            return Err(format!("Invalid Rust dependency '{}@{}'", name, version));
        }
    }
    Ok(packages)
}

fn merge_rust_dependencies(manifest: &str, deps: &[(String, String)]) -> String {
    if deps.is_empty() {
        return manifest.to_string();
    }
    let mut lines = manifest.lines().map(str::to_string).collect::<Vec<_>>();
    let start = lines
        .iter()
        .position(|line| line.trim() == "[dependencies]");
    let mut missing = deps
        .iter()
        .filter(|(name, _)| {
            !start.is_some_and(|start| {
                lines[start + 1..]
                    .iter()
                    .take_while(|line| !line.trim().starts_with('['))
                    .any(|line| {
                        line.split_once('=')
                            .is_some_and(|(key, _)| key.trim() == name)
                    })
            })
        })
        .map(|(name, version)| format!("{} = \"{}\"", name, version.replace('"', "\\\"")))
        .collect::<Vec<_>>();
    if missing.is_empty() {
        return manifest.to_string();
    }
    if let Some(start) = start {
        let end = (start + 1..lines.len())
            .find(|index| lines[*index].trim().starts_with('['))
            .unwrap_or(lines.len());
        lines.splice(end..end, missing);
    } else {
        if !lines.is_empty() && !lines.last().is_some_and(String::is_empty) {
            lines.push(String::new());
        }
        lines.push("[dependencies]".to_string());
        lines.append(&mut missing);
    }
    lines.join("\n") + "\n"
}

fn stage_module(root: &Path, stage: &Path) -> Result<(), String> {
    if stage.exists() {
        fs::remove_dir_all(stage).map_err(|error| io_error(&error))?;
    }
    fs::create_dir_all(stage).map_err(|error| io_error(&error))?;
    for source in collect_files_recursively(root).map_err(|error| io_error(&error))? {
        let relative = source
            .strip_prefix(root)
            .map_err(|error| error.to_string())?;
        let target = stage.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error(&error))?;
        }
        fs::copy(&source, &target).map_err(|error| {
            format!(
                "Could not stage Rust module file {}: {}",
                source.display(),
                io_error(&error)
            )
        })?;
    }
    Ok(())
}

pub fn find_directory_module_entry(module_dir: &Path) -> Result<Option<PathBuf>, String> {
    let src_dir = module_dir.join("src");
    if !src_dir.is_dir() {
        return Ok(None);
    }

    let metadata = mod_metadata(module_dir)?;
    if let Some(entry) = metadata["entrypoint"].as_str() {
        let relative = Path::new(entry);
        if relative.is_absolute()
            || relative
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err(format!(
                "Module entrypoint '{}' must stay inside the module",
                entry
            ));
        }
        let path = module_dir.join(relative);
        if !path.is_file()
            || !path.starts_with(&src_dir)
            || !path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(is_supported_source_extension)
        {
            return Err(format!(
                "Module entrypoint '{}' is missing or unsupported",
                entry
            ));
        }
        return Ok(Some(path));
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
    let module_name = module_name.strip_suffix(".disabled").unwrap_or(module_name);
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
                if matches!(
                    entry.file_name().to_str(),
                    Some(".git" | "target" | "obj" | ".vs")
                ) {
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

fn normalize_process_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    if let Some(path) = path.to_str() {
        if let Some(unc_path) = path.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{}", unc_path));
        }
        if let Some(drive_path) = path.strip_prefix(r"\\?\") {
            return PathBuf::from(drive_path);
        }
    }
    path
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

fn native_header_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "h" | "hh" | "hpp" | "hxx" | "inc" | "ipp" | "tpp"
            )
        })
}

fn native_library_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "a" | "lib" | "so" | "dylib"
            )
        })
}

fn native_shared_library_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "dll" | "so" | "dylib"
            )
        })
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

fn module_at(root: &Path, name: &str, disabled: bool) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if fs::symlink_metadata(&path).ok()?.file_type().is_symlink() {
            continue;
        }
        let marked = is_disabled_path(&path);
        if marked != disabled {
            continue;
        }
        if path.is_file() {
            let file_name = path.file_name()?.to_str()?;
            let source_name = if marked {
                file_name.strip_suffix(".disabled")?
            } else {
                file_name
            };
            let source = Path::new(source_name);
            let stem = source.file_stem()?.to_str()?;
            let ext = source.extension()?.to_str()?;
            if stem == name && is_supported_source_extension(ext) {
                return Some(path);
            }
        } else if path.is_dir() {
            let dir_name = path.file_name()?.to_str()?;
            let module_name = if marked {
                dir_name.strip_suffix(".disabled")?
            } else {
                dir_name
            };
            if module_name == name && path.join("src").is_dir() {
                return Some(path);
            }
        }
    }
    None
}

fn rename_module(path: &Path, enabled: bool) -> Result<PathBuf, String> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Invalid module path")?;
    let new_name = if enabled {
        file_name
            .strip_suffix(".disabled")
            .ok_or("Module is already enabled")?
            .to_string()
    } else {
        if file_name.ends_with(".disabled") {
            return Err("Module is already disabled".to_string());
        }
        format!("{}.disabled", file_name)
    };
    let new_path = path.with_file_name(new_name);
    if new_path.exists() {
        return Err(format!(
            "Cannot rename module; {} already exists",
            new_path.display()
        ));
    }
    fs::rename(path, &new_path)
        .map_err(|error| format!("Could not update module state: {}", io_error(&error)))?;
    Ok(new_path)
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
    pub stderr_task: Option<JoinHandle<()>>,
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

    pub fn catalog(&self, dir_path: &str) -> Vec<Value> {
        let root = Path::new(dir_path);
        let Ok(entries) = fs::read_dir(root) else {
            return Vec::new();
        };
        let mut mods = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink())
                || path.file_name().and_then(|name| name.to_str()) == Some("bin")
            {
                continue;
            }
            let disabled = is_disabled_path(&path);
            let mut issue = None;
            let (name, kind, ext) = if path.is_file() {
                let file_name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default();
                let source_name = if disabled {
                    let Some(name) = file_name.strip_suffix(".disabled") else {
                        continue;
                    };
                    name
                } else {
                    file_name
                };
                let source = Path::new(source_name);
                let (Some(stem), Some(ext)) = (source.file_stem(), source.extension()) else {
                    continue;
                };
                let (Some(stem), Some(ext)) = (stem.to_str(), ext.to_str()) else {
                    continue;
                };
                if !is_supported_source_extension(ext) {
                    continue;
                }
                (stem.to_string(), "simple", ext.to_ascii_lowercase())
            } else if path.is_dir() {
                let file_name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default();
                let name = if disabled {
                    let Some(name) = file_name.strip_suffix(".disabled") else {
                        continue;
                    };
                    name
                } else {
                    file_name
                };
                if !path.join("src").is_dir() {
                    continue;
                }
                let ext = match find_directory_module_entry(&path) {
                    Ok(Some(entry)) => entry
                        .extension()
                        .and_then(|value| value.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase(),
                    Ok(None) => continue,
                    Err(error) => {
                        issue = Some(error);
                        String::new()
                    }
                };
                (name.to_string(), "advanced", ext)
            } else {
                continue;
            };

            let advanced = kind == "advanced";
            let metadata = if advanced {
                mod_metadata(&path).unwrap_or_else(|error| {
                    issue = Some(error);
                    json!({})
                })
            } else {
                json!({
                    "name": name,
                    "version": "",
                    "author": "",
                    "description": ""
                })
            };
            let deps = if advanced {
                mod_deps(&path).unwrap_or_else(|error| {
                    issue = Some(error);
                    json!({})
                })
            } else {
                json!({})
            };
            let size = if path.is_file() {
                fs::metadata(&path)
                    .map(|meta| meta.len())
                    .unwrap_or_default()
            } else {
                collect_files_recursively(&path)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|file| fs::metadata(file).ok())
                    .map(|meta| meta.len())
                    .sum()
            };
            let configured = self.config["modules"][&name]["enabled"].as_bool() != Some(false);
            let enabled = !disabled && configured;
            let language = match ext.as_str() {
                "py" => "Python",
                "js" | "mjs" | "cjs" => "JavaScript",
                "ts" | "tsx" => "TypeScript",
                "java" => "Java",
                "hs" => "Haskell",
                "cs" => "C#",
                "go" => "Go",
                "c" => "C",
                "cc" | "cpp" | "cxx" => "C++",
                "rb" => "Ruby",
                "rs" => "Rust",
                _ => "Unknown",
            };
            let toolchain_status = env::var("MFEP_TOOLCHAIN_STATUS")
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .and_then(|status| status[&ext].as_bool())
                .or_else(|| toolchain_for_extension(&ext).map(toolchain_is_available))
                .unwrap_or(false);
            mods.push(json!({
                "name": name,
                "kind": kind,
                "language": language,
                "extension": ext,
                "toolchain_available": toolchain_status,
                "size_bytes": size,
                "enabled": enabled,
                "disabled_marker": disabled,
                "running": self.modules.contains_key(&name),
                "metadata": metadata,
                "deps": deps,
                "error": issue
            }));
        }
        mods.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
        mods
    }

    pub async fn toggle_module(
        &mut self,
        dir_path: &str,
        name: &str,
        enabled: bool,
    ) -> Result<Value, String> {
        let root = Path::new(dir_path);
        let runtime_path = module_at(root, name, enabled)
            .or_else(|| enabled.then(|| module_at(root, name, false)).flatten())
            .ok_or_else(|| format!("Module '{}' not found", name))?;
        let current_disabled = is_disabled_path(&runtime_path);
        let rename_marker = current_disabled != !enabled;
        if !enabled {
            self.stop_module(name).await;
        }

        let roots = env::var_os("MFEP_MOD_SOURCE_DIRS")
            .map(|value| env::split_paths(&value).collect::<Vec<_>>())
            .unwrap_or_default();
        let runtime_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let source_path = roots.iter().rev().find_map(|source_root| {
            let source_root = fs::canonicalize(source_root).unwrap_or_else(|_| source_root.clone());
            (source_root != runtime_root)
                .then(|| module_at(&source_root, name, current_disabled))
                .flatten()
        });
        let mut changed = Vec::new();
        if rename_marker && let Some(source_path) = source_path {
            match rename_module(&source_path, enabled) {
                Ok(new_path) => changed.push((source_path, new_path)),
                Err(error) => return Err(error),
            }
        }
        if rename_marker {
            match rename_module(&runtime_path, enabled) {
                Ok(new_path) => changed.push((runtime_path, new_path)),
                Err(error) => {
                    for (old_path, new_path) in changed.into_iter().rev() {
                        let _ = fs::rename(new_path, old_path);
                    }
                    return Err(error);
                }
            }
        }

        let verification = self.boot_and_verify_all(dir_path).await;
        Ok(json!({
            "module": name,
            "enabled": enabled,
            "verification": verification,
            "running": self.modules.contains_key(name)
        }))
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
                        && !is_disabled_path(&module_path)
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
                if is_disabled_path(&module_path) {
                    continue;
                }
                if module_path.is_file() {
                    let Some(stem) = module_path.file_stem().and_then(|stem| stem.to_str()) else {
                        continue;
                    };
                    let ext = module_path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .unwrap_or_default()
                        .to_string();
                    if ext.eq_ignore_ascii_case("rs") && is_reserved_builtin_module(stem) {
                        continue;
                    }
                    if !is_launchable_module_file(&module_path, &ext) {
                        continue;
                    }
                    if directory_module_names.contains(stem) {
                        continue;
                    }
                    module_sources.push((stem.to_string(), module_path, ext));
                } else if module_path.is_dir()
                    && module_path.file_name().and_then(|name| name.to_str()) != Some("bin")
                    && !is_disabled_path(&module_path)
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
                    if !occupied_names.contains(name)
                        && is_launchable_module_file(&binary_path, &ext)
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
                let is_optional_builtin_binary = ext.is_empty() || ext.eq_ignore_ascii_case("exe");
                if is_reserved_builtin_module(&name) && !is_optional_builtin_binary {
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
                                self.stop_module(&name).await;
                                results.push((name, false, format!("Health error: {}", e)));
                            }
                            Err(_) => {
                                self.stop_module(&name).await;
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

    pub async fn spawn_module(
        &mut self,
        name: &str,
        path: &Path,
        ext: &str,
    ) -> Result<u32, String> {
        let policy = self.policy_from_config(name);
        self.policies.insert(name.to_string(), policy.clone());

        let source_path =
            normalize_process_path(fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()));
        let module_root = module_root_for_source(&source_path);
        let directory_module = source_is_in_module_src(&source_path);
        let mod_cfg = &self.config["modules"][name];
        let bind_ip = mod_cfg["bind_ip"]
            .as_str()
            .unwrap_or("127.0.0.1")
            .to_string();
        let kernel_cfg = &self.config["kernel"];
        let kernel_host = kernel_cfg["host"].as_str().unwrap_or("127.0.0.1");
        let kernel_port = kernel_cfg["port"].as_u64().unwrap_or(19090);
        let local_port = mod_cfg["local_port"].as_u64().map(|p| p as u16);

        let normalized_ext = ext.to_ascii_lowercase();
        let deps = mod_deps(&module_root)?;
        let mut package_env = Vec::new();
        for language in ["python", "javascript", "ruby"] {
            let packages = package_list(&deps, language)?;
            if packages.is_empty() {
                continue;
            }
            let install_dir = Path::new(&self.data_dir)
                .join("mod_dependencies")
                .join(name)
                .join(language);
            install_runtime_dependency_group(language, &packages, &install_dir).await?;
            match language {
                "python" => {
                    package_env.push(("PYTHONPATH", prepend_env_path("PYTHONPATH", &install_dir)?))
                }
                "javascript" => package_env.push((
                    "NODE_PATH",
                    prepend_env_path("NODE_PATH", &install_dir.join("node_modules"))?,
                )),
                "ruby" => {
                    package_env.push(("GEM_HOME", install_dir.as_os_str().to_os_string()));
                    package_env.push(("GEM_PATH", prepend_env_path("GEM_PATH", &install_dir)?));
                    package_env.push(("PATH", prepend_env_path("PATH", &install_dir.join("bin"))?));
                }
                _ => {}
            }
        }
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
            "ts" | "tsx" => self.build_typescript_module(name, &source_path).await?,
            "java" => self.build_java_module(name, &source_path).await?,
            "go" => self.build_go_module(name, &source_path).await?,
            "rs" => self.build_rust_module(name, &source_path).await?,
            "hs" => self.build_haskell_module(name, &source_path).await?,
            "cs" => self.build_csharp_module(name, &source_path).await?,
            "c" | "cc" | "cpp" | "cxx" => {
                self.build_native_module(name, &source_path, normalized_ext.as_str())
                    .await?
            }
            "rb" => {
                let mut c = Command::new("ruby");
                c.arg(&source_path);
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
        for (key, value) in package_env {
            cmd.env(key, value);
        }

        if name == "update" {
            let main_executable = env::current_exe()
                .map_err(|error| format!("Could not locate MFEP executable: {}", error))?;
            let main_args = serde_json::to_string(&env::args().skip(1).collect::<Vec<_>>())
                .map_err(|error| format!("Could not encode MFEP startup arguments: {}", error))?;
            cmd.env("MFEP_MAIN_EXE", main_executable)
                .env("MFEP_MAIN_PID", std::process::id().to_string())
                .env("MFEP_MAIN_ARGS", main_args);
        }

        if directory_module {
            cmd.env("MOD_SRC_DIR", module_root.join("src"))
                .current_dir(&module_root);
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
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Spawn error {}: {}", name, io_error(&e)))?;

        let pid = child.id().unwrap_or(0);
        let stdin = child.stdin.take().ok_or("No stdin")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("No stdout")?);
        let stderr = child.stderr.take().ok_or("No stderr")?;
        let mod_name = name.to_string();
        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                eprintln!("[MOD {}] {}", mod_name, line);
            }
        });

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
            stderr_task: Some(stderr_task),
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
                                let payload: Value =
                                    serde_json::from_str(&line).unwrap_or(json!({}));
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

    async fn build_haskell_module(&self, name: &str, source_path: &Path) -> Result<Command, String> {
        let module_root = module_root_for_source(source_path);
        let source_dir = if source_is_in_module_src(source_path) { module_root.join("src") } else { module_root.clone() };
        let sources = source_files_in(&source_dir, "hs")?;
        if sources.is_empty() { return Err(format!("Haskell module '{}' has no .hs source files", name)); }
        let build_dir = Path::new(&self.data_dir).join("mod_build").join(name);
        fs::create_dir_all(&build_dir).map_err(|error| io_error(&error))?;
        let mut inputs = sources.clone();
        let deps_file = module_root.join("cfg").join("deps.json");
        if deps_file.is_file() { inputs.push(deps_file); }
        let fingerprint = build_fingerprint(name, "haskell", &module_root, &inputs)?;
        let executable = build_dir.join(if cfg!(windows) { format!("{}.exe", name) } else { name.to_string() });
        if !is_cached_build(&executable, &fingerprint) {
            let mut build = Command::new("ghc");
            build.arg("-outputdir").arg(build_dir.join("obj")).arg("-o").arg(&executable).args(&sources);
            if module_root.join("lib").is_dir() { build.arg("-i").arg(module_root.join("lib")); }
            let output = build.output().await.map_err(|error| format!("Could not start GHC: {}", error))?;
            if !output.status.success() { return Err(format!("Haskell compilation failed: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))); }
            save_build_fingerprint(&executable, &fingerprint)?;
        }
        Ok(Command::new(executable))
    }

    async fn build_csharp_module(&self, name: &str, source_path: &Path) -> Result<Command, String> {
        let module_root = module_root_for_source(source_path);
        let source_dir = if source_is_in_module_src(source_path) { module_root.join("src") } else { module_root.clone() };
        let sources = source_files_in(&source_dir, "cs")?;
        if sources.is_empty() { return Err(format!("C# module '{}' has no .cs source files", name)); }
        let build_dir = Path::new(&self.data_dir).join("mod_build").join(name);
        fs::create_dir_all(&build_dir).map_err(|error| io_error(&error))?;
        let mut inputs = sources.clone();
        let deps_file = module_root.join("cfg").join("deps.json");
        if deps_file.is_file() { inputs.push(deps_file); }
        let fingerprint = build_fingerprint(name, "csharp", &module_root, &inputs)?;
        let project = build_dir.join(format!("{}.csproj", name));
        let dll = build_dir.join("bin").join("Release").join(format!("{}.dll", name));
        if !is_cached_build(&dll, &fingerprint) {
            let include = sources.iter().map(|path| format!("<Compile Include=\"{}\" />", path.display())).collect::<Vec<_>>().join("");
            let project_xml = format!("<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net8.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings><EnableDefaultCompileItems>false</EnableDefaultCompileItems></PropertyGroup><ItemGroup>{}</ItemGroup></Project>", include);
            fs::write(&project, project_xml).map_err(|error| io_error(&error))?;
            let output = Command::new("dotnet").args(["build", project.to_str().unwrap_or_default(), "-c", "Release", "-o"]).arg(build_dir.join("bin").join("Release")).output().await.map_err(|error| format!("Could not start dotnet: {}", error))?;
            if !output.status.success() { return Err(format!("C# compilation failed: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))); }
            save_build_fingerprint(&dll, &fingerprint)?;
        }
        let mut command = Command::new("dotnet");
        command.arg(dll);
        Ok(command)
    }

    async fn build_go_module(&self, name: &str, source_path: &Path) -> Result<Command, String> {
        let module_root = module_root_for_source(source_path);
        let directory_module = source_is_in_module_src(source_path);
        let build_dir = Path::new(&self.data_dir).join("mod_build").join(name);
        fs::create_dir_all(&build_dir).map_err(|error| io_error(&error))?;
        let deps = mod_deps(&module_root)?;
        let packages = package_list(&deps, "go")?;
        let mut build_root = module_root.clone();
        if !packages.is_empty() {
            let install_dir = Path::new(&self.data_dir)
                .join("mod_dependencies")
                .join(name)
                .join("go");
            fs::create_dir_all(&install_dir).map_err(|error| io_error(&error))?;
            let mut hasher = Sha256::new();
            hasher.update(serde_json::to_vec(&packages).unwrap_or_default());
            if let Ok(manifest) = fs::read(module_root.join("go.mod")) {
                hasher.update(manifest);
            }
            let fingerprint = format!("{:x}", hasher.finalize());
            let marker = install_dir.join(".mfep-dependencies-sha256");
            let stage = build_dir.join("source");
            stage_module(&module_root, &stage)?;
            let staged_manifest = stage.join("go.mod");
            let cache_manifest = install_dir.join("go.mod");
            let cached = cache_manifest.is_file()
                && fs::read_to_string(&marker).is_ok_and(|value| value == fingerprint);
            if cached && cache_manifest.is_file() {
                fs::copy(&cache_manifest, &staged_manifest).map_err(|error| io_error(&error))?;
                let cache_sum = install_dir.join("go.sum");
                if cache_sum.is_file() {
                    fs::copy(cache_sum, stage.join("go.sum")).map_err(|error| io_error(&error))?;
                }
            } else if !staged_manifest.is_file() {
                let module_name = name
                    .chars()
                    .map(|ch| {
                        if ch.is_ascii_alphanumeric() || ch == '-' {
                            ch
                        } else {
                            '-'
                        }
                    })
                    .collect::<String>();
                fs::write(
                    &staged_manifest,
                    format!("module mfep.local/{}\n\ngo 1.21\n", module_name),
                )
                .map_err(|error| io_error(&error))?;
            }
            if !cached {
                let output = Command::new("go")
                    .arg("get")
                    .args(&packages)
                    .current_dir(&stage)
                    .output()
                    .await
                    .map_err(|error| {
                        format!(
                            "Could not start Go dependency install: {}",
                            io_error(&error)
                        )
                    })?;
                if !output.status.success() {
                    return Err(format!(
                        "Go dependency install failed: {}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    ));
                }
                fs::copy(&staged_manifest, &cache_manifest).map_err(|error| io_error(&error))?;
                let staged_sum = stage.join("go.sum");
                if staged_sum.is_file() {
                    fs::copy(staged_sum, install_dir.join("go.sum"))
                        .map_err(|error| io_error(&error))?;
                }
                fs::write(&marker, fingerprint).map_err(|error| {
                    format!("Could not save Go dependency state: {}", io_error(&error))
                })?;
            }
            build_root = stage;
        }
        let source_dir = if directory_module {
            build_root.join("src")
        } else {
            build_root.clone()
        };
        let mut sources = source_files_in(&source_dir, "go")?
            .into_iter()
            .filter(|path| {
                path.parent() == Some(source_dir.as_path())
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
        let deps_file = module_root.join("cfg").join("deps.json");
        if deps_file.is_file() {
            inputs.push(deps_file);
        }
        let fingerprint = build_fingerprint(name, "go", &module_root, &inputs)?;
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
                .current_dir(&build_root);
            if directory_module && build_root.join("go.mod").is_file() {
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

    async fn build_rust_module(&self, name: &str, source_path: &Path) -> Result<Command, String> {
        let module_root = module_root_for_source(source_path);
        let build_dir = Path::new(&self.data_dir).join("mod_build").join(name);
        fs::create_dir_all(&build_dir).map_err(|error| io_error(&error))?;
        let deps = mod_deps(&module_root)?;
        let rust_deps = rust_package_deps(&deps)?;
        let original_manifest = module_root.join("Cargo.toml");
        let mut manifest_path = original_manifest.clone();
        let mut cargo_root = module_root.clone();

        if !rust_deps.is_empty() {
            let stage = build_dir.join("source");
            stage_module(&module_root, &stage)?;
            let source_is_in_src = source_is_in_module_src(source_path);
            if !original_manifest.is_file() {
                let src = stage.join("src");
                fs::create_dir_all(&src).map_err(|error| io_error(&error))?;
                if !source_is_in_src {
                    for source in source_files_in(&module_root, "rs")? {
                        if source.parent() != Some(module_root.as_path()) {
                            continue;
                        }
                        let dest = src.join(source.file_name().ok_or("Invalid Rust source path")?);
                        fs::copy(source, dest).map_err(|error| io_error(&error))?;
                    }
                }
                let package_name = name
                    .chars()
                    .map(|ch| {
                        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                            ch
                        } else {
                            '-'
                        }
                    })
                    .collect::<String>();
                fs::write(
                    stage.join("Cargo.toml"),
                    format!(
                        "[package]\nname = \"{}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
                        package_name
                    ),
                )
                .map_err(|error| io_error(&error))?;
            }
            manifest_path = stage.join("Cargo.toml");
            let raw = fs::read_to_string(&manifest_path).map_err(|error| io_error(&error))?;
            fs::write(&manifest_path, merge_rust_dependencies(&raw, &rust_deps))
                .map_err(|error| io_error(&error))?;
            cargo_root = stage;
        }

        if manifest_path.is_file() {
            let metadata = Command::new("cargo")
                .args(["metadata", "--format-version", "1", "--no-deps"])
                .arg("--manifest-path")
                .arg(&manifest_path)
                .current_dir(&cargo_root)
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
                    .current_dir(&cargo_root)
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
        let directory_module = source_is_in_module_src(source_path);
        let source_dir = if directory_module {
            module_root.join("src")
        } else {
            source_path
                .parent()
                .ok_or("Module source has no parent directory")?
                .to_path_buf()
        };
        let build_dir = Path::new(&self.data_dir).join("mod_build").join(name);
        fs::create_dir_all(&build_dir).map_err(|error| io_error(&error))?;
        let executable = build_dir.join(if cfg!(windows) {
            format!("{}.exe", name)
        } else {
            name.to_string()
        });
        let is_cpp = matches!(ext, "cpp" | "cc" | "cxx");
        let system_compiler = if is_cpp { "g++" } else { "gcc" };
        let mise_compiler = if is_cpp { "clang++" } else { "clang" };
        let compiler = if program_available(system_compiler) {
            system_compiler
        } else {
            mise_compiler
        };
        let mut sources = if directory_module {
            collect_files_recursively(&source_dir)
                .map_err(|error| io_error(&error))?
                .into_iter()
                .filter(|candidate| {
                    candidate
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| {
                            if is_cpp {
                                matches!(ext.to_ascii_lowercase().as_str(), "cpp" | "cc" | "cxx")
                            } else {
                                ext.eq_ignore_ascii_case("c")
                            }
                        })
                })
                .collect::<Vec<_>>()
        } else {
            vec![source_path.to_path_buf()]
        };
        sources.sort();
        if sources.is_empty() {
            return Err(format!("Native module '{}' has no source files", name));
        }

        let module_files = if directory_module {
            collect_files_recursively(&module_root).map_err(|error| io_error(&error))?
        } else {
            fs::read_dir(&source_dir)
                .map_err(|error| io_error(&error))?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| io_error(&error))?
        };
        let headers = module_files
            .iter()
            .filter(|path| path.is_file() && native_header_path(path))
            .cloned()
            .collect::<Vec<_>>();
        let library_dir = module_root.join("lib");
        let library_files = if directory_module && library_dir.is_dir() {
            module_files
                .iter()
                .filter(|path| path.starts_with(&library_dir))
                .cloned()
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let libraries = library_files
            .iter()
            .filter(|path| native_library_path(path))
            .cloned()
            .collect::<Vec<_>>();
        let deps = mod_deps(&module_root)?;
        let native_deps = deps.get("native").unwrap_or(&deps);
        let extra_includes = dep_list(native_deps, &["include", "includes"], "native.include")?
            .into_iter()
            .map(|value| module_local_path(&module_root, value, "Include path"))
            .collect::<Result<Vec<_>, _>>()?;
        let extra_links = dep_list(native_deps, &["link", "libraries"], "native.link")?;
        let pkg_config = dep_list(native_deps, &["pkg_config"], "native.pkg_config")?;
        for path in &extra_includes {
            if !path.is_dir() {
                return Err(format!(
                    "Native include directory {} is missing",
                    path.display()
                ));
            }
        }
        let mut runtime_library_dirs = library_files
            .iter()
            .filter(|path| native_shared_library_path(path))
            .filter_map(|path| path.parent().map(Path::to_path_buf))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        runtime_library_dirs.sort();

        let mut inputs = if directory_module {
            module_files
                .iter()
                .filter(|path| {
                    path.extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| {
                            matches!(
                                ext.to_ascii_lowercase().as_str(),
                                "c" | "cc" | "cpp" | "cxx"
                            )
                        })
                        || native_header_path(path)
                })
                .cloned()
                .collect::<Vec<_>>()
        } else {
            vec![source_path.to_path_buf()]
        };
        inputs.extend(sources.iter().cloned());
        inputs.extend(headers);
        inputs.extend(library_files);
        let deps_file = module_root.join("cfg").join("deps.json");
        if deps_file.is_file() {
            inputs.push(deps_file);
        }
        let fingerprint = build_fingerprint(name, ext, &module_root, &inputs)?;

        if is_cached_build(&executable, &fingerprint) {
            return Ok(Command::new(executable));
        }

        let mut build = Command::new(compiler);
        let mut include_dirs = vec![module_root.clone(), source_dir.clone()];
        include_dirs.extend(extra_includes);
        for directory in ["include", "src"] {
            let directory = module_root.join(directory);
            if directory.is_dir() {
                include_dirs.push(directory);
            }
        }
        include_dirs.extend(
            inputs
                .iter()
                .filter(|path| native_header_path(path))
                .filter_map(|path| path.parent().map(Path::to_path_buf)),
        );
        include_dirs.sort();
        include_dirs.dedup();
        for include_dir in include_dirs {
            build.arg("-I").arg(include_dir);
        }
        if cfg!(windows)
            && matches!(compiler, "gcc" | "g++")
            && program_available("ld.bfd.exe")
        {
            build.arg("-fuse-ld=bfd");
        }
        if executable.is_file() {
            fs::remove_file(&executable).map_err(|error| {
                format!(
                    "Could not replace the previous native build {}: {}",
                    executable.display(),
                    io_error(&error)
                )
            })?;
        }
        build.args(&sources).args(&libraries);
        for link in extra_links {
            let local = module_local_path(&module_root, link, "Library path")?;
            if local.is_file() {
                build.arg(local);
            } else {
                let name = link.strip_prefix("-l").unwrap_or(link);
                if name.is_empty()
                    || !name
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
                {
                    return Err(format!("Invalid native library name '{}'", link));
                }
                build.arg(format!("-l{}", name));
            }
        }
        if !pkg_config.is_empty() {
            let output = Command::new("pkg-config")
                .arg("--cflags")
                .arg("--libs")
                .args(&pkg_config)
                .output()
                .await
                .map_err(|error| format!("Could not start pkg-config: {}", io_error(&error)))?;
            if !output.status.success() {
                return Err(format!(
                    "pkg-config dependency lookup failed: {}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            build.args(String::from_utf8_lossy(&output.stdout).split_whitespace());
        }
        build.arg("-o").arg(&executable);
        let output = build
            .output()
            .await
            .map_err(|error| format!("Could not start {} compiler: {}", compiler, error))?;
        if !output.status.success() {
            return Err(format!(
                "{} compilation failed for sources [{}]: {}{}",
                compiler,
                sources
                    .iter()
                    .map(|source| source.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        save_build_fingerprint(&executable, &fingerprint)?;
        let mut command = Command::new(executable);
        if !runtime_library_dirs.is_empty() {
            let variable = if cfg!(windows) {
                "PATH"
            } else if cfg!(target_os = "macos") {
                "DYLD_LIBRARY_PATH"
            } else {
                "LD_LIBRARY_PATH"
            };
            let mut paths = runtime_library_dirs;
            paths.extend(env::split_paths(&env::var_os(variable).unwrap_or_default()));
            let paths = env::join_paths(paths).map_err(|error| {
                format!("Could not prepare native library search path: {}", error)
            })?;
            command.env(variable, paths);
        }
        Ok(command)
    }

    async fn build_typescript_module(
        &self,
        name: &str,
        source_path: &Path,
    ) -> Result<Command, String> {
        let module_root = module_root_for_source(source_path);
        let directory_module = source_is_in_module_src(source_path);
        let source_dir = if directory_module {
            module_root.join("src")
        } else {
            source_path
                .parent()
                .ok_or("TypeScript module has no source directory")?
                .to_path_buf()
        };
        let mut sources = ["ts", "tsx"]
            .into_iter()
            .map(|ext| source_files_in(&source_dir, ext))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flatten()
            .filter(|path| directory_module || path == source_path)
            .collect::<Vec<_>>();
        sources.sort();
        sources.dedup();
        if sources.is_empty() {
            return Err(format!("TypeScript module '{}' has no source files", name));
        }

        let build_dir = Path::new(&self.data_dir)
            .join("mod_build")
            .join(name)
            .join("typescript");
        let mut relative = source_path
            .strip_prefix(&source_dir)
            .map_err(|error| format!("Could not resolve TypeScript entry file: {}", error))?
            .to_path_buf();
        relative.set_extension("js");
        let executable = build_dir.join(relative);
        let mut inputs = sources.clone();
        for file in [
            module_root.join("cfg").join("deps.json"),
            module_root.join("tsconfig.json"),
            module_root.join("package.json"),
        ] {
            if file.is_file() {
                inputs.push(file);
            }
        }
        let fingerprint = build_fingerprint(name, "typescript", &module_root, &inputs)?;

        if !is_cached_build(&executable, &fingerprint) {
            if build_dir.exists() {
                fs::remove_dir_all(&build_dir).map_err(|error| io_error(&error))?;
            }
            fs::create_dir_all(&build_dir).map_err(|error| io_error(&error))?;
            let deps_dir = Path::new(&self.data_dir)
                .join("mod_dependencies")
                .join(name)
                .join("javascript")
                .join("node_modules");
            let mut build = if let Some(cli) = env::var_os("MFEP_TYPESCRIPT_CLI") {
                let mut command = Command::new("node");
                command.arg(cli);
                command
            } else {
                Command::new("tsc")
            };
            build
                .args([
                    "--target",
                    "ES2022",
                    "--module",
                    "commonjs",
                    "--moduleResolution",
                    "node",
                    "--jsx",
                    "react-jsx",
                    "--skipLibCheck",
                    "--esModuleInterop",
                    "--rootDir",
                ])
                .arg(&source_dir)
                .arg("--outDir")
                .arg(&build_dir);
            if deps_dir.is_dir() {
                build.arg("--baseUrl").arg(&deps_dir);
            }
            build.args(&sources).current_dir(&module_root);
            let output = build.output().await.map_err(|error| {
                format!("Could not start TypeScript compiler: {}", io_error(&error))
            })?;
            if !output.status.success() {
                return Err(format!(
                    "TypeScript compilation failed: {}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            if !executable.is_file() {
                return Err(format!(
                    "TypeScript compiler did not create the expected entry file {}",
                    executable.display()
                ));
            }
            save_build_fingerprint(&executable, &fingerprint)?;
        }

        let mut command = Command::new("node");
        command.arg(executable);
        Ok(command)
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

        let deps = mod_deps(&module_root)?;
        let java_deps = deps.get("java").unwrap_or(&Value::Null);
        let classpath = dep_list(java_deps, &["classpath"], "java.classpath")?
            .into_iter()
            .map(|value| module_local_path(&module_root, value, "Java classpath path"))
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(path) = classpath.iter().find(|path| !path.exists()) {
            return Err(format!(
                "Java classpath entry {} is missing",
                path.display()
            ));
        }
        let source = fs::read_to_string(source_path)
            .map_err(|error| format!("Could not read Java entry file: {}", error))?;
        let mut inputs = sources.clone();
        let deps_file = module_root.join("cfg").join("deps.json");
        if deps_file.is_file() {
            inputs.push(deps_file);
        }
        inputs.extend(classpath.iter().filter(|path| path.is_file()).cloned());
        let fingerprint = build_fingerprint(name, "java", &module_root, &inputs)?;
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
            let mut build = Command::new("javac");
            if !classpath.is_empty() {
                let classpath = env::join_paths(&classpath)
                    .map_err(|error| format!("Could not prepare Java classpath: {}", error))?;
                build.arg("-classpath").arg(classpath);
            }
            let output = build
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
        let mut runtime_classpath = vec![output_dir];
        runtime_classpath.extend(classpath);
        let runtime_classpath = env::join_paths(runtime_classpath)
            .map_err(|error| format!("Could not prepare Java runtime classpath: {}", error))?;
        command
            .arg("-cp")
            .arg(runtime_classpath)
            .arg(qualified_class);
        Ok(command)
    }

    pub async fn reboot_module(&mut self, name: &str) -> Result<Value, String> {
        let (path_str, ext_str) = if let Some(old_arc) = self.modules.remove(name) {
            let mut old = old_arc.lock().await;
            Self::stop_process(&mut old).await;
            (old.path.clone(), old.ext.clone())
        } else {
            return Err(format!("Module '{}' not found for reboot", name));
        };

        let new_pid = self
            .spawn_module(name, Path::new(&path_str), &ext_str)
            .await?;
        let ping = json!({ "cmd": "__health__" });
        let health = match timeout(Duration::from_secs(3), self.dispatch(name, &ping)).await {
            Ok(Ok(health)) => health,
            Ok(Err(error)) => {
                self.stop_module(name).await;
                return Err(format!("Health check after reboot failed: {}", error));
            }
            Err(_) => {
                self.stop_module(name).await;
                return Err("Health timeout after reboot".to_string());
            }
        };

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

    async fn stop_module(&mut self, name: &str) {
        if let Some(proc_arc) = self.modules.remove(name) {
            let mut module = proc_arc.lock().await;
            Self::stop_process(&mut module).await;
        }
    }

    async fn stop_process(module: &mut ModuleProcess) {
        if let Some(task) = module.port_task.take() {
            task.abort();
        }
        let _ = module
            .stdin
            .write_all(b"{\"cmd\":\"__shutdown__\"}\n")
            .await;
        let _ = module.stdin.flush().await;
        if !matches!(
            timeout(Duration::from_millis(500), module.child.wait()).await,
            Ok(Ok(_))
        ) {
            let _ = module.child.kill().await;
            let _ = module.child.wait().await;
        }
        if let Some(task) = module.stderr_task.take() {
            task.abort();
        }
    }

    async fn dispatch_arc(
        proc_arc: &Arc<Mutex<ModuleProcess>>,
        payload: &Value,
    ) -> Result<Value, String> {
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
            Self::stop_process(&mut m).await;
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
        ModuleManager, TOOLCHAINS, build_fingerprint, build_stamp_path,
        ensure_runtime_dependencies_config, find_directory_module_entry,
        is_supported_source_extension, native_header_path, native_library_path,
        normalize_process_path, program_available, read_runtime_dependencies, ruby_gem_spec, timeout,
        toolchain_for_extension, validate_runtime_project_config,
    };
    use serde_json::json;
    use std::collections::HashSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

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
    fn recognizes_supported_plugin_languages_and_rejects_removed_languages() {
        for extension in [
            "py", "js", "mjs", "cjs", "ts", "tsx", "java", "go", "c", "cc", "cpp", "cxx", "rb",
            "rs", "hs", "cs",
        ] {
            assert!(is_supported_source_extension(extension), "{extension}");
            assert!(
                toolchain_for_extension(extension).is_some(),
                "{extension} has no toolchain"
            );
        }
        for extension in ["lua"] {
            assert!(!is_supported_source_extension(extension), "{extension}");
            assert!(toolchain_for_extension(extension).is_none(), "{extension}");
        }
        assert!(!is_supported_source_extension("md"));
    }

    #[tokio::test]
    async fn ignores_disabled_mods_and_lists_their_metadata() {
        let root = std::env::temp_dir().join(format!(
            "mfep-disabled-mod-test-{}",
            std::process::id()
        ));
        let modules = root.join("mods");
        let advanced = modules.join("example.disabled");
        fs::create_dir_all(advanced.join("src")).unwrap();
        fs::create_dir_all(advanced.join("cfg")).unwrap();
        fs::write(modules.join("simple.py.disabled"), "not executable").unwrap();
        fs::write(
            advanced.join("src").join("main.py"),
            "print('not executable')",
        )
        .unwrap();
        fs::write(
            advanced.join("cfg").join("metadata.json"),
            r#"{"name":"example","version":"2.1.0","author":"Test","description":"Disabled sample","entrypoint":"src/main.py"}"#,
        )
        .unwrap();
        fs::write(
            advanced.join("cfg").join("deps.json"),
            r#"{"packages":{"python":["requests==2.32.3"]}}"#,
        )
        .unwrap();

        let mut manager = ModuleManager::new("", "", json!({}));
        assert!(manager.boot_and_verify_all(modules.to_str().unwrap()).await.is_empty());
        let catalog = manager.catalog(modules.to_str().unwrap());
        assert_eq!(catalog.len(), 2);
        let advanced_item = catalog.iter().find(|item| item["name"] == "example").unwrap();
        assert_eq!(advanced_item["kind"], "advanced");
        assert_eq!(advanced_item["enabled"], false);
        assert_eq!(advanced_item["metadata"]["version"], "2.1.0");
        assert_eq!(advanced_item["deps"]["packages"]["python"][0], "requests==2.32.3");

        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn toggles_a_simple_module_and_stops_it_when_disabled() {
        if !program_available(if cfg!(windows) { "python" } else { "python3" }) {
            eprintln!("Skipping mod toggle test because Python is not installed");
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "mfep-toggle-mod-test-{}",
            std::process::id()
        ));
        let modules = root.join("mods");
        fs::create_dir_all(&modules).unwrap();
        let disabled = modules.join("sample.py.disabled");
        fs::write(
            &disabled,
            r#"import sys
for _ in sys.stdin:
 print('{"status":"ready","module":"sample"}', flush=True)
"#,
        )
        .unwrap();
        let mut manager = ModuleManager::new(
            "",
            root.join("data").to_str().unwrap(),
            json!({"kernel": {"default_policy": {}}, "modules": {}}),
        );

        let enabled = manager
            .toggle_module(modules.to_str().unwrap(), "sample", true)
            .await
            .unwrap();
        assert_eq!(enabled["running"], true);
        assert!(modules.join("sample.py").is_file());
        assert!(!disabled.exists());

        let disabled_result = manager
            .toggle_module(modules.to_str().unwrap(), "sample", false)
            .await
            .unwrap();
        assert_eq!(disabled_result["running"], false);
        assert!(disabled.is_file());
        assert!(!modules.join("sample.py").exists());
        manager.shutdown_all().await;
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn skips_optional_builtin_sources_when_binaries_are_not_packaged() {
        let root = std::env::temp_dir().join(format!(
            "mfep-optional-builtins-test-{}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        for name in ["cache", "log", "update"] {
            fs::write(
                root.join(format!("{name}.rs")),
                "not compiled into the kernel",
            )
            .unwrap();
        }

        let mut manager = ModuleManager::new("", "", json!({}));
        let results = manager.boot_and_verify_all(root.to_str().unwrap()).await;

        assert!(results.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn provisions_all_remaining_toolchain_families() {
        let configured_tools = TOOLCHAINS
            .iter()
            .map(|toolchain| toolchain.tool)
            .collect::<HashSet<_>>();
        assert_eq!(
            configured_tools,
            HashSet::from([
                "python", "node", "java", "go", "clang", "ruby", "rust", "ghc", "dotnet"
            ])
        );
    }

    #[test]
    fn runtime_project_covers_every_supported_language() {
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("backend/mod/runtime");
        let config_path = project.join("mise.toml");
        let config = fs::read_to_string(&config_path).unwrap();
        validate_runtime_project_config(&config_path).unwrap();
        let smoke = project.join("smoke");
        let tools = [
            "python =", "node =", "java =", "go =", "clang =", "ruby =", "rust =", "ghc =", "dotnet =",
        ];
        for tool in tools {
            assert!(config.contains(tool), "missing runtime config for {tool}");
        }
        for removed_tool in ["lua ="] {
            assert!(
                !config.contains(removed_tool),
                "unexpected runtime config for {removed_tool}"
            );
        }
        for fixture in [
            "python.py",
            "javascript.js",
            "java/Main.java",
            "go/main.go",
            "c/main.c",
            "cpp/main.cpp",
            "ruby.rb",
            "rust.rs",
        ] {
            assert!(
                smoke.join(fixture).is_file(),
                "missing smoke fixture {fixture}"
            );
        }

        assert_eq!(toolchain_for_extension("rs").unwrap().tool, "rust");
    }

    #[test]
    fn runtime_dependencies_config_reads_packages_and_validates_ruby_versions() {
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("backend/mod/runtime");
        let dependencies = read_runtime_dependencies(&project.join("dependencies.json")).unwrap();
        assert_eq!(dependencies["python"], ["requests"]);
        assert!(dependencies["javascript"].is_empty());
        assert_eq!(dependencies["ruby"], ["json"]);
        for language in ["java", "go", "c", "cpp", "rust"] {
            assert!(
                dependencies[language].is_empty(),
                "the {language} dependency group should be accepted while empty"
            );
        }
        assert_eq!(
            ruby_gem_spec("colorize:1.1.0").unwrap(),
            ("colorize", Some("1.1.0"))
        );
        assert_eq!(ruby_gem_spec("colorize").unwrap(), ("colorize", None));
        assert!(ruby_gem_spec("--version").is_err());
        assert!(ruby_gem_spec("colorize:").is_err());
    }

    #[test]
    fn runtime_dependencies_ignore_empty_removed_groups_and_reject_configured_packages() {
        let root = std::env::temp_dir().join(format!(
            "mfep-runtime-dependencies-unsupported-test-{}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        let config_path = root.join("runtime-dependencies.json");
        fs::write(&config_path, r#"{"csharp":[],"lua":[],"haskell":[]}"#).unwrap();

        assert!(read_runtime_dependencies(&config_path).unwrap().is_empty());

        fs::write(&config_path, r#"{"csharp":["some-package"]}"#).unwrap();

        let error = read_runtime_dependencies(&config_path).unwrap_err();
        assert!(error.contains("is no longer supported"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_headers_and_link_libraries_are_classified() {
        assert!(native_header_path(Path::new("include/api.h")));
        assert!(native_header_path(Path::new("include/api.hh")));
        assert!(native_header_path(Path::new("include/api.hpp")));
        assert!(native_header_path(Path::new("include/api.hxx")));
        assert!(!native_header_path(Path::new("src/main.cpp")));
        assert!(native_library_path(Path::new("lib/module.a")));
        assert!(native_library_path(Path::new("lib/module.lib")));
        assert!(native_library_path(Path::new("lib/module.dll.a")));
        assert!(!native_library_path(Path::new("lib/module.dll")));
    }

    #[test]
    fn canonical_paths_are_normalized_for_external_windows_toolchains() {
        let path = normalize_process_path(PathBuf::from(r"\\?\C:\modules\plugin\src\main.c"));
        if cfg!(windows) {
            assert_eq!(path, PathBuf::from(r"C:\modules\plugin\src\main.c"));
        } else {
            assert_eq!(path, PathBuf::from(r"\\?\C:\modules\plugin\src\main.c"));
        }

        let unc = normalize_process_path(PathBuf::from(r"\\?\UNC\server\share\main.c"));
        if cfg!(windows) {
            assert_eq!(unc, PathBuf::from(r"\\server\share\main.c"));
        }
    }

    #[test]
    fn runtime_dependencies_config_is_seeded_once_in_the_data_directory() {
        let root = std::env::temp_dir().join(format!(
            "mfep-runtime-dependencies-config-test-{}",
            std::process::id()
        ));
        let data_dir = root.join("data");
        let default_path = root.join("default.json");
        fs::create_dir_all(&root).unwrap();
        fs::write(&default_path, r#"{"python":["requests"]}"#).unwrap();

        let config_path = ensure_runtime_dependencies_config(&default_path, &data_dir).unwrap();
        assert_eq!(
            fs::read_to_string(&config_path).unwrap(),
            r#"{"python":["requests"]}"#
        );
        fs::write(&config_path, r#"{"python":["httpx"]}"#).unwrap();

        assert_eq!(
            ensure_runtime_dependencies_config(&default_path, &data_dir).unwrap(),
            config_path
        );
        assert_eq!(
            fs::read_to_string(&config_path).unwrap(),
            r#"{"python":["httpx"]}"#,
            "a user's existing config must not be overwritten on startup"
        );
        fs::remove_dir_all(root).unwrap();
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
        fs::write(src_dir.join("device.h"), "#define DEVICE_ID 1\n").unwrap();
        fs::write(src_dir.join("device.hh"), "struct Device {};\n").unwrap();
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
    async fn removes_a_module_process_that_fails_its_startup_health_check() {
        let root =
            std::env::temp_dir().join(format!("mfep-failed-module-health-{}", std::process::id()));
        let modules_dir = root.join("modules");
        fs::create_dir_all(&modules_dir).unwrap();
        fs::write(modules_dir.join("broken.py"), "raise SystemExit(1)\n").unwrap();
        let config = json!({
            "kernel": {"default_policy": {}},
            "modules": {"broken": {"enabled": true}}
        });
        let mut manager =
            ModuleManager::new("", root.join("runtime-data").to_str().unwrap(), config);

        let results = manager
            .boot_and_verify_all(modules_dir.to_str().unwrap())
            .await;

        assert_eq!(results.len(), 1);
        assert!(!results[0].1);
        assert!(!manager.modules.contains_key("broken"));
        manager.shutdown_all().await;
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn launches_every_available_language_and_multiple_same_language_modules() {
        let root =
            std::env::temp_dir().join(format!("mfep-language-subprocesses-{}", std::process::id()));
        let modules_dir = root.join("modules");
        let data_dir = root.join("runtime-data");
        fs::create_dir_all(&modules_dir).unwrap();

        let mut expected_modules = Vec::new();
        let mut skipped_languages = Vec::new();
        let python_available = compiler_available(
            if cfg!(windows) { "python" } else { "python3" },
            "--version",
        );
        if python_available {
            for name in ["python_first", "python_second"] {
                fs::write(
                    modules_dir.join(format!("{name}.py")),
                    format!(
                        "import json, sys\nfor line in sys.stdin:\n json.loads(line)\n print(json.dumps({{'status':'ready','module':'{name}'}}), flush=True)\n"
                    ),
                )
                .unwrap();
                expected_modules.push(name);
            }
        } else {
            skipped_languages.push("Python");
        }

        if compiler_available("node", "--version") {
            let name = "javascript_smoke";
            fs::write(
                modules_dir.join(format!("{name}.js")),
                format!(
                    "const readline=require('readline');const input=readline.createInterface({{input:process.stdin}});input.on('line',()=>console.log(JSON.stringify({{status:'ready',module:'{name}'}})));\n"
                ),
            )
            .unwrap();
            expected_modules.push(name);
        } else {
            skipped_languages.push("JavaScript");
        }

        if compiler_available("javac", "-version") && compiler_available("java", "-version") {
            let name = "java_smoke";
            fs::write(
                modules_dir.join(format!("{name}.java")),
                format!(
                    "import java.util.Scanner; public class {name} {{ public static void main(String[] args) {{ Scanner input = new Scanner(System.in); while (input.hasNextLine()) System.out.println(\"{{\\\"status\\\":\\\"ready\\\",\\\"module\\\":\\\"{name}\\\"}}\"); }} }}\n"
                ),
            )
            .unwrap();
            expected_modules.push(name);
        } else {
            skipped_languages.push("Java");
        }

        if compiler_available("go", "version") {
            let name = "go_smoke";
            let src = modules_dir.join(name).join("src");
            fs::create_dir_all(&src).unwrap();
            fs::write(
                src.join("main.go"),
                format!(
                    "package main\nimport(\"bufio\";\"fmt\";\"os\")\nfunc main(){{ scanner:=bufio.NewScanner(os.Stdin); for scanner.Scan(){{ fmt.Println(`{{\"status\":\"ready\",\"module\":\"{name}\"}}`) }} }}\n"
                ),
            )
            .unwrap();
            expected_modules.push(name);
        } else {
            skipped_languages.push("Go");
        }

        if compiler_available("gcc", "--version") {
            let name = "c_smoke";
            let src = modules_dir.join(name).join("src");
            fs::create_dir_all(&src).unwrap();
            fs::write(
                src.join("main.c"),
                format!(
                    "#include <stdio.h>\nint main(void) {{ char line[1024]; while (fgets(line, sizeof line, stdin)) {{ puts(\"{{\\\"status\\\":\\\"ready\\\",\\\"module\\\":\\\"{name}\\\"}}\"); fflush(stdout); }} return 0; }}\n"
                ),
            )
            .unwrap();
            expected_modules.push(name);
        } else {
            skipped_languages.push("C");
        }

        if compiler_available("g++", "--version") {
            let name = "cpp_smoke";
            let src = modules_dir.join(name).join("src");
            fs::create_dir_all(&src).unwrap();
            fs::write(
                src.join("main.cpp"),
                format!(
                    "#include <iostream>\n#include <string>\nint main() {{ std::string line; while (std::getline(std::cin,line)) std::cout << \"{{\\\"status\\\":\\\"ready\\\",\\\"module\\\":\\\"{name}\\\"}}\" << std::endl; }}\n"
                ),
            )
            .unwrap();
            expected_modules.push(name);
        } else {
            skipped_languages.push("C++");
        }

        if compiler_available("ruby", "--version") {
            let name = "ruby_smoke";
            fs::write(
                modules_dir.join(format!("{name}.rb")),
                format!(
                    "$stdout.sync = true\nSTDIN.each_line {{ puts '{{\"status\":\"ready\",\"module\":\"{name}\"}}' }}\n"
                ),
            )
            .unwrap();
            expected_modules.push(name);
        } else {
            skipped_languages.push("Ruby");
        }

        if compiler_available("rustc", "--version") {
            let name = "rust_smoke";
            let src = modules_dir.join(name).join("src");
            fs::create_dir_all(&src).unwrap();
            fs::write(
                src.join("main.rs"),
                "use std::io::{self, BufRead};\nfn main() { for line in io::stdin().lock().lines() { if line.is_err() { break; } println!(r#\"{{\"status\":\"ready\",\"module\":\"rust_smoke\"}}\"#); } }\n",
            )
            .unwrap();
            expected_modules.push(name);
        } else {
            skipped_languages.push("Rust");
        }

        assert!(
            !expected_modules.is_empty(),
            "no supported language toolchains are available for the integration test"
        );
        let modules_config = expected_modules
            .iter()
            .map(|name| ((*name).to_string(), json!({"enabled": true})))
            .collect::<serde_json::Map<_, _>>();
        let config = json!({
            "kernel": {"default_policy": {}},
            "modules": modules_config
        });
        let mut manager = ModuleManager::new("", data_dir.to_str().unwrap(), config);
        let results = manager
            .boot_and_verify_all(modules_dir.to_str().unwrap())
            .await;

        let mut failures = Vec::new();
        if expected_modules.contains(&"python_first") && expected_modules.contains(&"python_second")
        {
            let first_ping = json!({"cmd": "__health__"});
            let second_ping = json!({"cmd": "__health__"});
            let simultaneous = timeout(Duration::from_secs(5), async {
                tokio::join!(
                    manager.dispatch("python_first", &first_ping),
                    manager.dispatch("python_second", &second_ping)
                )
            })
            .await;
            match simultaneous {
                Ok((Ok(first), Ok(second)))
                    if first["module"] == "python_first" && second["module"] == "python_second" => {
                }
                Ok((first, second)) => failures.push(format!(
                    "simultaneous Python modules failed health checks: {first:?}; {second:?}"
                )),
                Err(_) => failures.push("simultaneous Python module requests timed out".into()),
            }
        }
        for name in &expected_modules {
            let Some((_, started, message)) = results
                .iter()
                .find(|(module_name, _, _)| module_name == name)
            else {
                failures.push(format!("{name} has no startup result"));
                continue;
            };
            if !started {
                failures.push(format!("{name} did not launch: {message}"));
                continue;
            }
            match timeout(
                Duration::from_secs(5),
                manager.dispatch(name, &json!({"cmd": "__health__"})),
            )
            .await
            {
                Ok(Ok(health)) if health["module"] == *name => {}
                Ok(Ok(health)) => {
                    failures.push(format!("{name} returned unexpected health data: {health}"))
                }
                Ok(Err(error)) => failures.push(format!("{name} health failed: {error}")),
                Err(_) => failures.push(format!("{name} second health check timed out")),
            }
        }
        if manager.modules.len() != expected_modules.len() {
            failures.push(format!(
                "expected {} module processes, found {}",
                expected_modules.len(),
                manager.modules.len()
            ));
        }
        if !expected_modules.contains(&"python_first")
            || !expected_modules.contains(&"python_second")
        {
            failures
                .push("Python was unavailable; concurrent Python modules were not tested".into());
        }
        if !skipped_languages.is_empty() {
            eprintln!(
                "Skipped subprocess integration for unavailable toolchains: {}",
                skipped_languages.join(", ")
            );
        }

        manager.shutdown_all().await;
        fs::remove_dir_all(root).unwrap();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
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

        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn compiles_c_and_cpp_modules_with_headers_and_local_libraries() {
        if !compiler_available("gcc", "--version")
            || !compiler_available("g++", "--version")
            || !compiler_available("ar", "--version")
        {
            eprintln!("Skipping native include/library test because GCC and ar are required");
            return;
        }

        let root =
            std::env::temp_dir().join(format!("mfep-native-dependencies-{}", std::process::id()));
        let data_dir = root.join("runtime-data");
        let manager = ModuleManager::new(
            "",
            data_dir.to_str().unwrap(),
            json!({"kernel": {"default_policy": {}}, "modules": {}}),
        );

        let c_module = root.join("modules").join("c_module");
        fs::create_dir_all(c_module.join("include")).unwrap();
        fs::create_dir_all(c_module.join("src")).unwrap();
        fs::write(
            c_module.join("include").join("greeting.h"),
            "#define MFEP_GREETING \"C header works\"\n",
        )
        .unwrap();
        let c_source = c_module.join("src").join("main.c");
        fs::write(
            &c_source,
            "#include <stdio.h>\n#include \"greeting.h\"\nint main(void) { puts(MFEP_GREETING); return 0; }\n",
        )
        .unwrap();
        let mut c_command = manager
            .build_native_module("c_module", &c_source, "c")
            .await
            .unwrap();
        let c_output = c_command.output().await.unwrap();
        assert!(c_output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&c_output.stdout).trim(),
            "C header works"
        );
        let c_executable = data_dir
            .join("mod_build")
            .join("c_module")
            .join(if cfg!(windows) {
                "c_module.exe"
            } else {
                "c_module"
            });
        let original_fingerprint = fs::read_to_string(build_stamp_path(&c_executable)).unwrap();
        fs::write(
            c_module.join("include").join("greeting.h"),
            "#define MFEP_GREETING \"C header changed\"\n",
        )
        .unwrap();
        let mut c_command = manager
            .build_native_module("c_module", &c_source, "c")
            .await
            .unwrap();
        assert_ne!(
            original_fingerprint,
            fs::read_to_string(build_stamp_path(&c_executable)).unwrap()
        );
        assert_eq!(
            String::from_utf8_lossy(&c_command.output().await.unwrap().stdout).trim(),
            "C header changed"
        );

        let cpp_module = root.join("modules").join("cpp_module");
        fs::create_dir_all(cpp_module.join("include").join("nested")).unwrap();
        fs::create_dir_all(cpp_module.join("src").join("nested")).unwrap();
        fs::create_dir_all(cpp_module.join("lib")).unwrap();
        fs::write(
            cpp_module.join("include").join("nested").join("answer.hh"),
            "int answer_from_library();\n",
        )
        .unwrap();
        fs::write(
            cpp_module.join("lib").join("answer.cpp"),
            "#include \"nested/answer.hh\"\nint answer_from_library() { return 42; }\n",
        )
        .unwrap();
        fs::write(
            cpp_module.join("src").join("nested").join("helper.cpp"),
            "#include \"nested/answer.hh\"\nint module_answer() { return answer_from_library(); }\n",
        )
        .unwrap();
        let cpp_source = cpp_module.join("src").join("main.cpp");
        fs::write(
            &cpp_source,
            "#include <iostream>\nint module_answer();\nint main() { std::cout << module_answer() << '\\n'; }\n",
        )
        .unwrap();
        let library_object = cpp_module.join("lib").join("answer.o");
        let compile_library = Command::new("g++")
            .arg("-I")
            .arg(cpp_module.join("include"))
            .arg("-c")
            .arg(cpp_module.join("lib").join("answer.cpp"))
            .arg("-o")
            .arg(&library_object)
            .output()
            .unwrap();
        assert!(
            compile_library.status.success(),
            "{}{}",
            String::from_utf8_lossy(&compile_library.stdout),
            String::from_utf8_lossy(&compile_library.stderr)
        );
        let library = cpp_module.join("lib").join("libanswer.a");
        let archive = Command::new("ar")
            .arg("crs")
            .arg(&library)
            .arg(&library_object)
            .output()
            .unwrap();
        assert!(
            archive.status.success(),
            "{}{}",
            String::from_utf8_lossy(&archive.stdout),
            String::from_utf8_lossy(&archive.stderr)
        );

        let mut cpp_command = manager
            .build_native_module("cpp_module", &cpp_source, "cpp")
            .await
            .unwrap();
        let cpp_output = cpp_command.output().await.unwrap();
        assert!(cpp_output.status.success());
        assert_eq!(String::from_utf8_lossy(&cpp_output.stdout).trim(), "42");

        fs::remove_dir_all(root).unwrap();
    }
}
