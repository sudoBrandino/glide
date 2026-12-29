//! What Windows must know about each of the two services so that they have no more rights than they need. The installer
//! sets it, and the service checks it at each start: when an update fails, Windows Installer brings the old services back, but
//! without this. What counts is what the running process has: Windows gives it that once, when it starts. Without Windows calls.

/// Windows' numbers for how a service carries its own name (`SERVICE_SID_TYPE_...`). `RESTRICTED`: the process can also write
/// only where that name may.
const UNRESTRICTED: u32 = 1;
const RESTRICTED: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rights {
    pub sid: u32,
    /// Windows takes all others away from the process.
    pub privileges: Vec<String>,
}

/// The one that runs as SYSTEM. The last two are for the programs that it starts in the user's session.
pub fn service() -> Rights {
    rights(UNRESTRICTED, &["SeTcbPrivilege", "SeChangeNotifyPrivilege", "SeAssignPrimaryTokenPrivilege", "SeIncreaseQuotaPrivilege"])
}

pub fn broker() -> Rights {
    rights(RESTRICTED, &["SeChangeNotifyPrivilege"])
}

fn rights(sid: u32, privileges: &[&str]) -> Rights {
    Rights { sid, privileges: privileges.iter().map(|p| p.to_string()).collect() }
}

/// Windows' fixed numbers for these names (`SE_..._PRIVILEGE`). To ask Windows for a name takes a call to another process, which
/// can fail while the PC starts.
const NUMBERS: [(&str, u64); 4] = [("SeAssignPrimaryTokenPrivilege", 3), ("SeIncreaseQuotaPrivilege", 5), ("SeTcbPrivilege", 7), ("SeChangeNotifyPrivilege", 23)];

/// What a running process has, by its own token.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Token {
    /// The SIDs of its groups that count for what it may do. Not those that only forbid.
    pub groups: Vec<String>,
    /// The SIDs that restrict what it may write.
    pub restricting: Vec<String>,
    /// Windows' numbers of its privileges, turned on or not: a program can turn on what it has.
    pub privileges: Vec<u64>,
}

impl Rights {
    /// Whether a process with this token is limited like that. `own`: the service's own SID. What is wrong, if not.
    pub fn limits(&self, own: &str, t: &Token) -> Result<(), String> {
        // With another list than its own, it could write where that one may.
        let list = if self.sid == RESTRICTED { &t.restricting } else { &t.groups };
        if !list.iter().any(|g| g == own) {
            return Err(if self.sid == RESTRICTED { "it can write wherever its account may" } else { "it doesn't have its own name" }.into());
        }
        let may = |n: &u64| NUMBERS.iter().any(|(name, number)| number == n && self.privileges.iter().any(|p| p == name));
        let more: Vec<_> = t.privileges.iter().filter(|n| !may(n)).map(u64::to_string).collect();
        if more.is_empty() { Ok(()) } else { Err(format!("it has more privileges than it should (numbers {})", more.join(", "))) }
    }

    /// Windows may give the list in another order.
    pub fn same(&self, other: &Rights) -> bool {
        let sorted = |r: &Rights| {
            let mut p = r.privileges.clone();
            p.sort();
            p
        };
        self.sid == other.sid && sorted(self) == sorted(other)
    }

