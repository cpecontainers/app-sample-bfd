//! Getting BFD packets on and off the WAN.
//!
//! Single-hop BFD (RFC 5881) is ordinary UDP between the gateway's leased
//! address and the BNG on port 3784, sent with TTL 255, and a received
//! packet counts only if it also arrived with TTL 255: proof it came from
//! the next hop.
//!
//! Unaffiliated BFD Echo (RFC 9747) is a BFD packet on port 3785 addressed
//! to the gateway's own address and sent to the BNG's MAC, which routes it
//! back with TTL 254. The kernel would deliver a packet for a local
//! address to itself without it leaving, and drops one that comes back
//! with a local source, so echo uses a packet socket on the WAN interface.
//! So does single-hop BFD on receive, past the gateway's firewall. Both
//! need CAP_NET_RAW in the gateway's network namespace.

use crate::bfd;
use std::io;
use std::mem;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::os::fd::AsRawFd;
use std::time::Duration;

const ETH_P_IP: u16 = 0x0800;

fn os<T: PartialOrd + Default>(r: T) -> io::Result<T> {
    if r < T::default() {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

fn setsockopt(fd: i32, level: i32, name: i32, value: i32) -> io::Result<()> {
    // SAFETY: an int option, its size given.
    os(unsafe {
        libc::setsockopt(
            fd,
            level,
            name,
            &value as *const i32 as *const libc::c_void,
            mem::size_of::<i32>() as u32,
        )
    })
    .map(|_| ())
}

/// A single-hop session's sockets. Packets go out from the session's fixed
/// source port on an ordinary UDP socket. They come in on a packet socket:
/// a gateway's firewall drops input by default, and BFD's replies, from the
/// BNG's own source port to 3784, match no flow connection tracking knows,
/// so an ordinary socket on 3784 would never see them. A UDP socket stays
/// bound to 3784 all the same, so that where the firewall lets them in the
/// kernel does not answer with ICMP port unreachable; it is drained unread.
pub struct Control {
    tx: UdpSocket,
    rx: UdpSocket,
    tap: Tap,
    local: Ipv4Addr,
    peer: SocketAddrV4,
}

impl Control {
    pub fn open(local: Ipv4Addr, peer: Ipv4Addr, src_port: u16, index: u32) -> io::Result<Control> {
        let tx = UdpSocket::bind((local, src_port))?;
        setsockopt(tx.as_raw_fd(), libc::IPPROTO_IP, libc::IP_TTL, 255)?;
        // DSCP CS6, as BFD is usually marked.
        setsockopt(tx.as_raw_fd(), libc::IPPROTO_IP, libc::IP_TOS, 0xc0)?;
        let rx = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, bfd::CONTROL_PORT))?;
        rx.set_nonblocking(true)?;
        Ok(Control {
            tx,
            rx,
            tap: Tap::open(index, bfd::CONTROL_PORT)?,
            local,
            peer: SocketAddrV4::new(peer, bfd::CONTROL_PORT),
        })
    }

    pub fn send(&self, p: &bfd::Packet) -> io::Result<()> {
        self.tx.send_to(&p.encode(), self.peer).map(|_| ())
    }

    pub fn fd(&self) -> i32 {
        self.tap.fd
    }

    /// One packet from the peer to this end that arrived with TTL 255
    /// (RFC 5881 section 5), if one is waiting. Anything else is dropped.
    pub fn recv(&self) -> io::Result<Option<bfd::Packet>> {
        let mut scratch = [0u8; 64];
        while self.rx.recv(&mut scratch).is_ok() {}
        let mut buf = [0u8; 256];
        while let Some(n) = self.tap.recv(&mut buf)? {
            if let Some((src, dst, 255, payload)) = parse(&buf[..n], bfd::CONTROL_PORT) {
                if src == *self.peer.ip() && dst == self.local {
                    return Ok(bfd::Packet::decode(payload));
                }
            }
        }
        Ok(None)
    }
}

fn checksum(b: &[u8], initial: u32) -> u16 {
    let mut s = initial
        + b.chunks(2)
            .map(|c| u32::from(u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])))
            .sum::<u32>();
    while s > 0xffff {
        s = (s & 0xffff) + (s >> 16);
    }
    !(s as u16)
}

