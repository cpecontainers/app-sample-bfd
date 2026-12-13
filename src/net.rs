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
//! with a local source, so echo uses a packet socket on the WAN interface
//! and needs CAP_NET_RAW in the gateway's network namespace.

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

/// The two sockets of a single-hop session: one sends from the session's
/// fixed source port, one receives on 3784 and reports each packet's TTL.
pub struct Control {
    tx: UdpSocket,
    rx: UdpSocket,
    peer: SocketAddrV4,
}

impl Control {
    pub fn open(local: Ipv4Addr, peer: Ipv4Addr, src_port: u16) -> io::Result<Control> {
        let tx = UdpSocket::bind((local, src_port))?;
        setsockopt(tx.as_raw_fd(), libc::IPPROTO_IP, libc::IP_TTL, 255)?;
        // DSCP CS6, as BFD is usually marked.
        setsockopt(tx.as_raw_fd(), libc::IPPROTO_IP, libc::IP_TOS, 0xc0)?;
        let rx = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, bfd::CONTROL_PORT))?;
        setsockopt(rx.as_raw_fd(), libc::IPPROTO_IP, libc::IP_RECVTTL, 1)?;
        Ok(Control {
            tx,
            rx,
            peer: SocketAddrV4::new(peer, bfd::CONTROL_PORT),
        })
    }

    pub fn send(&self, p: &bfd::Packet) -> io::Result<()> {
        self.tx.send_to(&p.encode(), self.peer).map(|_| ())
    }

    pub fn fd(&self) -> i32 {
        self.rx.as_raw_fd()
    }

    /// One packet from the peer that arrived with TTL 255, if one is
    /// waiting. Anything else is read and dropped.
    pub fn recv(&self) -> io::Result<Option<bfd::Packet>> {
        let mut buf = [0u8; 128];
        let mut ctrl = [0u8; 64];
        // SAFETY: zeroed C structs, filled by recvmsg below.
        let mut from: libc::sockaddr_in = unsafe { mem::zeroed() };
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr() as *mut libc::c_void,
            iov_len: buf.len(),
        };
        // SAFETY: as above.
        let mut msg: libc::msghdr = unsafe { mem::zeroed() };
        msg.msg_name = &mut from as *mut _ as *mut libc::c_void;
        msg.msg_namelen = mem::size_of::<libc::sockaddr_in>() as u32;
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = ctrl.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = ctrl.len() as _;
        // SAFETY: every pointer in msg outlives the call.
        let n =
            match os(unsafe { libc::recvmsg(self.rx.as_raw_fd(), &mut msg, libc::MSG_DONTWAIT) }) {
                Ok(n) => n as usize,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) => return Err(e),
            };
        let mut ttl = None;
        // SAFETY: walking the control messages recvmsg wrote.
        unsafe {
            let mut c = libc::CMSG_FIRSTHDR(&msg);
            while !c.is_null() {
                if (*c).cmsg_level == libc::IPPROTO_IP && (*c).cmsg_type == libc::IP_TTL {
                    ttl = Some(*(libc::CMSG_DATA(c) as *const i32));
                }
                c = libc::CMSG_NXTHDR(&msg, c);
            }
        }
        let src = Ipv4Addr::from(u32::from_be(from.sin_addr.s_addr));
        if ttl != Some(255) || src != *self.peer.ip() {
            return Ok(None);
        }
        Ok(bfd::Packet::decode(&buf[..n]))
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

/// The TTL and BFD payload of a looped-back echo packet for `own`.
pub fn echo_parse(packet: &[u8], own: Ipv4Addr) -> Option<(u8, &[u8])> {
    let ihl = usize::from(packet.first()? & 0x0f) * 4;
    if packet.first()? >> 4 != 4 || *packet.get(9)? != 17 || ihl < 20 {
        return None;
    }
    if packet.get(16..20)? != own.octets() {
        return None;
    }
    let udp = packet.get(ihl..)?;
    if u16::from_be_bytes([*udp.get(2)?, *udp.get(3)?]) != bfd::ECHO_PORT {
        return None;
    }
    Some((*packet.get(8)?, udp.get(8..)?))
}

pub struct Echo {
    fd: i32,
    index: u32,
}

impl Drop for Echo {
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

impl Echo {
    /// A packet socket on one interface that sees only UDP to 3785.
    pub fn open(index: u32) -> io::Result<Echo> {
        // SAFETY: plain socket calls; every pointer passed outlives the call.
        unsafe {
            let fd = os(libc::socket(
                libc::AF_PACKET,
                libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
                i32::from(ETH_P_IP.to_be()),
            ))?;
            let s = Echo { fd, index };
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
                    k: u32::from(bfd::ECHO_PORT),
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

    pub fn fd(&self) -> i32 {
        self.fd
    }

    pub fn send(&self, to: &[u8; 6], frame: &[u8]) -> io::Result<()> {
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

    /// One looped-back echo packet for `own` that arrived with TTL 254
    /// (RFC 9747 section 2), if one is waiting.
    pub fn recv(&self, own: Ipv4Addr) -> io::Result<Option<bfd::Packet>> {
        let mut buf = [0u8; 256];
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
            // Our own packet on its way out is seen here too.
            if from.sll_pkttype == libc::PACKET_OUTGOING {
                continue;
            }
            if let Some((254, payload)) = echo_parse(&buf[..n], own) {
                return Ok(bfd::Packet::decode(payload));
            }
        }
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
