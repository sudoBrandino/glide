use super::*;

#[test]
fn only_the_registered_msi_program_in_the_known_folder() {
    let root = r"D:\Program Files";
    assert_eq!(glide_exe(root, r"d:\PROGRAM FILES\Glide\").as_deref(), Some(r"D:\Program Files\Glide\Glide.exe"));
    assert_eq!(glide_exe(r"C:\Program Files\", r"C:\Program Files\Glide").as_deref(), Some(r"C:\Program Files\Glide\Glide.exe"));
    for marker in [
        "",
        r"%ProgramFiles%\Glide",
        r"C:\Program Files\Glide",
        r"D:\Program Files\Glide old",
        r"D:\Program Files\Glide\Other",
        r"D:\Users\Example\AppData\Local\Glide",
        r"D:\Program Files\Glide\..\Glide",
        r"\\server\share\Glide",
    ] {
        assert_eq!(glide_exe(root, marker), None, "{marker}");
    }
}

#[test]
fn the_marker_alone_cannot_authorize_an_ambiguous_path() {
    for root in [
        "", "C:", r"C:\", r"\Program Files", r"X:Program Files", r"%ProgramFiles%",
        r"\\server\share", r"\\?\C:\Program Files", r"\\.\C:\Program Files",
        r"C:\Apps\..\Programs", r"C:\.\Programs", r"C:\Apps.\Programs",
        r"C:\Apps \Programs", r"C:\Apps\\Programs", r"C:\Apps/Programs",
        r"C:\Apps:stream", "C:\\Apps\0Other",
    ] {
        assert_eq!(glide_exe(root, &format!(r"{root}\Glide")), None, "{root}");
    }
}
