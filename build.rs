use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

fn is_supported_source(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "py" | "js" | "mjs" | "cjs" | "java" | "go" | "c" | "cc" | "cpp" | "cxx" | "rb" | "rs"
    )
}

fn is_builtin_rust_module(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
        && path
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
                        | "log"
                        | "update"
                )
            })
}

fn optional_addon_enabled(name: &str) -> bool {
    env::var_os(format!("CARGO_FEATURE_{}_ADDON", name.to_ascii_uppercase())).is_some()
}

fn collect_module_files(directory: &Path, files: &mut Vec<std::path::PathBuf>) {
    println!("cargo:rerun-if-changed={}", directory.display());
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut entries = entries.flatten().collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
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
            collect_module_files(&path, files);
        } else if file_type.is_file() {
            files.push(path);
        }
    }
}

fn write_embedded_file(output: &mut File, name: &str, path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());
    let abs_path = format!("{:?}", path.to_string_lossy().replace('\\', "/"));
    writeln!(output, "    ({:?}, include_bytes!({})),", name, abs_path).unwrap();
}

fn main() {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    let root_dir = Path::new(&manifest_dir);

    let mod_dir = root_dir.join("backend").join("mod");
    let mod_bin_dir = mod_dir.join("bin");
    let frontend_dir = root_dir.join("frontend");

    let _ = fs::create_dir_all(&mod_bin_dir);
    let _ = fs::create_dir_all(root_dir.join("backend").join("cache"));
    let _ = fs::create_dir_all(root_dir.join("backend").join("data"));

    println!("cargo:rerun-if-changed={}", mod_dir.display());
    println!("cargo:rerun-if-changed={}", mod_bin_dir.display());
    println!("cargo:rerun-if-changed={}", frontend_dir.display());

    let out_dir = env::var("OUT_DIR").unwrap();
    let target_profile_dir = Path::new(&out_dir).ancestors().nth(3).unwrap();
    let ext = if cfg!(windows) { ".exe" } else { "" };

    for addon in [
        "wifi",
        "usb",
        "serial",
        "files",
        "connector",
        "net_diag",
        "log",
        "update",
    ] {
        if matches!(addon, "log" | "update") && !optional_addon_enabled(addon) {
            continue;
        }
        let bin_name = format!("{}{}", addon, ext);
        let built = target_profile_dir.join(&bin_name);
        println!("cargo:rerun-if-changed={}", built.display());
        if built.exists() {
            let _ = fs::copy(&built, mod_bin_dir.join(&bin_name));
        }
    }

    let bundle_path = Path::new(&out_dir).join("embedded_bundle.rs");
    let mut f = File::create(&bundle_path).unwrap();

    let client_py = if frontend_dir.join("client.py").exists() {
        frontend_dir.join("client.py")
    } else {
        frontend_dir.join("test.py")
    };
    let client_py_str = client_py.to_string_lossy().replace('\\', "/");
    if client_py.exists() {
        writeln!(
            f,
            "pub const EMBEDDED_FRONTEND: Option<&str> = Some(include_str!(\"{}\"));",
            client_py_str
        )
        .unwrap();
    } else {
        writeln!(f, "pub const EMBEDDED_FRONTEND: Option<&str> = None;").unwrap();
    }

    writeln!(f, "pub const EMBEDDED_MODS: &[(&str, &[u8])] = &[").unwrap();
    if let Ok(entries) = fs::read_dir(&mod_bin_dir) {
        let mut entries = entries.flatten().collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if path.file_stem().and_then(|name| name.to_str()) == Some("cache") {
                continue;
            }
            if path
                .file_stem()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    matches!(name, "log" | "update") && !optional_addon_enabled(name)
                })
            {
                continue;
            }
            let file_ext = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
            if (cfg!(windows) && file_ext == "exe")
                || (!cfg!(windows) && file_ext.is_empty())
                || matches!(file_ext, "pyd" | "jar")
            {
                if let Some(file_name) = path.file_name().and_then(|name| name.to_str()) {
                    write_embedded_file(&mut f, &format!("bin/{}", file_name), &path);
                }
            }
        }
    }

    if let Ok(entries) = fs::read_dir(&mod_dir) {
        let mut entries = entries.flatten().collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            if is_builtin_rust_module(&path) {
                continue;
            }
            if path.is_file() {
                if is_supported_source(&path) {
                if let Some(file_name) = path.file_name().and_then(|name| name.to_str()) {
                    write_embedded_file(&mut f, file_name, &path);
                }
                }
                continue;
            }

            if !path.is_dir() || path.file_name().and_then(|name| name.to_str()) == Some("bin") {
                continue;
            }
            let src_dir = path.join("src");
            let has_source = fs::read_dir(&src_dir)
                .map(|sources| {
                    sources.flatten().any(|source| {
                        source.path().is_file() && is_supported_source(&source.path())
                    })
                })
                .unwrap_or(false);
            if !has_source {
                continue;
            }

            let mut module_files = Vec::new();
            collect_module_files(&path, &mut module_files);
            module_files.sort();
            for file in module_files {
                if let Ok(relative) = file.strip_prefix(&mod_dir) {
                    let name = relative.to_string_lossy().replace('\\', "/");
                    write_embedded_file(&mut f, &name, &file);
                }
            }
        }
    }

    let runtime_dir = mod_dir.join("runtime");
    let mut runtime_files = Vec::new();
    collect_module_files(&runtime_dir, &mut runtime_files);
    runtime_files.sort();
    for file in runtime_files {
        if let Ok(relative) = file.strip_prefix(&mod_dir) {
            let name = relative.to_string_lossy().replace('\\', "/");
            write_embedded_file(&mut f, &name, &file);
        }
    }

    writeln!(f, "];").unwrap();
}
