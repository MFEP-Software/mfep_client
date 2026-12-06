use reqwest::Client;
use semver::Version;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::Command;

const MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/MFEP-Software/mfep_client/main/Cargo.toml";
const RELEASE_API_URL: &str =
    "https://api.github.com/repos/MFEP-Software/mfep_client/releases/latest";
const RELEASE_PAGE_URL: &str = "https://github.com/MFEP-Software/mfep_client/releases/latest";
const RELEASE_DOWNLOAD_PREFIX: &str =
    "https://github.com/MFEP-Software/mfep_client/releases/download/";

struct ReleaseInfo {
    version: Version,
    tag: String,
    url: String,
    asset_url: Option<String>,
    checksum_url: Option<String>,
}

fn parse_manifest_version(manifest: &str) -> Result<Version, String> {
    let mut in_package = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
        } else if in_package && line.starts_with("version") {
            let value = line
                .split_once('=')
                .map(|(_, value)| value.trim().trim_matches('"'))
                .ok_or("Cargo.toml package version is malformed")?;
            return Version::parse(value)
                .map_err(|error| format!("Invalid version in GitHub Cargo.toml: {}", error));
        }
    }
    Err("Could not find [package].version in the GitHub Cargo.toml".to_string())
}

fn asset_name() -> Result<&'static str, String> {
    match (env::consts::OS, env::consts::ARCH) {
        ("windows", "x86_64") => Ok("mfep_sys-windows-x86_64.exe"),
        ("linux", "x86_64") => Ok("mfep_sys-linux-x86_64"),
        (os, arch) => Err(format!(
            "Automatic updates are not available for {}-{} yet",
            os, arch
        )),
    }
}

fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("Cargo package version must be valid")
}

fn application_executable() -> Result<PathBuf, String> {
    if let Some(executable) = env::var_os("MFEP_MAIN_EXE") {
        return Ok(PathBuf::from(executable));
    }
    env::current_exe()
        .map_err(|error| format!("Could not locate the running executable: {}", error))
}

fn application_pid() -> Result<u32, String> {
    match env::var("MFEP_MAIN_PID") {
        Ok(pid) => pid
            .parse()
            .map_err(|error| format!("Invalid MFEP_MAIN_PID value: {}", error)),
        Err(env::VarError::NotPresent) => Ok(std::process::id()),
        Err(error) => Err(format!("Could not read MFEP_MAIN_PID: {}", error)),
    }
}

fn application_args() -> Result<Vec<String>, String> {
    match env::var("MFEP_MAIN_ARGS") {
        Ok(args) => serde_json::from_str(&args)
            .map_err(|error| format!("Invalid MFEP_MAIN_ARGS value: {}", error)),
        Err(env::VarError::NotPresent) => Ok(env::args().skip(1).collect()),
        Err(error) => Err(format!("Could not read MFEP_MAIN_ARGS: {}", error)),
    }
}

