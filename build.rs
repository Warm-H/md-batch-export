use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app.ico");

    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let res = out.join("app.res");

    // 用 Windows SDK 的 rc.exe 把图标/版本信息编成 .res，再交给 link.exe。
    // rc.exe 在 build.sh 里已经把 SDK 的 bin 目录加进了 PATH。
    let st = Command::new("rc.exe")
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
            println!("cargo:warning=找不到 rc.exe，跳过图标资源：{}", e);
        }
    }
}
