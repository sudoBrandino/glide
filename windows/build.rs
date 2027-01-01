//! Embeds the Windows resources (icon, manifest, dialogs, version info) into Glide.exe and the
//! glide-client.exe / glide-host.exe forwarders. All get the same resources except the version
//! info's file description and file names, so each exe says what it is in Explorer's Properties → Details and in signing
//! metadata (ProductName "Glide" and ProductVersion = the crate version in both).
//! - windows-gnu: MinGW `windres` (`WINDRES` overrides; `<arch>-w64-mingw32-windres` when cross-compiling).
//! - windows-msvc: `rc.exe` from the Windows SDK via the `embed-resource` crate.
//!
//! All targets build the shared ML-DSA-65 wrapper. Only Windows needs the resources.

use std::path::{Path, PathBuf};
use std::process::Command;

const FILES: [&str; 3] = ["glide.rc", "glide.ico", "glide.manifest"];

/// (bin name, FileDescription) for every exe in Cargo.toml.
const BINS: [(&str, &str); 3] = [
    ("Glide", "Glide"),
    ("glide-client", "Glide remote desktop viewer"),
    ("glide-host", "Glide remote desktop host"),
];

/// Only the all-users MSI includes this program (`secure-screens`).
const SECURE: (&str, &str) = ("glide-secure", "Glide service for the lock screen and administrator prompts");

fn main() {
    let verifier = Path::new("../mac/Sources/GlideCore/CGlideMLDSA");
    println!("cargo:rerun-if-changed={}", verifier.display());
    cc::Build::new()
        .std("c11")
        .include(verifier.join("include"))
        .include(verifier.join("mldsa"))
        .file(verifier.join("GlideMLDSA.c"))
        .compile("glide_mldsa65");

    for f in FILES {
        println!("cargo:rerun-if-changed=res/{f}");
    }
    println!("cargo:rerun-if-env-changed=WINDRES");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rustc-link-lib=bcrypt");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    // Everything in OUT_DIR, side by side, so the relative ICON/manifest/#include paths resolve
    // regardless of the resource compiler's working directory (embed-resource passes OUT_DIR to
    // rc.exe as /I).
    for f in &FILES[1..] {
        std::fs::copy(PathBuf::from("res").join(f), out_dir.join(f)).expect("copy resource file");
    }
    let rc = std::fs::read_to_string("res/glide.rc").expect("read res/glide.rc");
    assert!(rc.contains(INCLUDE), "res/glide.rc must {INCLUDE}");
    let env = std::env::var("CARGO_CFG_TARGET_ENV");
    let secure = std::env::var_os("CARGO_FEATURE_SECURE_SCREENS").map(|_| SECURE);
    for (bin, desc) in BINS.into_iter().chain(secure) {
        let rc_path = write_bin_rc(&out_dir, &rc, bin, desc);
        match env.as_deref() {
            Ok("gnu") => windres(&out_dir, &rc_path, bin),
            Ok("msvc") => msvc(&rc_path, bin),
            other => println!("cargo:warning=no resource compiler for target env {other:?}; exe has no icon/dialog"),
        }
    }
    if env.as_deref() == Ok("msvc") {
        // The manifest is embedded as resource 1 (RT_MANIFEST); don't let link.exe add its own.
        println!("cargo:rustc-link-arg-bins=/MANIFEST:NO");
        // Look for the linked libraries in System32 only, not in the exe's folder
        // (LOAD_LIBRARY_SEARCH_SYSTEM32). `system32_imports!` does it for windows-gnu, and says
        // what it doesn't cover.
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
    if env.as_deref() == Ok("gnu") {
        // The same for MinGW: keep the `system32_imports!` symbol, which nothing refers to and
        // --gc-sections would drop, leaving a header Windows refuses ("not a valid Win32
        // application"). An exe without the symbol doesn't link.
        println!("cargo:rustc-link-arg-bins=-Wl,--require-defined=_load_config_used");
    }
}

const INCLUDE: &str = "#include \"glide_version.h\"";

/// `<bin>.rc` in OUT_DIR: res/glide.rc including `<bin>_version.h`, its VERSIONINFO strings from
/// the crate version (which tests keep equal to the VERSION file) and the bin's name.
fn write_bin_rc(out_dir: &Path, rc: &str, bin: &str, desc: &str) -> PathBuf {
    let v = |k: &str| std::env::var(k).unwrap_or_default();
    let h = format!(
        "#define GLIDE_VER_MAJOR {}\n#define GLIDE_VER_MINOR {}\n#define GLIDE_VER_PATCH {}\n#define GLIDE_VER_STR \"{}\"\n\
         #define GLIDE_FILE_DESCRIPTION \"{desc}\"\n#define GLIDE_INTERNAL_NAME \"{bin}\"\n#define GLIDE_ORIGINAL_FILENAME \"{bin}.exe\"\n",
        v("CARGO_PKG_VERSION_MAJOR"),
        v("CARGO_PKG_VERSION_MINOR"),
        v("CARGO_PKG_VERSION_PATCH"),
        v("CARGO_PKG_VERSION"),
    );
    std::fs::write(out_dir.join(format!("{bin}_version.h")), h).expect("write version header");
    let path = out_dir.join(format!("{bin}.rc"));
    let mut rc = rc.replace(INCLUDE, &format!("#include \"{bin}_version.h\""));
    if bin == SECURE.0 {
        std::fs::write(out_dir.join("messages.bin"), messages()).expect("write messages");
        rc.push_str("\n1 11 \"messages.bin\"\n");
    }
    std::fs::write(&path, rc).expect("write rc");
    path
}

/// A message table (RT_MESSAGETABLE) with one message, number 1: "%1", the text itself. Without it, the event log says
/// before each line that it can't find the description. One MESSAGE_RESOURCE_BLOCK, then one MESSAGE_RESOURCE_ENTRY.
fn messages() -> Vec<u8> {
    let text: Vec<u8> = "%1\r\n\0\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
    let (unicode, size) = (1u16, 4 + text.len() as u16);
    let mut all: Vec<u8> = [1u32, 1, 1, 16].iter().flat_map(|n| n.to_le_bytes()).collect();
    all.extend([size, unicode].iter().flat_map(|n| n.to_le_bytes()));
    all.extend(text);
    all
}

fn windres(out_dir: &Path, rc: &Path, bin: &str) {
    let out = out_dir.join(format!("{bin}-res.o"));
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| {
        let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
        if cfg!(windows) { "windres".into() } else { format!("{arch}-w64-mingw32-windres") }
    });
    let status = Command::new(&windres)
        .current_dir(out_dir)
        .args(["--input-format=rc", "--output-format=coff", "-i"])
        .arg(rc)
        .arg("-o")
        .arg(&out)
        .arg("--include-dir")
        .arg(out_dir)
        .status();
    match status {
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bin={bin}={}", out.display()),
        Ok(s) => panic!("{windres} failed ({s})"),
        Err(e) => panic!("cannot run {windres}: {e} (install mingw-w64 or set WINDRES)"),
    }
}

fn msvc(rc: &Path, bin: &str) {
    embed_resource::compile_for(rc, [bin], embed_resource::NONE).manifest_required().unwrap();
}
