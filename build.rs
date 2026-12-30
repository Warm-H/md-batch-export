use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc_exe() -> PathBuf {
    // 优先使用 PATH 中的 rc.exe
    if Command::new("rc.exe")
        .arg("/?")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
    {
        return PathBuf::from("rc.exe");
    }
    // 兜底自动探测 Windows Kits 10 中最新版本 SDK 的 rc.exe
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = fs::read_dir(kits) {
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        versions.sort();
        for dir in versions.into_iter().rev() {
            let cand = dir.join("x64").join("rc.exe");
            if cand.is_file() {
                return cand;
            }
        }
    }
    PathBuf::from("rc.exe")
}

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app.ico");

    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let res = out.join("app.res");
    let rc = find_rc_exe();

    let st = Command::new(&rc)
        .current_dir(&root)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res)
        .arg("app.rc")
        .output();

    match st {
        Ok(o) if o.status.success() => {
            println!("cargo:rustc-link-arg-bins={}", res.display());
        }
        Ok(o) => {
            println!(
                "cargo:warning=rc.exe 失败，跳过图标资源：{}",
                String::from_utf8_lossy(&o.stderr)
            );
        }
        Err(e) => {
            println!("cargo:warning=找不到 rc.exe ({}), 跳过图标资源：{}", rc.display(), e);
        }
    }
}
