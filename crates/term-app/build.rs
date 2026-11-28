use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = manifest_dir.join("../../assets/app-icon.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") || !ico_path.is_file() {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = out_dir.join("app-icon.rc");
    let ico_escaped = ico_path.to_string_lossy().replace('\\', "/");
    if std::fs::write(&rc_path, format!("1 ICON \"{ico_escaped}\"\n")).is_err() {
        return;
    }

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let embedded = if target_env == "gnu" {
        let obj_path = out_dir.join("app-icon.o");
        let mut ok = false;
        for tool in ["x86_64-w64-mingw32-windres", "windres"] {
            if let Ok(status) = Command::new(tool)
                .args([
                    rc_path.to_str().unwrap(),
                    "-O",
                    "coff",
                    "-o",
                    obj_path.to_str().unwrap(),
                ])
                .status()
                && status.success()
            {
                println!("cargo:rustc-link-arg-bin=conductty={}", obj_path.display());
                ok = true;
                break;
            }
        }
        ok
    } else if target_env == "msvc" {
        let res_path = out_dir.join("app-icon.res");
        let rc_exe = find_msvc_rc().unwrap_or_else(|| PathBuf::from("rc.exe"));
        if let Ok(status) = Command::new(&rc_exe)
            .args([
                "/nologo",
                &format!("/fo{}", res_path.display()),
                rc_path.to_str().unwrap(),
            ])
            .status()
            && status.success()
        {
            println!("cargo:rustc-link-arg-bin=conductty={}", res_path.display());
            true
        } else {
            false
        }
    } else {
        true
    };

    if !embedded {
        let msg = format!(
            "Windows icon resource was not embedded (target_env={target_env}); \
             rc.exe/windres could not be executed"
        );
        if env::var_os("CI").is_some() {
            panic!("{msg}");
        } else {
            println!("cargo:warning={msg}");
        }
    }
}

/// `PATH` に `rc.exe` が無い場合でも Windows SDK 標準ディレクトリから探索する。
fn find_msvc_rc() -> Option<PathBuf> {
    if let Ok(output) = Command::new("rc.exe").arg("/?").output()
        && output.status.success()
    {
        return Some(PathBuf::from("rc.exe"));
    }
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };
    for root_var in ["ProgramFiles(x86)", "ProgramFiles"] {
        let Some(root) = env::var_os(root_var) else {
            continue;
        };
        let kits_bin = PathBuf::from(root).join("Windows Kits\\10\\bin");
        let Ok(entries) = std::fs::read_dir(kits_bin) else {
            continue;
        };
        let mut versions: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path().join(arch).join("rc.exe"))
            .filter(|p| p.is_file())
            .collect();
        versions.sort();
        if let Some(latest) = versions.pop() {
            return Some(latest);
        }
    }
    None
}
