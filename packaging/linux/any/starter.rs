//! /usr/bin/glide of the .deb and the .rpm. Linux systems have different versions of FFmpeg, and a
//! program built for one doesn't start with another. So those packages have Glide once for each, as a
//! library, and this starts the one that fits the FFmpeg here. It stays one program for the desktop:
//! KDE goes by its path when it decides who may see the screen.
//! Built with rustc alone (tools/build-linux-packages.sh).

use std::ffi::{c_char, c_int, c_void, CStr, CString};

/// libavcodec's numbers (FFmpeg 9 to 6), the newest first.
const FFMPEG: [u32; 4] = [63, 62, 61, 60];
const RTLD_NOW: c_int = 2;

extern "C" {
    fn dlopen(file: *const c_char, how: c_int) -> *mut c_void;
    fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

fn main() {
    let mut why = Vec::new();
    for n in FFMPEG {
        let file = CString::new(format!("/usr/lib/glide/glide-{n}.so")).unwrap();
        // SAFETY: Glide's own library, at a fixed path that only root can write to; the function has
        // this signature (`glide_main` in windows/src/lib.rs). `dlerror` gives a string or null.
        unsafe {
            let library = dlopen(file.as_ptr(), RTLD_NOW);
            let main = if library.is_null() { std::ptr::null_mut() } else { dlsym(library, c"glide_main".as_ptr()) };
            if !main.is_null() {
                std::mem::transmute::<*mut c_void, extern "C" fn() -> !>(main)();
            }
            let e = dlerror();
            why.push(if e.is_null() { "unknown".into() } else { CStr::from_ptr(e).to_string_lossy().into_owned() });
        }
    }
    eprintln!("{}", explain(&why));
    std::process::exit(1);
}

/// One of the libraries is always the one meant for this computer. If all of them only miss FFmpeg, it
/// isn't there, or is newer than this Glide. Anything else is worth more than that.
fn explain(why: &[String]) -> String {
    let ffmpeg = |e: &&String| ["libavcodec", "libavutil", "libswscale"].iter().any(|l| e.starts_with(l));
    match why.iter().find(|e| !ffmpeg(e)) {
        Some(e) => format!("Glide can't start: {e}\nInstalling the package again may help: https://getglide.dev"),
        None => "Glide can't start: this computer has no FFmpeg that this Glide works with (version 6 to 9).\n\
                 Install it (Ubuntu and Debian: sudo apt install ffmpeg; Fedora: sudo dnf install ffmpeg-free), or get a newer Glide:\n\
                 https://github.com/sudoBrandino/glide/releases"
            .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_missing() {
        let no = |l: &str| format!("{l}: cannot open shared object file: No such file or directory");
        assert!(explain(&[no("libavcodec.so.63"), no("libswscale.so.7")]).contains("no FFmpeg"));
        let e = explain(&[no("libavcodec.so.63"), no("libpipewire-0.3.so.0"), no("libavutil.so.58")]);
        assert!(e.contains("libpipewire") && !e.contains("FFmpeg"));
    }
}
