use std::path::PathBuf;

fn main() {
    slint_build::compile("ui/app.slint").unwrap();
    resources();
}

/// The exe's icon and version info ("Notiq" in Explorer and Task Manager), compiled with GNU windres.
fn resources() {
    println!("cargo:rerun-if-changed=assets/notiq.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ver = std::env::var("CARGO_PKG_VERSION").unwrap();
    let nums: Vec<&str> = ver.split(['.', '-']).take(3).collect();
    let v4 = format!("{},0", nums.join(","));
    let ico = dir.join("assets").join("notiq.ico").display().to_string().replace('\\', "/");
    let rc = format!(
        "1 ICON \"{ico}\"\n1 VERSIONINFO\nFILEVERSION {v4}\nPRODUCTVERSION {v4}\nBEGIN\n BLOCK \"StringFileInfo\"\n BEGIN\n  BLOCK \"040904b0\"\n  BEGIN\n   VALUE \"CompanyName\", \"Notiq\"\n   VALUE \"FileDescription\", \"Notiq\"\n   VALUE \"ProductName\", \"Notiq\"\n   VALUE \"InternalName\", \"notiq\"\n   VALUE \"OriginalFilename\", \"notiq.exe\"\n   VALUE \"FileVersion\", \"{ver}\"\n   VALUE \"ProductVersion\", \"{ver}\"\n  END\n END\n BLOCK \"VarFileInfo\"\n BEGIN\n  VALUE \"Translation\", 0x409, 1200\n END\nEND\n"
    );
    let rc_file = out.join("notiq.rc");
    let res = out.join("notiq-res.o");
    std::fs::write(&rc_file, rc).unwrap();
    let ok = std::process::Command::new("windres").arg(&rc_file).args(["-O", "coff", "-o"]).arg(&res).status().is_ok_and(|s| s.success());
    if ok && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        println!("cargo:rustc-link-arg-bins={}", res.display());
    } else {
        println!("cargo:warning=No windres for this target: notiq.exe is built without its icon and version info.");
    }
}
