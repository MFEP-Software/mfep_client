use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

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

    for addon in ["wifi", "usb", "serial", "files", "connector", "net_diag"] {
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
    let source_extensions = [
        "py", "js", "mjs", "cjs", "java", "go", "c", "cc", "cpp", "cxx", "cs", "rb", "lua", "hs",
    ];
    if let Ok(entries) = fs::read_dir(&mod_bin_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let file_ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                if (cfg!(windows) && file_ext == "exe")
                    || (!cfg!(windows) && file_ext.is_empty())
                    || matches!(file_ext, "pyd" | "jar")
                {
                    let file_name = format!("{:?}", path.file_name().unwrap().to_string_lossy());
                    let abs_path = format!("{:?}", path.to_string_lossy().replace('\\', "/"));
                    writeln!(f, "    ({}, include_bytes!({})),", file_name, abs_path).unwrap();
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(&mod_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(file_ext) = path.extension().and_then(|ext| ext.to_str()) else {
                continue;
            };
            if source_extensions.contains(&file_ext.to_ascii_lowercase().as_str()) {
                let file_name = format!("{:?}", path.file_name().unwrap().to_string_lossy());
                let abs_path = format!("{:?}", path.to_string_lossy().replace('\\', "/"));
                println!("cargo:rerun-if-changed={}", path.display());
                writeln!(f, "    ({}, include_bytes!({})),", file_name, abs_path).unwrap();
            }
        }
    }
    writeln!(f, "];").unwrap();
}
