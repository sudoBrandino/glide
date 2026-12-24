//! Glide's license and those of what it contains: `THIRD_PARTY_NOTICES.txt`, which
//! `tools/third_party.py` makes. It is in the program too, because Glide.exe also runs without the
//! files that came with it.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Next to the program, in the packages that have more than one file.
pub const FILE: &str = "THIRD_PARTY_NOTICES.txt";
pub const TEXT: &str = include_str!("../../THIRD_PARTY_NOTICES.txt");

/// `Glide --licenses`. Stops when the reader does (`| head`).
pub fn print() {
    let _ = io::stdout().lock().write_all(TEXT.as_bytes());
}

/// A file with the text, to show in an editor: the one next to the program `exe`, or a new one in
/// `temp`. (In the Microsoft Store's package only the first can be seen by other programs.)
pub fn file(exe: Option<&Path>, temp: &Path) -> io::Result<PathBuf> {
    if let Some(f) = exe.and_then(Path::parent).map(|d| d.join(FILE)).filter(|f| f.is_file()) {
        return Ok(f);
    }
    let f = temp.join("Glide licenses.txt");
    std::fs::write(&f, TEXT.replace("\r\n", "\n").replace('\n', "\r\n"))?;
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_what_is_in_the_program() {
        for x in ["MIT License", "In Glide for Windows", "In Glide for Linux", "egui ", "Inter (font)", "Rust's standard library", "SIL OPEN FONT LICENSE", "GNU LESSER GENERAL PUBLIC LICENSE", "END OF TERMS AND CONDITIONS"] {
            assert!(TEXT.contains(x), "{x}");
        }
    }

    #[test]
    fn the_file_next_to_the_program_or_a_new_one() {
        let dir = std::env::temp_dir().join(format!("glide-licenses-{}", std::process::id()));
        let (app, temp) = (dir.join("app"), dir.join("temp"));
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&temp).unwrap();
        let exe = app.join("Glide.exe");
        let made = file(Some(&exe), &temp).unwrap();
        assert!(made.starts_with(&temp));
        assert_eq!(std::fs::read_to_string(&made).unwrap().replace("\r\n", "\n"), TEXT.replace("\r\n", "\n"));
        std::fs::write(app.join(FILE), "x").unwrap();
        assert_eq!(file(Some(&exe), &temp).unwrap(), app.join(FILE));
        assert_eq!(file(None, &temp).unwrap(), made);
        assert!(file(None, &dir.join("missing")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
