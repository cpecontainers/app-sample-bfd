//! BFD between the home gateway and the BNG, for an IPoE session.
//!
//! The gateway runs single-hop BFD (RFC 5880, RFC 5881) with the BNG it
//! takes its lease from, as the Active end, so a BNG that holds a session
//! per subscriber sees the gateway's liveness and the gateway sees the
//! BNG's. If the BNG does not answer BFD, the app falls back to RFC 9747
//! Unaffiliated BFD Echo, which any BNG that routes the gateway's own
//! address back supports without knowing it. When the session goes down
//! after being up, or the BNG ends it on purpose (AdminDown), the app can
//! ask the gateway's own DHCP client to renew, through the gateway's data
//! model. State and events are published as a USP Service.

mod bfd;
mod net;
mod wan;

use bfd::{Change, Session, State as BfdState, Timers};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use usp::service::{Model, Param, Schema};

/// Slow-rate packets with no answer before `auto` gives up on single-hop
/// BFD and uses echo.
const FALLBACK_AFTER: u32 = 5;
/// How often `auto` tries single-hop BFD again while on echo.
const RETRY_BFD: Duration = Duration::from_secs(600);

const fn param(name: &'static str, ty: u8, writable: bool) -> Param {
    Param { name, ty, writable }
}

static SCHEMA: Schema = Schema {
    endpoint: "os::bfd",
    root: "Device.X_CPECONTAINERS-IO_BFD.",
    data_model_uri: "urn:cpecontainers-io:bfd-1-0-0",
    params: &[
        param("Mode", usp::STRING, true),
        param("DesiredMinTxInterval", usp::UNSIGNED_INT, true),
        param("RequiredMinRxInterval", usp::UNSIGNED_INT, true),
        param("DetectMult", usp::UNSIGNED_INT, true),
        param("EchoInterval", usp::UNSIGNED_INT, true),
        param("Renew", usp::BOOLEAN, true),
        param("Method", usp::STRING, false),
        param("SessionState", usp::STRING, false),
        param("LocalDiag", usp::STRING, false),
        param("RemoteState", usp::STRING, false),
        param("RemoteDiag", usp::STRING, false),
        param("LocalDiscriminator", usp::UNSIGNED_INT, false),
        param("RemoteDiscriminator", usp::UNSIGNED_INT, false),
        param("TxInterval", usp::UNSIGNED_INT, false),
        param("DetectionTime", usp::UNSIGNED_INT, false),
        param("Interface", usp::STRING, false),
        param("IPAddress", usp::STRING, false),
        param("Router", usp::STRING, false),
        param("PacketsSent", usp::UNSIGNED_INT, false),
        param("PacketsReceived", usp::UNSIGNED_INT, false),
        param("DownCount", usp::UNSIGNED_INT, false),
        param("Renews", usp::UNSIGNED_INT, false),
    ],
    events: &[
        ("Up!", &["Method", "IPAddress"]),
        ("Down!", &["Method", "IPAddress", "Diag"]),
        ("AdminDown!", &["IPAddress", "RemoteDiag"]),
    ],
    tables: &[],
};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Auto,
    Bfd,
    Echo,
}

