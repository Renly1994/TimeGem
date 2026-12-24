use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    for file in ["resources.rc", "app.manifest", "assets/gem.ico", "src/portal.hlsl", "src/skin.hlsl"] {
        println!("cargo:rerun-if-changed={file}");
    }
    let dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let out = dir.join("timegem.res");
    let sdk = PathBuf::from(env::var_os("ProgramFiles(x86)").unwrap_or_default()).join("Windows Kits/10/bin");
    let rc = fs::read_dir(sdk)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path().join("x64/rc.exe"))
        .filter(|p| p.exists())
        .max()
        .unwrap_or_else(|| PathBuf::from("rc.exe"));
    let shaders = [
        ("vs", "vs_full", "portal"),
        ("ps", "ps_portal", "portal"),
        ("vs", "vs_spark", "portal"),
        ("ps", "ps_spark", "portal"),
        ("vs", "vs_skin", "skin"),
        ("ps", "ps_skin", "skin"),
    ];
    for (kind, entry, file) in shaders {
        let status = Command::new(rc.with_file_name("fxc.exe"))
            .args(["/nologo", "/O3", "/T", &format!("{kind}_5_0"), "/E", entry, "/Fo"])
            .arg(dir.join(format!("{entry}.cso")))
            .arg(format!("src/{file}.hlsl"))
            .status()
            .expect("请安装 Windows SDK 的着色器编译器");
        assert!(status.success(), "着色器编译失败");
    }
    let status = Command::new(rc)
        .args(["/nologo", "/fo"])
        .arg(&out)
        .arg("resources.rc")
        .status()
        .expect("请安装 Windows SDK 的资源编译器");
    assert!(status.success(), "资源编译失败");
    println!("cargo:rustc-link-arg={}", out.display());
}