    /// The list as Windows takes it: each name ends with 0, and the list with another one.
    pub fn list(&self) -> Vec<u16> {
        self.privileges.iter().flat_map(|p| p.encode_utf16().chain([0])).chain([0]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packaging(file: &str) -> String {
        std::fs::read_to_string(format!("{}/../packaging/windows/wix/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[test]
    fn the_installer_sets_the_same() {
        let wxs = packaging("SecureScreens.wxs");
        for (name, sid, want) in [("GlideSecure", "unrestricted", service()), ("GlideSecureBroker", "restricted", broker())] {
            let from = wxs.split(&format!("<ServiceConfig ServiceName=\"{name}\"")).nth(1).unwrap().split("</ServiceConfig>").next().unwrap();
            assert!(from.contains(&format!("ServiceSid=\"{sid}\"")), "{from}");
            let names: Vec<_> = from.split("<RequiredPrivilege Name=\"").skip(1).map(|p| p.split('"').next().unwrap()).collect();
            assert_eq!(names, want.privileges);
        }
    }

    /// Otherwise an update that fails would leave no Glide at all, and the lock screen turned off.
    #[test]
    fn an_update_that_fails_brings_the_old_version_back() {
        let wxs = packaging("Glide.wxs");
        let (before, rest) = wxs.split_once("<MajorUpgrade").expect("MajorUpgrade element");
        let tag = rest.split_once('>').expect("closing >").0;
        assert!(tag.contains("Schedule=\"afterInstallInitialize\""), "<MajorUpgrade{tag}>");
        assert!(!rest.contains("<MajorUpgrade"), "expected a single unconditional MajorUpgrade element");
        assert_eq!(before.matches("<?if").count(), before.matches("<?endif?>").count(), "MajorUpgrade must not be gated behind a conditional");
    }

    #[test]
    fn what_differs_is_noticed() {
        let lost = Rights { sid: 0, privileges: vec![] };
        assert!(!lost.same(&service()) && !lost.same(&broker()) && !service().same(&broker()));
        let mut other = service();
        other.privileges.reverse();
        assert!(other.same(&service()));
        other.privileges.push("SeDebugPrivilege".into());
        assert!(!other.same(&service()));
        assert!(!Rights { sid: UNRESTRICTED, ..broker() }.same(&broker()));
    }

    const OWN: &str = "S-1-5-80-1";

    fn numbers(r: &Rights) -> Vec<u64> {
        r.privileges.iter().map(|p| NUMBERS.iter().find(|(n, _)| n == p).expect("every name has its number").1).collect()
    }

    #[test]
    fn a_running_service_needs_its_name_and_no_other_privilege() {
        let good = Token { groups: vec!["S-1-5-32-544".into(), OWN.into()], restricting: vec![], privileges: numbers(&service()) };
        assert_eq!(service().limits(OWN, &good), Ok(()));
        assert_eq!(service().limits(OWN, &Token { privileges: vec![7, 23], ..good.clone() }), Ok(()), "fewer are no danger");
        for groups in [vec![], vec!["S-1-5-32-544".to_string()], vec![format!("{OWN}0")]] {
            assert!(service().limits(OWN, &Token { groups, ..good.clone() }).is_err());
        }
        assert!(service().limits(OWN, &Token { groups: vec![], restricting: vec![OWN.into()], ..good.clone() }).is_err(), "a list that only restricts gives it no name");
        // SeDebug, SeLoadDriver, SeTakeOwnership, SeImpersonate, and one that has the number of a good one in it.
        for more in [20, 10, 9, 29, 23 | 1 << 32] {
            let mut t = good.clone();
            t.privileges.push(more);
            let why = service().limits(OWN, &t).unwrap_err();
            assert!(why.ends_with(&format!("(numbers {more})")), "{why}");
        }
    }

    #[test]
    fn a_running_broker_needs_its_limits_and_no_other_privilege() {
        // Everyone, its sign-in, what any such process may write, and its own name.
        let good = Token { groups: vec![], restricting: ["S-1-1-0", "S-1-5-5-0-9", "S-1-5-33", OWN].map(String::from).into(), privileges: vec![23] };
        assert_eq!(numbers(&broker()), [23]);
        assert_eq!(broker().limits(OWN, &good), Ok(()));
        assert_eq!(broker().limits(OWN, &Token { privileges: vec![], ..good.clone() }), Ok(()));
        // Its name alone limits nothing.
        assert!(broker().limits(OWN, &Token { groups: vec![OWN.into()], restricting: vec![], ..good.clone() }).is_err());
        for other in ["S-1-1-0".to_string(), format!("{OWN}0"), "S-1-5-80".into()] {
            assert!(broker().limits(OWN, &Token { restricting: vec![other], ..good.clone() }).is_err(), "limited like another one");
        }
        // SeImpersonate and SeCreateGlobal, which every service gets without a list, and what only the other service may have.
        for more in [29, 30, 7, 3, 5] {
            assert!(broker().limits(OWN, &Token { privileges: vec![23, more], ..good.clone() }).is_err(), "{more}");
        }
    }

    #[test]
    fn the_list_ends_twice() {
        let two = rights(1, &["Ab", "C"]);
        assert_eq!(two.list(), [65, 98, 0, 67, 0, 0]);
    }
}
