use super::*;

/// Read-only. Exercise both types of handle used by the MSI checks on Windows, including
/// reopening a protected executable while the caller holds it. No launch or USB hardware.
#[test]
fn reads_the_program_files_path_and_a_protected_executable() {
    let root = program_files().unwrap();
    let dir = root.join("Glide");
    let exe = logic::install::glide_exe(root.to_str().unwrap(), dir.to_str().unwrap()).unwrap();
    assert_eq!(Path::new(&exe), dir.join("Glide.exe"));
    for p in root.ancestors() {
        checked_file(p, logic::ANCESTOR_RIGHTS, false).unwrap();
    }
    let program = windows_dir().join(r"System32\where.exe");
    let _caller = checked_file(&program, logic::WRITE_RIGHTS, true).unwrap();
    let _child = checked_file(&program, logic::WRITE_RIGHTS, true).unwrap();
}