/// The IPv4 and UDP headers around one echo packet, TTL 255, addressed
/// from and to `own`.
pub fn echo_frame(own: Ipv4Addr, src_port: u16, id: u16, payload: &[u8]) -> Vec<u8> {
    let udp_len = 8 + payload.len();
    let total = 20 + udp_len;
    let mut p = Vec::with_capacity(total);
    p.extend_from_slice(&[0x45, 0xc0]);
    p.extend_from_slice(&(total as u16).to_be_bytes());
    p.extend_from_slice(&id.to_be_bytes());
    p.extend_from_slice(&[0x40, 0x00, 255, 17, 0, 0]);
    p.extend_from_slice(&own.octets());
    p.extend_from_slice(&own.octets());
    let sum = checksum(&p, 0);
    p[10..12].copy_from_slice(&sum.to_be_bytes());
    let start = p.len();
    p.extend_from_slice(&src_port.to_be_bytes());
    p.extend_from_slice(&bfd::ECHO_PORT.to_be_bytes());
    p.extend_from_slice(&(udp_len as u16).to_be_bytes());
    p.extend_from_slice(&[0, 0]);
    p.extend_from_slice(payload);
    let mut pseudo = Vec::with_capacity(12);
    pseudo.extend_from_slice(&own.octets());
    pseudo.extend_from_slice(&own.octets());
    pseudo.extend_from_slice(&[0, 17]);
    pseudo.extend_from_slice(&(udp_len as u16).to_be_bytes());
    let init: u32 = pseudo
        .chunks(2)
        .map(|c| u32::from(u16::from_be_bytes([c[0], c[1]])))
        .sum();
    let sum = checksum(&p[start..], init);
    p[start + 6..start + 8].copy_from_slice(&(if sum == 0 { 0xffff } else { sum }).to_be_bytes());
    p
}

/// The source, destination, TTL and UDP payload of an IPv4 UDP packet to
/// `port`.
pub fn parse(packet: &[u8], port: u16) -> Option<(Ipv4Addr, Ipv4Addr, u8, &[u8])> {
    let ihl = usize::from(packet.first()? & 0x0f) * 4;
    if packet.first()? >> 4 != 4 || *packet.get(9)? != 17 || ihl < 20 {
        return None;
    }
    let addr = |i: usize| -> Option<Ipv4Addr> {
        Some(Ipv4Addr::new(
            *packet.get(i)?,
            *packet.get(i + 1)?,
            *packet.get(i + 2)?,
            *packet.get(i + 3)?,
        ))
    };
    let udp = packet.get(ihl..)?;
    if u16::from_be_bytes([*udp.get(2)?, *udp.get(3)?]) != port {
        return None;
    }
    Some((addr(12)?, addr(16)?, *packet.get(8)?, udp.get(8..)?))
}

/// The TTL and BFD payload of a looped-back echo packet for `own`.
pub fn echo_parse(packet: &[u8], own: Ipv4Addr) -> Option<(u8, &[u8])> {
    match parse(packet, bfd::ECHO_PORT)? {
        (_, dst, ttl, payload) if dst == own => Some((ttl, payload)),
        _ => None,
    }
}

/// A packet socket on one interface that sees only UDP to one port.
struct Tap {
    fd: i32,
    index: u32,
}

impl Drop for Tap {
    fn drop(&mut self) {
        // SAFETY: a descriptor this struct owns.
        unsafe { libc::close(self.fd) };
    }
}

fn link(index: u32, mac: Option<&[u8; 6]>) -> libc::sockaddr_ll {
    // SAFETY: an all-zero sockaddr_ll is valid.
    let mut sa: libc::sockaddr_ll = unsafe { mem::zeroed() };
    sa.sll_family = libc::AF_PACKET as u16;
    sa.sll_protocol = ETH_P_IP.to_be();
    sa.sll_ifindex = index as i32;
    if let Some(m) = mac {
        sa.sll_halen = 6;
        sa.sll_addr[..6].copy_from_slice(m);
    }
    sa
}