impl Mode {
    fn parse(s: &str) -> Option<Mode> {
        match s {
            "auto" => Some(Mode::Auto),
            "bfd" => Some(Mode::Bfd),
            "echo" => Some(Mode::Echo),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Mode::Auto => "auto",
            Mode::Bfd => "bfd",
            Mode::Echo => "echo",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Settings {
    mode: Mode,
    timers: Timers,
    echo_interval: Duration,
    renew: bool,
}

/// What the USP Service reports, copied from the session as it changes.
#[derive(Default)]
struct View {
    method: &'static str,
    state: &'static str,
    local_diag: u8,
    remote_state: &'static str,
    remote_diag: u8,
    local_disc: u32,
    remote_disc: u32,
    tx_ms: u64,
    detect_ms: Option<u64>,
    wan: Option<wan::Wan>,
    sent: u64,
    received: u64,
    downs: u64,
    renews: u64,
}

struct Shared {
    settings: Settings,
    /// Bumped on every accepted Set, so the loop applies it.
    generation: u64,
    view: View,
}

fn ms(name: &str, v: &str, lo: u64, hi: u64) -> Result<u64, (String, String)> {
    v.parse()
        .ok()
        .filter(|n| (lo..=hi).contains(n))
        .ok_or_else(|| (name.to_string(), format!("{name} is {lo} to {hi}")))
}

impl Model for Shared {
    fn values(&self) -> Vec<(&'static str, String)> {
        let s = &self.settings;
        let v = &self.view;
        let mut out = vec![
            ("Mode", s.mode.name().to_string()),
            (
                "DesiredMinTxInterval",
                s.timers.desired_min_tx.as_millis().to_string(),
            ),
            (
                "RequiredMinRxInterval",
                s.timers.required_min_rx.as_millis().to_string(),
            ),
            ("DetectMult", s.timers.detect_mult.to_string()),
            ("EchoInterval", s.echo_interval.as_millis().to_string()),
            ("Renew", s.renew.to_string()),
            ("Method", v.method.to_string()),
            ("SessionState", v.state.to_string()),
            ("LocalDiag", bfd::diag::name(v.local_diag).to_string()),
            ("RemoteState", v.remote_state.to_string()),
            ("RemoteDiag", bfd::diag::name(v.remote_diag).to_string()),
            ("LocalDiscriminator", v.local_disc.to_string()),
            ("RemoteDiscriminator", v.remote_disc.to_string()),
            ("TxInterval", v.tx_ms.to_string()),
            ("PacketsSent", v.sent.to_string()),
            ("PacketsReceived", v.received.to_string()),
            ("DownCount", v.downs.to_string()),
            ("Renews", v.renews.to_string()),
        ];
        if let Some(d) = v.detect_ms {
            out.push(("DetectionTime", d.to_string()));
        }
        if let Some(w) = &v.wan {
            out.push(("Interface", w.interface.clone()));
            out.push(("IPAddress", w.address.to_string()));
            out.push(("Router", w.router.to_string()));
        }
        out
    }

    fn set(&mut self, settings: &[(String, String)]) -> Result<(), (String, String)> {
        let mut s = self.settings;
        for (name, value) in settings {
            match name.as_str() {
                "Mode" => {
                    s.mode = Mode::parse(value)
                        .ok_or_else(|| (name.clone(), "Mode is auto, bfd or echo".to_string()))?
                }
                "DesiredMinTxInterval" => {
                    s.timers.desired_min_tx = Duration::from_millis(ms(name, value, 100, 60_000)?)
                }
                "RequiredMinRxInterval" => {
                    s.timers.required_min_rx = Duration::from_millis(ms(name, value, 100, 60_000)?)
                }
                "DetectMult" => s.timers.detect_mult = ms(name, value, 1, 255)? as u8,
                "EchoInterval" => {
                    s.echo_interval = Duration::from_millis(ms(name, value, 1000, 3_600_000)?)
                }
                "Renew" => {
                    s.renew = match value.as_str() {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => return Err((name.clone(), "Renew is true or false".into())),
                    }
                }
                _ => return Err((name.clone(), "parameter is not writable".into())),
            }
        }
        self.settings = s;
        self.generation += 1;
        Ok(())
    }
}

/// Asks the gateway's DHCP client to renew the lease on `w`, through the
/// Broker: the client holding the address, or the only one.
fn renew(socket: Option<&str>, w: &wan::Wan) -> Result<String, String> {
    let mut c = usp::client::Client::connect(socket, "os::bfd-renew", Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    let found = c
        .get(&["Device.DHCPv4.Client.*.IPAddress"])
        .map_err(|e| e.to_string())?;
    let clients: Vec<(String, String)> = found.into_iter().flat_map(|f| f.params).collect();
    let addr = w.address.to_string();
    let object = clients
        .iter()
        .find(|(_, v)| *v == addr)
        .or(if clients.len() == 1 {
            clients.first()
        } else {
            None
        })
        .map(|(p, _)| p.trim_end_matches("IPAddress").to_string())
        .ok_or(format!("no DHCPv4 client holds {addr}"))?;
    // TR-181 2.12 made Renew a command. Before that, as on RDK-B 2026Q1,
    // it is a boolean parameter that renews when set to true.
    let command = format!("{object}Renew()");
    match c.operate(&command, &[]) {
        Ok(_) => Ok(command),
        Err(first) => c
            .set(&object, &[("Renew", "true")])
            .map(|_| format!("{object}Renew=true"))
            .map_err(|e| format!("{command}: {first}; {object}Renew=true: {e}")),
    }
}

enum Transport {
    Control(net::Control),
    Echo(net::Echo),
}

/// One running session on one WAN, by one method.
struct Run {
    wan: wan::Wan,
    method: &'static str,
    session: Session,
    transport: Transport,
    src_port: u16,
    next_tx: Instant,
    unanswered: u32,
    ip_id: u16,
    /// Only a session that was Up is renewed when it goes down.
    was_up: bool,
}

impl Run {
    fn open(w: &wan::Wan, echo: bool, s: &Settings) -> std::io::Result<Run> {
        let src_port = 49152 + (net::random() % 16384) as u16;
        let (transport, timers) = if echo {
            let t = Timers {
                desired_min_tx: s.echo_interval,
                ..s.timers
            };
            (Transport::Echo(net::Echo::open(w.index)?), t)
        } else {
            (
                Transport::Control(net::Control::open(w.address, w.router, src_port, w.index)?),
                s.timers,
            )
        };
        Ok(Run {
            wan: w.clone(),
            method: if echo { "echo" } else { "bfd" },
            session: Session::new(net::random(), timers, echo),
            transport,
            src_port,
            next_tx: Instant::now(),
            unanswered: 0,
            ip_id: 0,
            was_up: false,
        })
    }

    fn fd(&self) -> i32 {
        match &self.transport {
            Transport::Control(c) => c.fd(),
            Transport::Echo(e) => e.fd(),
        }
    }

    fn send(&mut self) -> std::io::Result<()> {
        let p = self.session.next_packet();
        match &self.transport {
            Transport::Control(c) => c.send(&p),
            Transport::Echo(e) => {
                self.ip_id = self.ip_id.wrapping_add(1);
                let frame =
                    net::echo_frame(self.wan.address, self.src_port, self.ip_id, &p.encode());
                e.send(&self.wan.router_mac, &frame)
            }
        }
    }

    fn recv(&self) -> std::io::Result<Option<bfd::Packet>> {
        match &self.transport {
            Transport::Control(c) => c.recv(),
            Transport::Echo(e) => e.recv(self.wan.address),
        }
    }
}

fn line(event: &str, run: &Run, extra: &str) -> String {
    format!(
        r#"{{"app":"bfd","version":"{}","event":"{event}","method":"{}","address":"{}"{extra}}}"#,
        env!("CARGO_PKG_VERSION"),
        run.method,
        run.wan.address
    )
}

fn main() {
    // The app is its container's first process, which gets no stop
    // signal unless it asks: without this a stop waits for the kill.
    usp::stop::exit_on_signal();
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let fail = |msg: String| -> ! {
        eprintln!("bfd: {msg}");
        std::process::exit(2);
    };
    let num = |name: &str, default: u64, lo: u64, hi: u64| match env(name) {
        None => default,
        Some(v) => ms(name, &v, lo, hi).unwrap_or_else(|(_, m)| fail(m)),
    };
    let settings = Settings {
        mode: env("BFD_MODE")
            .map(|m| {
                Mode::parse(&m).unwrap_or_else(|| fail("BFD_MODE is auto, bfd or echo".into()))
            })
            .unwrap_or(Mode::Auto),
        timers: Timers {
            desired_min_tx: Duration::from_millis(num("BFD_DESIRED_MIN_TX_MS", 1000, 100, 60_000)),
            required_min_rx: Duration::from_millis(num(
                "BFD_REQUIRED_MIN_RX_MS",
                1000,
                100,
                60_000,
            )),
            detect_mult: num("BFD_DETECT_MULT", 3, 1, 255) as u8,
        },
        echo_interval: Duration::from_millis(num("BFD_ECHO_INTERVAL_MS", 1000, 1000, 3_600_000)),
        renew: matches!(env("BFD_RENEW").as_deref(), Some("1" | "true")),
    };
    let only = env("BFD_INTERFACE");
    let client_socket = env("BFD_CLIENT_SOCKET");
    let shared = Arc::new(Mutex::new(Shared {
        settings,
        generation: 0,
        view: View::default(),
    }));
    let service = usp::service::start(&SCHEMA, shared.clone(), env("BFD_SERVICE_SOCKET"));

    let mut run: Option<Run> = None;
    let mut applied = 0u64;
    let mut settings = settings;
    let mut retry_bfd_at: Option<Instant> = None;
    let mut last_find = Instant::now() - Duration::from_secs(60);
    let mut said = String::new();
    loop {
        let now = Instant::now();
        {
            let s = shared.lock().unwrap();
            if s.generation != applied {
                applied = s.generation;
                let mode_changed = s.settings.mode != settings.mode;
                settings = s.settings;
                if mode_changed {
                    run = None;
                    retry_bfd_at = None;
                } else if let Some(r) = run.as_mut() {
                    let t = if r.method == "echo" {
                        Timers {
                            desired_min_tx: settings.echo_interval,
                            ..settings.timers
                        }
                    } else {
                        settings.timers
                    };
                    r.session.set_timers(t);
                }
            }
        }
        // The WAN can change under a renew: look again every few seconds,
        // and every second while there is no session, so one comes back
        // as soon as the new lease is bound.
        let every = Duration::from_secs(if run.is_none() { 1 } else { 5 });
        if now.duration_since(last_find) >= every {
            last_find = now;
            match wan::find(only.as_deref()) {
                Ok(w) => {
                    said.clear();
                    if run.as_ref().is_some_and(|r| {
                        r.wan.address != w.address
                            || r.wan.router != w.router
                            || r.wan.index != w.index
                    }) {
                        run = None;
                    }
                    if run.is_none() {
                        let echo = match settings.mode {
                            Mode::Echo => true,
                            Mode::Bfd => false,
                            Mode::Auto => retry_bfd_at.is_some_and(|t| now < t),
                        };
                        run = Run::open(&w, echo, &settings)
                            .map_err(|e| {
                                eprintln!(
                                    "bfd: opening the {} socket on {}: {e}",
                                    if echo { "echo" } else { "BFD" },
                                    w.interface
                                )
                            })
                            .ok();
                    }
                }
                Err(e) => {
                    if e != said {
                        eprintln!("bfd: {e}");
                        said = e;
                    }
                    run = None;
                }
            }
        }
        let Some(r) = run.as_mut() else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        // auto: no answer to single-hop BFD, so echo; and back to BFD now
        // and then, in case the BNG has learnt it.
        if settings.mode == Mode::Auto {
            if r.method == "bfd" && !r.session.heard() && r.unanswered >= FALLBACK_AFTER {
                eprintln!("bfd: no BFD from {}; using RFC 9747 echo", r.wan.router);
                retry_bfd_at = Some(now + RETRY_BFD);
                run = None;
                last_find = now - Duration::from_secs(60);
                continue;
            }
            if r.method == "echo" && retry_bfd_at.is_some_and(|t| now >= t) {
                retry_bfd_at = None;
                run = None;
                last_find = now - Duration::from_secs(60);
                continue;
            }
        }
        if now >= r.next_tx || r.session.final_owed() {
            match r.send() {
                Ok(()) => {
                    shared.lock().unwrap().view.sent += 1;
                    if !r.session.heard() {
                        r.unanswered += 1;
                    }
                }
                Err(e) => eprintln!("bfd: send: {e}"),
            }
            r.next_tx = now + r.session.jittered(net::random());
        }
        let deadline = r.next_tx.min(now + Duration::from_millis(250));
        let _ = net::wait(
            &[r.fd()],
            deadline.saturating_duration_since(Instant::now()),
        );
        let mut changes = Vec::new();
        loop {
            match r.recv() {
                Ok(Some(p)) => {
                    shared.lock().unwrap().view.received += 1;
                    if let Some(c) = r.session.receive(&p, Instant::now()) {
                        changes.push(c);
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    eprintln!("bfd: receive: {e}");
                    break;
                }
            }
        }
        if let Some(c) = r.session.check(Instant::now()) {
            changes.push(c);
        }
        for c in changes {
            let addr = r.wan.address.to_string();
            let do_renew = match &c {
                Change::Up => {
                    println!("{}", line("up", r, ""));
                    service.event(
                        "Up!",
                        &[("Method", r.method.to_string()), ("IPAddress", addr)],
                    );
                    r.was_up = true;
                    false
                }
                Change::Down(d) => {
                    let name = bfd::diag::name(*d);
                    println!("{}", line("down", r, &format!(r#","diag":"{name}""#)));
                    service.event(
                        "Down!",
                        &[
                            ("Method", r.method.to_string()),
                            ("IPAddress", addr),
                            ("Diag", name.to_string()),
                        ],
                    );
                    shared.lock().unwrap().view.downs += 1;
                    std::mem::take(&mut r.was_up)
                }
                Change::AdminDown => {
                    let name = bfd::diag::name(r.session.remote_diag);
                    println!(
                        "{}",
                        line("admin-down", r, &format!(r#","remote_diag":"{name}""#))
                    );
                    service.event(
                        "AdminDown!",
                        &[("IPAddress", addr), ("RemoteDiag", name.to_string())],
                    );
                    shared.lock().unwrap().view.downs += 1;
                    std::mem::take(&mut r.was_up)
                }
            };
            if do_renew && settings.renew {
                match renew(client_socket.as_deref(), &r.wan) {
                    Ok(cmd) => {
                        shared.lock().unwrap().view.renews += 1;
                        println!("{}", line("renew", r, &format!(r#","command":"{cmd}""#)));
                    }
                    Err(e) => eprintln!("bfd: renew: {e}"),
                }
            }
        }
        let mut s = shared.lock().unwrap();
        let v = &mut s.view;
        let st = &r.session;
        v.method = r.method;
        v.state = st.state.name();
        v.local_diag = st.local_diag;
        v.remote_state = if st.heard() {
            st.remote_state.name()
        } else {
            BfdState::Down.name()
        };
        v.remote_diag = st.remote_diag;
        v.local_disc = st.local_disc;
        v.remote_disc = st.remote_disc;
        v.tx_ms = st.tx_interval().as_millis() as u64;
        v.detect_ms = st.detection_time().map(|d| d.as_millis() as u64);
        v.wan = Some(r.wan.clone());
    }
}
