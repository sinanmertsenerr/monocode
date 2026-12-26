use std::{env, fs, path::PathBuf};

mod dependency_guard;

fn main() {
    for name in [
        "MONOCODE_NATIVE_VERSION",
        "MONOCODE_NATIVE_UPDATER_ENDPOINT",
        "MONOCODE_NATIVE_UPDATER_PUBKEY",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let version = env::var("MONOCODE_NATIVE_VERSION")
        .unwrap_or_else(|_| env::var("CARGO_PKG_VERSION").unwrap());
    println!("cargo:rustc-env=MONOCODE_NATIVE_VERSION={version}");
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_windows_icon(&manifest_dir);
    }
    dependency_guard::check(&manifest_dir);
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        build_macos(&manifest_dir);
    }
}

/// Compile the native views into the executable. No plugin or project code
/// is loaded at runtime. The deployment target follows the Rust build.
fn build_macos(dir: &std::path::Path) {
    use std::process::Command;
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let arch = if env::var("CARGO_CFG_TARGET_ARCH").unwrap() == "aarch64" {
        "arm64"
    } else {
        "x86_64"
    };
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    let os = env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_else(|_| "11.0".into());
    let mut swift = Command::new("xcrun");
    swift.current_dir(dir).args([
        "swiftc",
        "-parse-as-library",
        "-O",
        "-emit-library",
        "-static",
        "-module-name",
        "MonoMac",
        "-target",
        &format!("{arch}-apple-macosx{os}"),
    ]);
    for file in [
        "macos/Wallpaper.swift",
        "macos/WallpaperMedia.swift",
        "macos/WallpaperView.swift",
        "macos/WallpaperTimeline.swift",
    ] {
        println!("cargo:rerun-if-changed={file}");
        swift.arg(file);
    }
    let status = swift
        .arg("-o")
        .arg(out.join("libMonoMac.a"))
        .status()
        .expect("xcrun swiftc");
    assert!(status.success(), "native Mac controls did not compile");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-search=native=/usr/lib/swift");
    let swiftc = Command::new("xcrun")
        .args(["--find", "swiftc"])
        .output()
        .unwrap();
    let swiftc = PathBuf::from(String::from_utf8(swiftc.stdout).unwrap().trim());
    if let Some(usr) = swiftc.parent().and_then(|p| p.parent()) {
        println!(
            "cargo:rustc-link-search=native={}",
            usr.join("lib/swift/macosx").display()
        );
    }
    println!("cargo:rustc-link-lib=static=MonoMac");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
}

/// GPUI loads the window and taskbar icon from resource ID 1 of the executable,
/// which Explorer and the installer shortcuts also show.
fn embed_windows_icon(manifest_dir: &std::path::Path) {
    let icon = manifest_dir.join("../../src-tauri/icons/icon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    assert!(
        icon.is_file(),
        "The Windows build requires src-tauri/icons/icon.ico"
    );
    // Not canonicalize: its \\?\ verbatim prefix is rejected by rc.exe.
    let icon = icon.to_string_lossy().replace('\\', "/");
    let rc = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("monocode.rc");
    fs::write(&rc, format!("1 ICON \"{icon}\"\n")).unwrap();
    embed_resource::compile(&rc, embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