impl Tap {
    fn open(index: u32, port: u16) -> io::Result<Tap> {
        // SAFETY: plain socket calls; every pointer passed outlives the call.
        unsafe {
            let fd = os(libc::socket(
                libc::AF_PACKET,
                libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
                i32::from(ETH_P_IP.to_be()),
            ))?;
            let s = Tap { fd, index };
            let mut code = [
                libc::sock_filter {
                    code: 0x30,
                    jt: 0,
                    jf: 0,
                    k: 9,
                },
                libc::sock_filter {
                    code: 0x15,
                    jt: 0,
                    jf: 6,
                    k: 17,
                },
                libc::sock_filter {
                    code: 0x28,
                    jt: 0,
                    jf: 0,
                    k: 6,
                },
                libc::sock_filter {
                    code: 0x45,
                    jt: 4,
                    jf: 0,
                    k: 0x1fff,
                },
                libc::sock_filter {
                    code: 0xb1,
                    jt: 0,
                    jf: 0,
                    k: 0,
                },
                libc::sock_filter {
                    code: 0x48,
                    jt: 0,
                    jf: 0,
                    k: 2,
                },
                libc::sock_filter {
                    code: 0x15,
                    jt: 0,
                    jf: 1,
                    k: u32::from(port),
                },
                libc::sock_filter {
                    code: 0x06,
                    jt: 0,
                    jf: 0,
                    k: 0xffff,
                },
                libc::sock_filter {
                    code: 0x06,
                    jt: 0,
                    jf: 0,
                    k: 0,
                },
            ];
            let prog = libc::sock_fprog {
                len: code.len() as u16,
                filter: code.as_mut_ptr(),
            };
            os(libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ATTACH_FILTER,
                &prog as *const _ as *const libc::c_void,
                mem::size_of::<libc::sock_fprog>() as u32,
            ))?;
            let sa = link(index, None);
            os(libc::bind(
                fd,
                &sa as *const _ as *const libc::sockaddr,
                mem::size_of::<libc::sockaddr_ll>() as u32,
            ))?;
            Ok(s)
        }
    }

    fn send(&self, to: &[u8; 6], frame: &[u8]) -> io::Result<()> {
        let sa = link(self.index, Some(to));
        // SAFETY: the buffer and address outlive the call.
        os(unsafe {
            libc::sendto(
                self.fd,
                frame.as_ptr() as *const libc::c_void,
                frame.len(),
                0,
                &sa as *const _ as *const libc::sockaddr,
                mem::size_of::<libc::sockaddr_ll>() as u32,
            )
        })
        .map(|_| ())
    }

    /// The length of the next incoming packet read into `buf`, if one is
    /// waiting. Packets on their way out, which a packet socket also sees,
    /// are skipped.
    fn recv(&self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        loop {
            // SAFETY: an all-zero sockaddr_ll is valid; recvfrom fills it.
            let mut from: libc::sockaddr_ll = unsafe { mem::zeroed() };
            let mut len = mem::size_of::<libc::sockaddr_ll>() as u32;
            // SAFETY: the buffer and address outlive the call.
            let n = match os(unsafe {
                libc::recvfrom(
                    self.fd,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                    libc::MSG_DONTWAIT,
                    &mut from as *mut _ as *mut libc::sockaddr,
                    &mut len,
                )
            }) {
                Ok(n) => n as usize,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) => return Err(e),
            };
            if from.sll_pkttype != libc::PACKET_OUTGOING {
                return Ok(Some(n));
            }
        }
    }
}

/// RFC 9747 echo on the WAN: BFD packets to the gateway's own address,
/// sent to the BNG's MAC.
pub struct Echo {
    tap: Tap,
}

impl Echo {
    pub fn open(index: u32) -> io::Result<Echo> {
        Ok(Echo {
            tap: Tap::open(index, bfd::ECHO_PORT)?,
        })
    }

    pub fn fd(&self) -> i32 {
        self.tap.fd
    }

    pub fn send(&self, to: &[u8; 6], frame: &[u8]) -> io::Result<()> {
        self.tap.send(to, frame)
    }

    /// One looped-back echo packet for `own` that arrived with TTL 254
    /// (RFC 9747 section 2), if one is waiting.
    pub fn recv(&self, own: Ipv4Addr) -> io::Result<Option<bfd::Packet>> {
        let mut buf = [0u8; 256];
        while let Some(n) = self.tap.recv(&mut buf)? {
            if let Some((254, payload)) = echo_parse(&buf[..n], own) {
                return Ok(bfd::Packet::decode(payload));
            }
        }
        Ok(None)
    }
}

/// Waits until one of `fds` is readable or `timeout` passes.
pub fn wait(fds: &[i32], timeout: Duration) -> io::Result<()> {
    let mut pfds: Vec<libc::pollfd> = fds
        .iter()
        .map(|&fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
    // SAFETY: a slice of pollfds that outlives the call.
    os(unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, ms) }).map(|_| ())
}

/// A non-zero random value, for discriminators, source ports and jitter.
pub fn random() -> u32 {
    let mut b = [0u8; 4];
    loop {
        // SAFETY: a four-byte buffer.
        if unsafe { libc::getrandom(b.as_mut_ptr() as *mut libc::c_void, 4, 0) } == 4 {
            let v = u32::from_ne_bytes(b);
            if v != 0 {
                return v;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_echo_frame_parses_back_to_its_payload() {
        let own = Ipv4Addr::new(192, 0, 2, 10);
        let pkt = bfd::Packet::decode(
            &bfd::Session::new(9, bfd::Timers::default(), true)
                .next_packet()
                .encode(),
        )
        .unwrap();
        let mut f = echo_frame(own, 49200, 1, &pkt.encode());
        assert_eq!(f.len(), 20 + 8 + 24);
        assert_eq!(checksum(&f[..20], 0), 0);
        // The BNG routes it back, one hop less.
        f[8] = 254;
        let (ttl, payload) = echo_parse(&f, own).unwrap();
        assert_eq!(ttl, 254);
        assert_eq!(bfd::Packet::decode(payload), Some(pkt));
        assert_eq!(echo_parse(&f, Ipv4Addr::new(192, 0, 2, 11)), None);
    }
}