async fn client() -> Result<Client, String> {
    Client::builder()
        .user_agent(format!("mfep_client/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| format!("Could not create GitHub update client: {}", error))
}

async fn fetch_release(client: &Client) -> Result<Option<ReleaseInfo>, String> {
    let response = client
        .get(RELEASE_API_URL)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|error| format!("Could not check GitHub releases: {}", error))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let response = response
        .error_for_status()
        .map_err(|error| format!("GitHub release check failed: {}", error))?;
    let release = response
        .json::<Value>()
        .await
        .map_err(|error| format!("GitHub returned invalid release data: {}", error))?;
    let tag = release["tag_name"]
        .as_str()
        .ok_or("GitHub latest release has no tag_name")?
        .to_string();
    let version = Version::parse(tag.trim_start_matches('v')).map_err(|error| {
        format!(
            "GitHub release tag '{}' is not a SemVer version: {}",
            tag, error
        )
    })?;
    let url = release["html_url"]
        .as_str()
        .unwrap_or(RELEASE_PAGE_URL)
        .to_string();
    let wanted_asset = asset_name().ok();
    let assets = release["assets"].as_array();
    let asset_url = assets.and_then(|assets| {
        assets.iter().find_map(|asset| {
            (asset["name"].as_str() == wanted_asset)
                .then(|| asset["browser_download_url"].as_str())
                .flatten()
                .map(str::to_string)
        })
    });
    let checksum_name = wanted_asset.map(|name| format!("{}.sha256", name));
    let checksum_url = assets.and_then(|assets| {
        assets.iter().find_map(|asset| {
            (asset["name"].as_str() == checksum_name.as_deref())
                .then(|| asset["browser_download_url"].as_str())
                .flatten()
                .map(str::to_string)
        })
    });
    Ok(Some(ReleaseInfo {
        version,
        tag,
        url,
        asset_url,
        checksum_url,
    }))
}

async fn check() -> Result<Value, String> {
    let client = client().await?;
    let source_response = client
        .get(MANIFEST_URL)
        .send()
        .await
        .map_err(|error| format!("Could not check the GitHub source version: {}", error))?
        .error_for_status()
        .map_err(|error| format!("GitHub source version check failed: {}", error))?;
    let source_version = parse_manifest_version(
        &source_response
            .text()
            .await
            .map_err(|error| format!("Could not read GitHub Cargo.toml: {}", error))?,
    )?;
    let release = fetch_release(&client).await?;
    let newest_version = release
        .as_ref()
        .map(|release| release.version.clone())
        .filter(|version| version > &source_version)
        .unwrap_or(source_version.clone());
    let current = current_version();
    let update_available = newest_version > current;
    let asset_available = release.as_ref().is_some_and(|release| {
        release.version >= newest_version
            && release
                .asset_url
                .as_deref()
                .is_some_and(|url| url.starts_with(RELEASE_DOWNLOAD_PREFIX))
            && release
                .checksum_url
                .as_deref()
                .is_some_and(|url| url.starts_with(RELEASE_DOWNLOAD_PREFIX))
    });
    let installable = update_available && asset_available;
    let message = if !update_available {
        format!("MFEP is up to date ({}).", current)
    } else if installable {
        format!(
            "Version {} is available and can be installed.",
            newest_version
        )
    } else {
        format!(
            "Version {} is newer, but no compatible published release package is available yet.",
            newest_version
        )
    };

    Ok(json!({
        "current_version": current.to_string(),
        "latest_version": newest_version.to_string(),
        "update_available": update_available,
        "installable": installable,
        "release_url": release.as_ref().map(|release| release.url.as_str()).unwrap_or(RELEASE_PAGE_URL),
        "release_tag": release.as_ref().map(|release| release.tag.as_str()),
        "message": message
    }))
}

async fn install() -> Result<Value, String> {
    let status = check().await?;
    if !status["update_available"].as_bool().unwrap_or(false) {
        return Ok(json!({"staged": false, "message": status["message"]}));
    }
    if !status["installable"].as_bool().unwrap_or(false) {
        return Err(status["message"]
            .as_str()
            .unwrap_or("A compatible release package is not available")
            .to_string());
    }

    let client = client().await?;
    let release = fetch_release(&client)
        .await?
        .ok_or("GitHub has no published release package")?;
    let asset_url = release
        .asset_url
        .ok_or("The latest release does not contain a compatible executable")?;
    let checksum_url = release
        .checksum_url
        .ok_or("The latest release does not contain a SHA-256 checksum")?;
    if !asset_url.starts_with(RELEASE_DOWNLOAD_PREFIX)
        || !checksum_url.starts_with(RELEASE_DOWNLOAD_PREFIX)
    {
        return Err("Refusing to download an update from an untrusted URL".to_string());
    }
    let response = client
        .get(&asset_url)
        .send()
        .await
        .map_err(|error| format!("Could not download the update: {}", error))?
        .error_for_status()
        .map_err(|error| format!("Update download failed: {}", error))?;
    if response
        .content_length()
        .is_some_and(|length| length > 512 * 1024 * 1024)
    {
        return Err("Update package exceeds the 512 MiB size limit".to_string());
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("Could not read the downloaded update: {}", error))?;
    if bytes.is_empty() || bytes.len() > 512 * 1024 * 1024 {
        return Err("Downloaded update is empty or exceeds the 512 MiB size limit".to_string());
    }
    let checksum_response = client
        .get(&checksum_url)
        .send()
        .await
        .map_err(|error| format!("Could not download the update checksum: {}", error))?
        .error_for_status()
        .map_err(|error| format!("Update checksum download failed: {}", error))?;
    let checksum_text = checksum_response
        .text()
        .await
        .map_err(|error| format!("Could not read the update checksum: {}", error))?;
    let expected_hash = checksum_text
        .split_whitespace()
        .next()
        .ok_or("The update checksum file is empty")?;
    let actual_hash = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{:02x}", byte))
        .collect::<String>();
    if !expected_hash.eq_ignore_ascii_case(&actual_hash) {
        return Err("The downloaded update failed SHA-256 verification".to_string());
    }

    let executable = application_executable()?;
    let staged = staged_path(&executable)?;
    let temporary = staged.with_extension("download");
    tokio::fs::write(&temporary, &bytes)
        .await
        .map_err(|error| format!("Could not write the staged update: {}", error))?;
    if staged.exists() {
        fs::remove_file(&staged)
            .map_err(|error| format!("Could not replace the previous staged update: {}", error))?;
    }
    fs::rename(&temporary, &staged)
        .map_err(|error| format!("Could not finalize the staged update: {}", error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("Could not make the staged update executable: {}", error))?;
    }
    Ok(json!({
        "staged": true,
        "version": release.version.to_string(),
        "message": format!("Version {} is downloaded and ready to install.", release.version)
    }))
}

fn staged_path(executable: &Path) -> Result<PathBuf, String> {
    let name = executable
        .file_name()
        .ok_or("The running executable has no filename")?;
    Ok(executable.with_file_name(format!("{}.update", name.to_string_lossy())))
}

async fn schedule_restart() -> Result<Value, String> {
    let executable = application_executable()?;
    let staged = staged_path(&executable)?;
    if !staged.is_file() {
        return Err("No staged update found. Download an update before restarting.".to_string());
    }
    let parent_pid = application_pid()?;
    let restart_args = application_args()?;

    #[cfg(windows)]
    {
        let script_path = executable.with_extension("update.ps1");
        let ps_quote = |value: &str| format!("'{}'", value.replace('\'', "''"));
        let args_json = serde_json::to_string(&restart_args)
            .map_err(|error| format!("Could not encode restart arguments: {}", error))?;
        let script = format!(
            "$ErrorActionPreference='Stop'\n$parentPid={}\n$target={}\n$staged={}\n$backup=$target+'.backup'\n$failed=$target+'.failed'\n$restartArgs=ConvertFrom-Json -AsHashtable {}\n$workingDirectory={}\nwhile (Get-Process -Id $parentPid -ErrorAction SilentlyContinue) {{ Start-Sleep -Milliseconds 500 }}\ntry {{\n  if (Test-Path -LiteralPath $backup) {{ Remove-Item -LiteralPath $backup -Force }}\n  Move-Item -LiteralPath $target -Destination $backup -Force\n  Move-Item -LiteralPath $staged -Destination $target -Force\n}} catch {{\n  if (Test-Path -LiteralPath $backup) {{\n    if (Test-Path -LiteralPath $target) {{ Move-Item -LiteralPath $target -Destination $failed -Force }}\n    Move-Item -LiteralPath $backup -Destination $target -Force\n  }}\n  exit 1\n}}\ntry {{\n  $newProcess=Start-Process -FilePath $target -ArgumentList $restartArgs -WorkingDirectory $workingDirectory -PassThru\n  Start-Sleep -Seconds 5\n  $newProcess.Refresh()\n  if ($newProcess.HasExited) {{ throw 'Updated application exited during startup' }}\n}} catch {{\n  if (Test-Path -LiteralPath $target) {{ Move-Item -LiteralPath $target -Destination $failed -Force }}\n  Move-Item -LiteralPath $backup -Destination $target -Force\n  Start-Process -FilePath $target -ArgumentList $restartArgs -WorkingDirectory $workingDirectory\n  exit 1\n}}\nRemove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue\n",
            parent_pid,
            ps_quote(&executable.to_string_lossy()),
            ps_quote(&staged.to_string_lossy()),
            ps_quote(&args_json),
            ps_quote(
                executable
                    .parent()
                    .ok_or("The running executable has no parent directory")?
                    .to_string_lossy()
                    .as_ref()
            )
        );
        fs::write(&script_path, script)
            .map_err(|error| format!("Could not create the update restart script: {}", error))?;
        let mut command = Command::new("powershell");
        command
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            command.creation_flags(0x08000000);
        }
        command
            .spawn()
            .map_err(|error| format!("Could not start the update restart helper: {}", error))?;
    }

    #[cfg(unix)]
    {
        let script_path = executable.with_extension("update.sh");
        let script = r#"#!/bin/sh
parent_pid="$1"
target="$2"
staged="$3"
shift 3
while kill -0 "$parent_pid" 2>/dev/null; do sleep 1; done
backup="${target}.backup"
mv -f "$target" "$backup" || exit 1
if ! mv -f "$staged" "$target"; then
    mv -f "$backup" "$target"
    exit 1
fi
if ! chmod +x "$target"; then
    mv -f "$target" "${target}.failed"
    mv -f "$backup" "$target"
    exit 1
fi
"$target" "$@" >/dev/null 2>&1 &
new_pid=$!
sleep 5
if ! kill -0 "$new_pid" 2>/dev/null; then
    mv -f "$target" "${target}.failed"
    mv -f "$backup" "$target"
    "$target" "$@" >/dev/null 2>&1 &
    exit 1
fi
rm -f "$backup"
"#;
        fs::write(&script_path, script)
            .map_err(|error| format!("Could not create the update restart script: {}", error))?;
        let mut command = Command::new("sh");
        command
            .arg(&script_path)
            .arg(parent_pid.to_string())
            .arg(&executable)
            .arg(&staged)
            .args(restart_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
            .spawn()
            .map_err(|error| format!("Could not start the update restart helper: {}", error))?;
    }

    Ok(json!({
        "scheduled": true,
        "message": "The update will be installed after the application closes, then MFEP will restart."
    }))
}

pub async fn handle(payload: &Value) -> Result<Value, String> {
    match payload["cmd"].as_str().unwrap_or("check") {
        "__health__" => Ok(json!({"status": "ready", "module": "update"})),
        "version" => Ok(json!({
            "version": current_version().to_string(),
            "platform_asset": asset_name().ok()
        })),
        "check" => check().await,
        "install" => install().await,
        "restart" => schedule_restart().await,
        _ => Err("Supported update commands: version, check, install, restart".to_string()),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(error) = run_module().await {
        eprintln!("Update module stopped: {error}");
        std::process::exit(1);
    }
}

async fn run_module() -> Result<(), Box<dyn std::error::Error>> {
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let mut stdout = tokio::io::stdout();

    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let parsed = serde_json::from_str::<Value>(&line);
        let restart_requested = parsed
            .as_ref()
            .is_ok_and(|request| request["cmd"].as_str() == Some("restart"));
        let result = match parsed {
            Ok(request) => handle(&request).await,
            Err(error) => Err(format!("Invalid JSON request: {error}")),
        };
        let should_shutdown = restart_requested && result.is_ok();
        let response = match result {
            Ok(response) => response,
            Err(error) => json!({ "error": error }),
        };
        stdout.write_all(format!("{response}\n").as_bytes()).await?;
        stdout.flush().await?;

        if should_shutdown {
            if let Err(error) = request_kernel_shutdown().await {
                eprintln!("Could not shut down MFEP for update restart: {error}");
            }
            break;
        }
    }
    Ok(())
}

async fn request_kernel_shutdown() -> Result<(), String> {
    let host = env::var("KERNEL_TCP_HOST")
        .map_err(|error| format!("Could not read KERNEL_TCP_HOST: {}", error))?;
    let port = env::var("KERNEL_TCP_PORT")
        .map_err(|error| format!("Could not read KERNEL_TCP_PORT: {}", error))?
        .parse::<u16>()
        .map_err(|error| format!("Invalid KERNEL_TCP_PORT: {}", error))?;
    let mut stream = TcpStream::connect((host.as_str(), port))
        .await
        .map_err(|error| format!("Could not connect to MFEP kernel: {}", error))?;
    let request = json!({ "action": "kernel_shutdown", "payload": {} });
    stream
        .write_all(format!("{request}\n").as_bytes())
        .await
        .map_err(|error| format!("Could not request MFEP shutdown: {}", error))?;
    stream
        .flush()
        .await
        .map_err(|error| format!("Could not flush MFEP shutdown request: {}", error))?;
    let mut response = String::new();
    BufReader::new(stream)
        .read_line(&mut response)
        .await
        .map_err(|error| format!("Could not read MFEP shutdown response: {}", error))?;
    let response: Value = serde_json::from_str(&response)
        .map_err(|error| format!("MFEP returned an invalid shutdown response: {}", error))?;
    if response["status"] != "ok" {
        return Err(response["data"]["error"]
            .as_str()
            .unwrap_or("MFEP rejected the shutdown request")
            .to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_package_version_only_from_package_section() {
        let manifest =
            "[workspace]\nversion = \"99.0.0\"\n[package]\nname = \"mfep\"\nversion = \"0.5.0\"\n";
        assert_eq!(
            parse_manifest_version(manifest).unwrap(),
            Version::parse("0.5.0").unwrap()
        );
    }
}
