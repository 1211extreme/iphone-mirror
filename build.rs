use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    slint_build::compile("ui/controls.slint").expect("compile Slint UI");
    windows_resources();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:mfplat.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
}

fn windows_resources() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let (product, description) = ("iPhone Mirror", "iPhone Mirror - iPhone mirroring for Windows");
    let icon = manifest.join("assets/iphone-mirror.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe not found: iPhone Mirror.exe is built without an icon");
        return;
    };
    let ver = std::env::var("CARGO_PKG_VERSION").unwrap();
    let mut nums: Vec<String> = ver
        .split(['.', '-'])
        .take(3)
        .map(|s| s.parse::<u16>().unwrap_or(0).to_string())
        .collect();
    nums.resize(4, "0".into());
    let nums = nums.join(",");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let rc_file = out.join("iphone-mirror.rc");
    let icon_path = std::fs::canonicalize(&icon)
        .unwrap_or(icon)
        .display()
        .to_string()
        .replace("\\\\?\\", "")
        .replace('\\', "\\\\");
    std::fs::write(
        &rc_file,
        format!(
            r#"1 ICON "{icon_path}"
1 VERSIONINFO
FILEVERSION {nums}
PRODUCTVERSION {nums}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "iPhone Mirror contributors"
      VALUE "FileDescription", "{description}"
      VALUE "FileVersion", "{ver}"
      VALUE "InternalName", "{product}"
      VALUE "LegalCopyright", "Includes code by Zenvy Zenshiro. GPL-3.0-only."
      VALUE "OriginalFilename", "{product}.exe"
      VALUE "ProductName", "{product}"
      VALUE "ProductVersion", "{ver}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
        ),
    )
    .unwrap();
    let res = out.join("iphone-mirror.res");
    let ok = Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res)
        .arg(&rc_file)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        println!("cargo:rustc-link-arg-bins={}", res.display());
    } else {
        println!("cargo:warning=rc.exe failed: iPhone Mirror.exe is built without an icon");
    }
}

fn find_rc() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("RC")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some(p);
    }
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
        .ok()?
        .flatten()
        .map(|e| e.path().join(r"x64\rc.exe"))
        .filter(|p| p.is_file())
        .collect();
    found.sort();
    found.pop()
}
