//! BFD Control packets and the session state machine of RFC 5880, as one
//! end of a single-hop session (RFC 5881) or as an RFC 9747 Unaffiliated
//! BFD Echo session, where the "remote" packets are this end's own,
//! looped back by the next hop.
//!
//! Only what a gateway needs: Asynchronous mode, no Demand mode, no
//! authentication, no echo function inside an Asynchronous session.

use std::time::{Duration, Instant};

pub const CONTROL_PORT: u16 = 3784;
pub const ECHO_PORT: u16 = 3785;
pub const PACKET_LEN: usize = 24;

/// While a session is not Up, packets go no faster than one a second
/// (RFC 5880 6.8.3).
pub const SLOW: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    AdminDown = 0,
    Down = 1,
    Init = 2,
    Up = 3,
}

impl State {
    fn from_bits(b: u8) -> State {
        match b & 3 {
            0 => State::AdminDown,
            1 => State::Down,
            2 => State::Init,
            _ => State::Up,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            State::AdminDown => "AdminDown",
            State::Down => "Down",
            State::Init => "Init",
            State::Up => "Up",
        }
    }
}

/// Diagnostic codes (RFC 5880 4.1).
pub mod diag {
    pub const NONE: u8 = 0;
    pub const DETECTION_EXPIRED: u8 = 1;
    pub const ECHO_FAILED: u8 = 2;
    pub const NEIGHBOR_DOWN: u8 = 3;
    #[cfg(test)]
    pub const ADMIN_DOWN: u8 = 7;

    pub fn name(d: u8) -> &'static str {
        match d {
            0 => "None",
            1 => "ControlDetectionTimeExpired",
            2 => "EchoFunctionFailed",
            3 => "NeighborSignaledSessionDown",
            4 => "ForwardingPlaneReset",
            5 => "PathDown",
            6 => "ConcatenatedPathDown",
            7 => "AdministrativelyDown",
            8 => "ReverseConcatenatedPathDown",
            _ => "Unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet {
    pub diag: u8,
    pub state: State,
    pub poll: bool,
    pub fin: bool,
    pub detect_mult: u8,
    pub my_disc: u32,
    pub your_disc: u32,
    /// Microseconds.
    pub desired_min_tx: u32,
    pub required_min_rx: u32,
    pub required_min_echo_rx: u32,
}

impl Packet {
    pub fn encode(&self) -> [u8; PACKET_LEN] {
        let mut b = [0u8; PACKET_LEN];
        b[0] = (1 << 5) | (self.diag & 0x1f);
        b[1] = ((self.state as u8) << 6) | ((self.poll as u8) << 5) | ((self.fin as u8) << 4);
        b[2] = self.detect_mult;
        b[3] = PACKET_LEN as u8;
        b[4..8].copy_from_slice(&self.my_disc.to_be_bytes());
        b[8..12].copy_from_slice(&self.your_disc.to_be_bytes());
        b[12..16].copy_from_slice(&self.desired_min_tx.to_be_bytes());
        b[16..20].copy_from_slice(&self.required_min_rx.to_be_bytes());
        b[20..24].copy_from_slice(&self.required_min_echo_rx.to_be_bytes());
        b
    }

