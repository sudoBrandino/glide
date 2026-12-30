use super::*;

#[test]
fn repair_and_store_never_look_for_a_program_to_elevate() {
    let repair = SetupArgs { rule: Some(WslChoice::BlockAll), ..Default::default() };
    let share = SetupArgs { bind: vec![Bind::new("1-1", 1, 2).unwrap()], ..repair.clone() };
    let never = || -> Option<()> { panic!("unexpected MSI lookup") };
    assert_eq!(repair.elevation_program(false, never), Ok(None));
    assert_eq!(repair.elevation_program(true, never), Err(EXIT_PACKAGED));
    assert_eq!(share.elevation_program(true, never), Err(EXIT_PACKAGED));
}

#[test]
fn sharing_and_every_way_to_stop_sharing_require_a_checked_program() {
    for command in [
        "--rule block --bind 1-1 1234:abcd",
        "--unbind 1-1",
        "--unbind-guid 12345678-1234-1234-1234-123456789abc",
        "--unbind-all",
        "--rule keep-wsl --unbind-all",
    ] {
        let args = parse(&format!("--usb-setup {command}").split_whitespace().map(String::from).collect::<Vec<_>>()).unwrap();
        let checked = r"C:\Program Files\Glide\Glide.exe";
        assert_eq!(args.elevation_program(false, || Some(checked)), Ok(Some(checked)));
        assert_eq!(args.elevation_program(false, || None::<()>), Err(EXIT_NEEDS_MSI));
    }
    let advice = exit_text(Some(EXIT_NEEDS_MSI));
    assert!(advice.contains("MSI") && advice.contains("Program Files") && advice.contains("still shared"));
    assert!(!advice.to_ascii_lowercase().contains("repair"));
    assert!(!is_caveat(EXIT_NEEDS_MSI));
}

#[test]
fn install_directories_and_their_parents_reject_changes_to_attributes() {
    for mask in [0x10, 0x100, 0x4000_0000] {
        let ace = Ace { allow: true, inherit_only: false, mask, sid: "S-1-5-32-545".into() };
        for rights in [WRITE_RIGHTS, ANCESTOR_RIGHTS] {
            assert!(untrusted_writer("S-1-5-18", Some(std::slice::from_ref(&ace)), rights).is_some());
        }
    }
}
