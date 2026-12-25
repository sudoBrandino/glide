//! Dates as this computer writes them.

/// "2026-11-06" as the user's own settings write a short date. Anything else stays as it is.
pub fn day(iso: &str) -> String {
    parts(iso).and_then(|(y, m, d)| system(y, m, d)).unwrap_or_else(|| iso.into())
}

/// The year, month and day of a date that is written like that and nothing more.
fn parts(iso: &str) -> Option<(u16, u8, u8)> {
    let b = iso.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit()) {
        return None;
    }
    let (y, m, d) = (iso[..4].parse().ok()?, iso[5..7].parse().ok()?, iso[8..].parse().ok()?);
    ((1601..=9999).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d)).then_some((y, m, d))
}

#[cfg(windows)]
fn system(y: u16, m: u8, d: u8) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::Globalization::{GetDateFormatEx, DATE_SHORTDATE};
    let t = SYSTEMTIME { wYear: y, wMonth: m.into(), wDay: d.into(), ..Default::default() };
    let mut text = [0u16; 80];
    // SAFETY: the date lives for the call, and the text's room is the slice's own. A null name is the user's locale.
    let n = unsafe { GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, Some(&t), PCWSTR::null(), Some(&mut text), PCWSTR::null()) };
    // With the zero at its end. None at all: not a date.
    let text = String::from_utf16_lossy(text.get(..usize::try_from(n).ok()?.checked_sub(1)?)?);
    (!text.is_empty()).then_some(text)
}

#[cfg(target_os = "linux")]
fn system(y: u16, m: u8, d: u8) -> Option<String> {
    let set = |k| std::env::var(k).ok().filter(|v| !v.is_empty());
    let name = set("LC_ALL").or_else(|| set("LC_TIME")).or_else(|| set("LANG"))?;
    // Without a language the year has two digits, and which number is the month is anyone's guess.
    if ["C", "POSIX"].contains(&name.split('.').next().unwrap_or_default()) {
        return None;
    }
    in_locale(&name, y, m, d)
}

#[cfg(target_os = "linux")]
fn in_locale(name: &str, y: u16, m: u8, d: u8) -> Option<String> {
    let name = std::ffi::CString::new(name).ok()?;
    let mut text = [0u8; 80];
    // SAFETY: a `tm` may be all zeros. The locale is checked before it is used and freed once, and
    // `strftime_l` writes at most as many bytes as it is told.
    let n = unsafe {
        let locale = libc::newlocale(libc::LC_ALL_MASK, name.as_ptr(), std::ptr::null_mut());
        if locale.is_null() {
            return None;
        }
        let mut t: libc::tm = std::mem::zeroed();
        (t.tm_year, t.tm_mon, t.tm_mday) = (i32::from(y) - 1900, i32::from(m) - 1, d.into());
        let n = libc::strftime_l(text.as_mut_ptr().cast(), text.len(), c"%x".as_ptr(), &t, locale);
        libc::freelocale(locale);
        n
    };
    String::from_utf8(text[..n].to_vec()).ok().filter(|s| !s.is_empty())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn system(_: u16, _: u8, _: u8) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_keeps_its_numbers() {
        let s = day("2026-11-06");
        assert!(s.contains("26") && s.contains('6'), "{s}");
        for other in ["", "Unknown", "2026-13-06", "2026-11-00", "2026-11-06T10:00:00Z", "2026/11/06", "äöü-1-06"] {
            assert_eq!(day(other), other);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_locale_that_is_not_there_changes_nothing() {
        assert_eq!(in_locale("xx_XX.UTF-8", 2026, 11, 6), None);
        assert_eq!(in_locale("C.UTF-8", 2026, 11, 6).as_deref(), Some("11/06/26"));
        // Only where it is installed.
        assert!(in_locale("en_US.UTF-8", 2026, 11, 6).is_none_or(|s| s == "11/06/2026"));
    }
}