    /// A packet that passes the checks of RFC 5880 6.8.6 that need no
    /// session: version, length, Detect Mult, Multipoint, My Discriminator,
    /// and no Authentication, which this end does not use.
    pub fn decode(b: &[u8]) -> Option<Packet> {
        if b.len() < PACKET_LEN || b[0] >> 5 != 1 {
            return None;
        }
        let len = b[3] as usize;
        if len < PACKET_LEN || len > b.len() {
            return None;
        }
        let flags = b[1];
        let auth = flags & 0x04 != 0;
        let multipoint = flags & 0x01 != 0;
        let word = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let p = Packet {
            diag: b[0] & 0x1f,
            state: State::from_bits(flags >> 6),
            poll: flags & 0x20 != 0,
            fin: flags & 0x10 != 0,
            detect_mult: b[2],
            my_disc: word(4),
            your_disc: word(8),
            desired_min_tx: word(12),
            required_min_rx: word(16),
            required_min_echo_rx: word(20),
        };
        if p.detect_mult == 0 || multipoint || auth || p.my_disc == 0 {
            return None;
        }
        if p.your_disc == 0 && !matches!(p.state, State::Down | State::AdminDown) {
            return None;
        }
        Some(p)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Timers {
    pub desired_min_tx: Duration,
    pub required_min_rx: Duration,
    pub detect_mult: u8,
}

impl Default for Timers {
    fn default() -> Timers {
        Timers {
            desired_min_tx: Duration::from_secs(1),
            required_min_rx: Duration::from_secs(1),
            detect_mult: 3,
        }
    }
}

/// What a received packet or an expired timer changed.
#[derive(Debug, PartialEq)]
pub enum Change {
    Up,
    /// The session left Up or Init for Down, with the diagnostic why.
    Down(u8),
    /// The other end ended the session on purpose.
    AdminDown,
}

fn micros(d: Duration) -> u32 {
    d.as_micros().min(u32::MAX as u128) as u32
}

/// One session, from this end. Times come from the caller, so the state
/// machine is tested without a clock.
#[derive(Debug)]
pub struct Session {
    pub state: State,
    pub local_diag: u8,
    pub local_disc: u32,
    pub remote_disc: u32,
    pub remote_state: State,
    pub remote_diag: u8,
    pub timers: Timers,
    remote_min_rx: Duration,
    remote_desired_tx: Duration,
    remote_detect_mult: u8,
    /// A Poll Sequence is in progress (P set until an F comes back).
    polling: bool,
    /// A Final is owed for a received Poll.
    final_owed: bool,
    last_rx: Option<Instant>,
    /// Echo: the remote packets are this end's own, looped back.
    echo: bool,
}

impl Session {
    pub fn new(local_disc: u32, timers: Timers, echo: bool) -> Session {
        Session {
            state: State::Down,
            local_diag: diag::NONE,
            local_disc,
            remote_disc: 0,
            remote_state: State::Down,
            remote_diag: diag::NONE,
            timers,
            // Until the other end says otherwise (RFC 5880 6.8.1).
            remote_min_rx: Duration::from_micros(1),
            remote_desired_tx: Duration::ZERO,
            remote_detect_mult: 0,
            polling: false,
            final_owed: false,
            last_rx: None,
            echo,
        }
    }

    /// The Desired Min TX this end advertises: never below one second while
    /// not Up (RFC 5880 6.8.3).
    fn desired_tx(&self) -> Duration {
        if self.state == State::Up {
            self.timers.desired_min_tx
        } else {
            self.timers.desired_min_tx.max(SLOW)
        }
    }

    /// The interval between this end's packets, before jitter
    /// (RFC 5880 6.8.7). An Echo session sends at the slow rate until Up
    /// and then at its provisioned interval (RFC 9747 section 2).
    pub fn tx_interval(&self) -> Duration {
        if self.echo {
            return self.desired_tx();
        }
        self.desired_tx().max(self.remote_min_rx)
    }

    /// The interval reduced by a random 0 to 25 percent, or 10 to 25 with a
    /// Detect Mult of 1, so packets from many sessions do not line up.
    pub fn jittered(&self, rand: u32) -> Duration {
        let base = self.tx_interval();
        let (lo, span) = if self.timers.detect_mult == 1 {
            (75, 15)
        } else {
            (75, 25)
        };
        base * (lo + rand % (span + 1)) / 100
    }

    /// How long without a packet before the session is declared down.
    pub fn detection_time(&self) -> Option<Duration> {
        if self.echo {
            return Some(self.tx_interval() * u32::from(self.timers.detect_mult));
        }
        self.last_rx?;
        Some(
            self.timers.required_min_rx.max(self.remote_desired_tx)
                * u32::from(self.remote_detect_mult),
        )
    }

    pub fn next_packet(&mut self) -> Packet {
        let fin = std::mem::take(&mut self.final_owed);
        Packet {
            diag: self.local_diag,
            state: self.state,
            poll: self.polling && !fin,
            fin,
            detect_mult: self.timers.detect_mult,
            my_disc: self.local_disc,
            your_disc: self.remote_disc,
            desired_min_tx: if self.echo {
                1_000_000
            } else {
                micros(self.desired_tx())
            },
            required_min_rx: if self.echo {
                1_000_000
            } else {
                micros(self.timers.required_min_rx)
            },
            required_min_echo_rx: 0,
        }
    }

    /// Whether a Final is owed and should go out now, not at the next
    /// interval.
    pub fn final_owed(&self) -> bool {
        self.final_owed
    }

    /// Starts a Poll Sequence after this end's timers change while Up.
    pub fn set_timers(&mut self, timers: Timers) {
        let changed = timers != self.timers;
        self.timers = timers;
        if changed && self.state == State::Up && !self.echo {
            self.polling = true;
        }
    }

    pub fn receive(&mut self, p: &Packet, now: Instant) -> Option<Change> {
        if p.your_disc != 0 && p.your_disc != self.local_disc {
            return None;
        }
        if self.state == State::AdminDown {
            return None;
        }
        self.last_rx = Some(now);
        self.remote_disc = p.my_disc;
        self.remote_state = p.state;
        self.remote_diag = p.diag;
        self.remote_detect_mult = p.detect_mult;
        if !self.echo {
            self.remote_min_rx = Duration::from_micros(u64::from(p.required_min_rx));
            self.remote_desired_tx = Duration::from_micros(u64::from(p.desired_min_tx));
        }
        if p.fin {
            self.polling = false;
        }
        if p.poll && !self.echo {
            self.final_owed = true;
        }
        let before = self.state;
        if p.state == State::AdminDown {
            if self.state != State::Down {
                self.go_down(diag::NEIGHBOR_DOWN);
            }
            // The BNG repeats it; it is news only the first time.
            return (before != State::Down).then_some(Change::AdminDown);
        }
        match (self.state, p.state) {
            (State::Down, State::Down) => self.state = State::Init,
            (State::Down, State::Init) | (State::Init, State::Init) | (State::Init, State::Up) => {
                self.state = State::Up;
                self.local_diag = diag::NONE;
                // Faster than the slow rate is negotiated afresh (6.8.3).
                if !self.echo && self.timers.desired_min_tx < SLOW {
                    self.polling = true;
                }
            }
            (State::Up, State::Down) => self.go_down(diag::NEIGHBOR_DOWN),
            _ => {}
        }
        match (before, self.state) {
            (b, State::Up) if b != State::Up => Some(Change::Up),
            (State::Up | State::Init, State::Down) => Some(Change::Down(self.local_diag)),
            _ => None,
        }
    }

    /// Checks the detection time against `now`.
    pub fn check(&mut self, now: Instant) -> Option<Change> {
        if !matches!(self.state, State::Init | State::Up) {
            return None;
        }
        let limit = self.detection_time()?;
        let since = self.last_rx.map(|t| now.duration_since(t)).unwrap_or(limit);
        if since < limit {
            return None;
        }
        let d = if self.echo {
            diag::ECHO_FAILED
        } else {
            diag::DETECTION_EXPIRED
        };
        self.go_down(d);
        Some(Change::Down(d))
    }

    fn go_down(&mut self, d: u8) {
        self.state = State::Down;
        self.local_diag = d;
        self.remote_disc = 0;
        self.polling = false;
        if self.echo {
            self.last_rx = None;
        }
    }

    /// Whether any packet has come from the other end.
    pub fn heard(&self) -> bool {
        self.last_rx.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(disc: u32, state: State, your: u32) -> Packet {
        Packet {
            diag: 0,
            state,
            poll: false,
            fin: false,
            detect_mult: 3,
            my_disc: disc,
            your_disc: your,
            desired_min_tx: 1_000_000,
            required_min_rx: 2_000_000,
            required_min_echo_rx: 0,
        }
    }

    #[test]
    fn a_packet_round_trips() {
        let p = Packet {
            poll: true,
            ..peer(7, State::Init, 9)
        };
        let b = p.encode();
        assert_eq!(b[0], 0x20, "version 1, no diag");
        assert_eq!(b[1], (2 << 6) | 0x20, "Init with P");
        assert_eq!(b[3], 24);
        assert_eq!(Packet::decode(&b), Some(p));
    }

    #[test]
    fn invalid_packets_are_dropped() {
        let good = peer(7, State::Down, 0).encode();
        let mut v2 = good;
        v2[0] = 0x40;
        assert_eq!(Packet::decode(&v2), None, "version 2");
        let mut auth = good;
        auth[1] |= 0x04;
        assert_eq!(Packet::decode(&auth), None, "authenticated");
        let mut mult0 = good;
        mult0[2] = 0;
        assert_eq!(Packet::decode(&mult0), None, "detect mult 0");
        assert_eq!(
            Packet::decode(&peer(0, State::Down, 0).encode()),
            None,
            "my disc 0"
        );
        assert_eq!(
            Packet::decode(&peer(7, State::Up, 0).encode()),
            None,
            "Up without your disc"
        );
        assert_eq!(Packet::decode(&good[..20]), None, "short");
    }

    #[test]
    fn three_way_handshake_with_a_passive_peer() {
        let t = Instant::now();
        let mut s = Session::new(100, Timers::default(), false);
        assert_eq!(s.next_packet().state, State::Down);
        // The peer answers our Down with Init, naming us.
        assert_eq!(s.receive(&peer(7, State::Init, 100), t), Some(Change::Up));
        assert_eq!(s.state, State::Up);
        assert_eq!(s.remote_disc, 7);
        let p = s.next_packet();
        assert_eq!((p.state, p.your_disc), (State::Up, 7));
        // The peer's Required Min RX of 2 s slows this end down.
        assert_eq!(s.tx_interval(), Duration::from_secs(2));
    }

    #[test]
    fn down_down_goes_through_init() {
        let t = Instant::now();
        let mut s = Session::new(100, Timers::default(), false);
        assert_eq!(s.receive(&peer(7, State::Down, 0), t), None);
        assert_eq!(s.state, State::Init);
        assert_eq!(s.receive(&peer(7, State::Up, 100), t), Some(Change::Up));
    }

    #[test]
    fn silence_past_the_detection_time_is_down() {
        let t = Instant::now();
        let mut s = Session::new(100, Timers::default(), false);
        s.receive(&peer(7, State::Init, 100), t);
        // detect mult 3 x max(1 s, peer's 1 s desired tx) = 3 s.
        assert_eq!(s.detection_time(), Some(Duration::from_secs(3)));
        assert_eq!(s.check(t + Duration::from_millis(2900)), None);
        assert_eq!(
            s.check(t + Duration::from_secs(3)),
            Some(Change::Down(diag::DETECTION_EXPIRED))
        );
        assert_eq!(s.remote_disc, 0, "reset when detection time expires");
        assert_eq!(s.next_packet().diag, diag::DETECTION_EXPIRED);
    }

    #[test]
    fn admin_down_from_the_bng_is_reported_as_such() {
        let t = Instant::now();
        let mut s = Session::new(100, Timers::default(), false);
        s.receive(&peer(7, State::Init, 100), t);
        let bye = Packet {
            diag: diag::ADMIN_DOWN,
            ..peer(7, State::AdminDown, 100)
        };
        assert_eq!(s.receive(&bye, t), Some(Change::AdminDown));
        assert_eq!(s.state, State::Down);
        assert_eq!(s.local_diag, diag::NEIGHBOR_DOWN);
        assert_eq!(s.remote_diag, diag::ADMIN_DOWN);
        assert_eq!(s.receive(&bye, t), None, "the repeats are not news");
    }

    #[test]
    fn a_poll_is_answered_with_a_final() {
        let t = Instant::now();
        let mut s = Session::new(100, Timers::default(), false);
        s.receive(&peer(7, State::Init, 100), t);
        let poll = Packet {
            poll: true,
            required_min_rx: 5_000_000,
            ..peer(7, State::Up, 100)
        };
        s.receive(&poll, t);
        assert!(s.final_owed());
        let p = s.next_packet();
        assert!(p.fin && !p.poll);
        assert!(!s.next_packet().fin, "one Final per Poll");
        assert_eq!(s.tx_interval(), Duration::from_secs(5));
    }

    #[test]
    fn changing_timers_while_up_polls_until_a_final() {
        let t = Instant::now();
        let mut s = Session::new(100, Timers::default(), false);
        s.receive(&peer(7, State::Init, 100), t);
        s.set_timers(Timers {
            desired_min_tx: Duration::from_secs(2),
            ..Timers::default()
        });
        assert!(s.next_packet().poll);
        s.receive(
            &Packet {
                fin: true,
                ..peer(7, State::Up, 100)
            },
            t,
        );
        assert!(!s.next_packet().poll);
    }

    #[test]
    fn packets_for_another_session_are_ignored() {
        let mut s = Session::new(100, Timers::default(), false);
        assert_eq!(s.receive(&peer(7, State::Init, 999), Instant::now()), None);
        assert_eq!(s.state, State::Down);
    }

    #[test]
    fn jitter_stays_within_75_to_100_percent() {
        let s = Session::new(1, Timers::default(), false);
        for r in [0u32, 7, 25, 1000, u32::MAX] {
            let d = s.jittered(r);
            assert!(
                d >= Duration::from_millis(750) && d <= Duration::from_secs(1),
                "{d:?}"
            );
        }
    }

    #[test]
    fn an_echo_session_comes_up_on_its_own_looped_packets() {
        let t = Instant::now();
        let timers = Timers {
            desired_min_tx: Duration::from_secs(10),
            ..Timers::default()
        };
        let mut s = Session::new(100, timers, true);
        assert_eq!(
            s.tx_interval(),
            Duration::from_secs(10),
            "provisioned, not the peer's"
        );
        let looped = s.next_packet();
        assert_eq!(s.receive(&looped, t), None);
        assert_eq!(s.state, State::Init);
        let looped = s.next_packet();
        assert_eq!((looped.your_disc, looped.state), (100, State::Init));
        assert_eq!(s.receive(&looped, t), Some(Change::Up));
        // Detect Mult packets missing at the Up interval: 3 x 10 s.
        assert_eq!(s.check(t + Duration::from_secs(29)), None);
        assert_eq!(
            s.check(t + Duration::from_secs(30)),
            Some(Change::Down(diag::ECHO_FAILED))
        );
    }

    #[test]
    fn echo_fields_are_populated_as_rfc_9747_recommends() {
        let mut s = Session::new(5, Timers::default(), true);
        let p = s.next_packet();
        assert_eq!(
            (p.desired_min_tx, p.required_min_rx, p.required_min_echo_rx),
            (1_000_000, 1_000_000, 0)
        );
        assert_eq!(p.your_disc, 0, "zero until looped back");
    }
}
