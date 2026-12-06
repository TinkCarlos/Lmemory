fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        if let Ok(out) = std::process::Command::new("clang").arg("--print-resource-dir").output() {
            if out.status.success() {
                let res = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let darwin_dir = std::path::PathBuf::from(res).join("lib").join("darwin");
                if darwin_dir.join("libclang_rt.osx.a").is_file() {
                    println!("cargo:rustc-link-search=native={}", darwin_dir.display());
                    println!("cargo:rustc-link-lib=static=clang_rt.osx");
                }
            }
        }
    }
}
