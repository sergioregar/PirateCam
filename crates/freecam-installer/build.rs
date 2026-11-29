use flate2::{Compression, write::ZlibEncoder};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let kits_root = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = std::fs::read_dir(kits_root) {
        let mut versions: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join("x64").join("rc.exe").is_file())
            .collect();
        versions.sort();
        if let Some(latest) = versions.pop() {
            return Some(latest.join("x64").join("rc.exe"));
        }
    }
    None
}

fn compress_asset(src: &Path, dst: &Path) {
    println!("cargo:rerun-if-changed={}", src.display());
    let raw = std::fs::read(src)
        .unwrap_or_else(|e| panic!("failed to read installer payload {}: {e}", src.display()));
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
    encoder
        .write_all(&raw)
        .expect("failed to compress installer payload");
    let compressed = encoder.finish().expect("failed to finish zlib stream");
    std::fs::write(dst, &compressed)
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", dst.display()));
}

fn main() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR missing"));

    let dist_dir = Path::new("../../dist/portable");
    let assets_dir = Path::new("../../assets");

    compress_asset(
        &dist_dir.join("PirateCam.exe"),
        &out_dir.join("piratecam_exe.zlib"),
    );
    compress_asset(
        &dist_dir.join("freecam_vcam.dll"),
        &out_dir.join("freecam_vcam_dll.zlib"),
    );
    compress_asset(
        &assets_dir.join("piratecam_logo.ico"),
        &out_dir.join("piratecam_logo_ico.zlib"),
    );

    println!("cargo:rerun-if-changed=assets/installer.rc");
    println!("cargo:rerun-if-changed=assets/installer.manifest");
    println!("cargo:rerun-if-changed=../../assets/piratecam_logo.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=Windows SDK rc.exe not found; skipping installer resources");
        return;
    };

    let res_path = out_dir.join("installer.res");
    let is_release = std::env::var("PROFILE").as_deref() == Ok("release");
    let rc_path = if is_release {
        Path::new("assets/installer.rc")
    } else {
        // Skip requireAdministrator manifest in debug/test builds so `cargo test` runs unelevated
        Path::new("../../assets/piratecam.rc")
    };

    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(rc_path)
        .status()
        .expect("failed to run rc.exe");

    if !status.success() {
        panic!("rc.exe failed with status {status}");
    }

    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}
