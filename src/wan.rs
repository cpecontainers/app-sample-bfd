//! The WAN as the probe needs it: the interface, its leased address, and
//! the upstream router's address and MAC. Read from the kernel each time,
//! since a renew can change any of them.

use std::fs;
use std::net::{Ipv4Addr, UdpSocket};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub struct Wan {
    pub interface: String,
    pub index: u32,
    pub address: Ipv4Addr,
    pub router: Ipv4Addr,
    pub router_mac: [u8; 6],
}

/// The interface and router of the IPv4 default route with the lowest
/// metric, from /proc/net/route. `only` restricts it to one interface.
pub fn default_route(table: &str, only: Option<&str>) -> Option<(String, Ipv4Addr)> {
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            // Iface Destination Gateway Flags RefCnt Use Metric Mask ...
            if f.len() < 8 || f[1] != "00000000" || f[7] != "00000000" {
                return None;
            }
            let flags = u16::from_str_radix(f[3], 16).ok()?;
            // RTF_UP and RTF_GATEWAY.
            if flags & 0x3 != 0x3 || only.is_some_and(|i| i != f[0]) {
                return None;
            }
            // The kernel prints the address's network-order bytes as a host
            // integer, so its native bytes are the address on any CPU.
            let gw = u32::from_str_radix(f[2], 16).ok()?;
            let metric: u32 = f[6].parse().ok()?;
            Some((metric, f[0].to_string(), Ipv4Addr::from(gw.to_ne_bytes())))
        })
        .min_by_key(|(metric, _, _)| *metric)
        .map(|(_, iface, gw)| (iface, gw))
}

/// A complete entry for `ip` on `iface` in /proc/net/arp.
pub fn neighbour(table: &str, ip: Ipv4Addr, iface: &str) -> Option<[u8; 6]> {
    table.lines().skip(1).find_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        // IP HWtype Flags HWaddress Mask Device; flag 0x2 is complete.
        if f.len() < 6 || f[0] != ip.to_string() || f[5] != iface || f[2] != "0x2" {
            return None;
        }
        parse_mac(f[3])
    })
}

pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let mut mac = [0u8; 6];
    let mut parts = s.trim().split(':');
    for b in &mut mac {
        *b = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    parts.next().is_none().then_some(mac)
}

/// The first IPv4 address on an interface.
fn address(iface: &str) -> Option<Ipv4Addr> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `list`, freed below; entries are read only
    // while it is alive.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return None;
        }
        let mut found = None;
        let mut cur = list;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_addr.is_null()
                && i32::from((*ifa.ifa_addr).sa_family) == libc::AF_INET
                && std::ffi::CStr::from_ptr(ifa.ifa_name).to_str() == Ok(iface)
            {
                let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                found = Some(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)));
                break;
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(list);
        found
    }
}

fn index(iface: &str) -> Option<u32> {
    let name = std::ffi::CString::new(iface).ok()?;
    // SAFETY: a valid C string.
    let i = unsafe { libc::if_nametoindex(name.as_ptr()) };
    (i != 0).then_some(i)
}

/// The WAN now, or why it cannot be found. `only` names the interface
/// when the default route is not the one to check.
pub fn find(only: Option<&str>) -> Result<Wan, String> {
    let routes =
        fs::read_to_string("/proc/net/route").map_err(|e| format!("/proc/net/route: {e}"))?;
    let (interface, router) =
        default_route(&routes, only).ok_or("no IPv4 default route".to_string())?;
    let address = address(&interface).ok_or(format!("no IPv4 address on {interface}"))?;
    let index = index(&interface).ok_or(format!("no index for {interface}"))?;
    let arp = |_: ()| {
        fs::read_to_string("/proc/net/arp")
            .ok()
            .and_then(|t| neighbour(&t, router, &interface))
    };
    let router_mac = match arp(()) {
        Some(m) => m,
        None => {
            // Anything sent to the router makes the kernel resolve it.
            if let Ok(s) = UdpSocket::bind("0.0.0.0:0") {
                let _ = s.send_to(&[0], (router, 9));
            }
            std::thread::sleep(Duration::from_millis(300));
            arp(()).ok_or(format!("{router} on {interface} did not answer ARP"))?
        }
    };
    Ok(Wan {
        interface,
        index,
        address,
        router,
        router_mac,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// /proc/net/route as this CPU's kernel would print it.
    fn routes() -> String {
        let hex = |a: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(a));
        format!(
            "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
             erouter0\t00000000\t{}\t0003\t0\t0\t10\t00000000\t0\t0\t0\n\
             brlan0\t{}\t00000000\t0001\t0\t0\t0\t{}\t0\t0\t0\n\
             eth9\t00000000\t{}\t0003\t0\t0\t5\t00000000\t0\t0\t0\n",
            hex([10, 1, 1, 1]),
            hex([10, 0, 0, 0]),
            hex([255, 255, 255, 0]),
            hex([192, 168, 2, 1]),
        )
    }

    #[test]
    fn the_default_route_with_the_lowest_metric() {
        assert_eq!(
            default_route(&routes(), None),
            Some(("eth9".to_string(), Ipv4Addr::new(192, 168, 2, 1)))
        );
        assert_eq!(
            default_route(&routes(), Some("erouter0")),
            Some(("erouter0".to_string(), Ipv4Addr::new(10, 1, 1, 1)))
        );
        assert_eq!(default_route(&routes(), Some("brlan0")), None);
    }

    #[test]
    fn a_complete_neighbour_entry_on_the_interface() {
        let arp = "\
IP address       HW type     Flags       HW address            Mask     Device
10.1.1.1         0x1         0x2         02:00:5e:00:01:01     *        erouter0
10.1.1.7         0x1         0x0         00:00:00:00:00:00     *        erouter0
";
        let r = Ipv4Addr::new(10, 1, 1, 1);
        assert_eq!(
            neighbour(arp, r, "erouter0"),
            parse_mac("02:00:5e:00:01:01")
        );
        assert_eq!(neighbour(arp, r, "eth1"), None);
        assert_eq!(neighbour(arp, Ipv4Addr::new(10, 1, 1, 7), "erouter0"), None);
    }
}
