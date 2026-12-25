//! This PC's network adapters: the networks it is in, and the cards it may be woken through
//! (docs/PROTOCOL.md §12.3).

use crate::power::{Card, Network, CARD_UNKNOWN, CARD_WIFI, CARD_WIRED, WAKE_OFF, WAKE_ON, WAKE_UNKNOWN};
use std::net::Ipv4Addr;
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

pub struct Adapter {
    /// As in the Device Manager.
    pub device: String,
    pub up: bool,
    pub mac: Option<[u8; 6]>,
    /// `CARD_*`; unknown for what isn't a card in this PC (Hyper-V, VPNs).
    pub kind: u8,
    pub networks: Vec<Network>,
}

/// Empty if Windows doesn't say.
pub fn list() -> Vec<Adapter> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 16 * 1024u32;
    for _ in 0..3 {
        // u64 elements: the list is 8-byte aligned.
        let mut buf = vec![0u64; size as usize / 8 + 1];
        let first = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `buf` holds `size` bytes.
        let r = unsafe { GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(first), &mut size) };
        if r == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        let mut out = Vec::new();
        // SAFETY: on success the list lives in `buf`, linked by `Next`, ending in null.
        let mut next = if r == ERROR_SUCCESS.0 { unsafe { first.as_ref() } } else { None };
        while let Some(a) = next {
            if a.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
                // SAFETY: as above; the adapter's strings and addresses live in the list too.
                out.push(unsafe { adapter(a) });
            }
            // SAFETY: as above.
            next = unsafe { a.Next.as_ref() };
        }
        return out;
    }
    Vec::new()
}

/// # Safety
/// `a` is an entry of a list that `GetAdaptersAddresses` made and that still exists.
unsafe fn adapter(a: &IP_ADAPTER_ADDRESSES_LH) -> Adapter {
    // VPNs: WireGuard and others with Wintun, OpenVPN's, and the ones built into Windows.
    let tunnel = matches!(a.IfType, IF_TYPE_PROP_VIRTUAL | IF_TYPE_TUNNEL | IF_TYPE_PPP);
    let mut networks = Vec::new();
    let mut next = a.FirstUnicastAddress.as_ref();
    while let Some(u) = next {
        if let Some(sa) = u.Address.lpSockaddr.as_ref().filter(|sa| sa.sa_family == AF_INET) {
            let v4 = std::ptr::from_ref(sa).cast::<SOCKADDR_IN>().read_unaligned();
            networks.push(Network { ip: Ipv4Addr::from(u32::from_be(v4.sin_addr.S_un.S_addr)), prefix: u.OnLinkPrefixLength, tunnel });
        }
        next = u.Next.as_ref();
    }
    let mut row = MIB_IF_ROW2 { InterfaceLuid: a.Luid, ..Default::default() };
    // Bit 0 of the flags: HardwareInterface.
    let hardware = GetIfEntry2(&mut row) == ERROR_SUCCESS && row.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
    Adapter {
        device: a.Description.to_string().unwrap_or_default(),
        up: a.OperStatus == IfOperStatusUp,
        mac: (a.PhysicalAddressLength == 6).then(|| a.PhysicalAddress[..6].try_into().unwrap()),
        kind: match a.IfType {
            IF_TYPE_ETHERNET_CSMACD if hardware => CARD_WIRED,
            IF_TYPE_IEEE80211 => CARD_WIFI,
            _ => CARD_UNKNOWN,
        },
        networks,
    }
}

/// The cards for `PowerCaps`. `may_wake`: the devices that Windows lets wake this PC (`powercfg
/// /devicequery wake_armed`), None if it didn't say.
pub fn cards(all: &[Adapter], may_wake: Option<&[String]>) -> Vec<Card> {
    let wake = |a: &Adapter| match may_wake {
        // A virtual one isn't what gets woken.
        Some(l) if a.kind != CARD_UNKNOWN => if l.contains(&a.device) { WAKE_ON } else { WAKE_OFF },
        _ => WAKE_UNKNOWN,
    };
    let of = |a: &Adapter| Some(Card { mac: a.mac?, kind: a.kind, wake: wake(a), ip: a.networks.first()?.ip });
    all.iter().filter(|a| a.up).filter_map(of).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_cards() {
        let a = |device: &str, kind, up| Adapter { device: device.into(), up, mac: Some([2, 0, 0, 0, 0, 1]), kind, networks: vec![Network { ip: [10, 0, 0, 1].into(), prefix: 24, tunnel: false }] };
        let all = [a("Fast Ethernet", CARD_WIRED, true), a("Wi-Fi 9", CARD_WIFI, true), a("vEthernet", CARD_UNKNOWN, true), a("Off", CARD_WIRED, false)];
        let wake = |l: Option<&[String]>| cards(&all, l).iter().map(|c| c.wake).collect::<Vec<_>>();
        assert_eq!(wake(None), [WAKE_UNKNOWN; 3]);
        assert_eq!(wake(Some(&["Fast Ethernet".into(), "HID mouse".into()])), [WAKE_ON, WAKE_OFF, WAKE_UNKNOWN]);
    }

    #[test]
    fn this_pc_can_be_asked() {
        for a in list() {
            assert!(a.networks.iter().all(|n| !n.ip.is_loopback() && n.prefix <= 32), "{}", a.device);
        }
    }
}
