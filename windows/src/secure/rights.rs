//! What Windows must know about each of the two services so that they have no more rights than they need. The installer
//! sets it, and the service checks it at each start: when an update fails, Windows Installer brings the old services back, but
//! without this. Without Windows calls.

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

impl Rights {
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
        let secure = wxs.split("<?ifdef Secure?>").nth(1).unwrap().split("<?else?>").next().unwrap();
        assert!(secure.contains("<?define RemoveOld = afterInstallInitialize?>"), "{secure}");
        assert!(wxs.contains("<MajorUpgrade Schedule=\"$(var.RemoveOld)\""));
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

    #[test]
    fn the_list_ends_twice() {
        let two = rights(1, &["Ab", "C"]);
        assert_eq!(two.list(), [65, 98, 0, 67, 0, 0]);
    }
}
