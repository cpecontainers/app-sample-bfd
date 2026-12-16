# app-sample-bfd

A sample app from [cpecontainers](https://github.com/cpecontainers): BFD
between the home gateway and its BNG, for the gateway's IPoE session.

IPoE has no keepalive. When a BNG restarts or a subscriber's session is
cleared, the gateway keeps its DHCP lease until it runs out, and the BNG
has no way to know the gateway has gone. BFD fixes both ends at once,
but consumer gateways do not run it. This app is BFD for the gateway:

- **Single-hop BFD** (RFC 5880, RFC 5881) with the BNG the gateway takes
  its lease from. The gateway is the Active end. A BNG that keeps a BFD
  session per subscriber then sees the gateway's liveness, and the
  gateway sees the BNG's, with ordinary BFD timers.
- **RFC 9747 Unaffiliated BFD Echo** when the BNG does not answer BFD.
  The gateway sends BFD packets to its own address through the BNG,
  which routes them back without knowing what they are. Any BNG that
  forwards does this.
- **A renew when the session dies**, through the gateway's own data
  model, so the gateway's DHCP client re-establishes the session. An
  AdminDown from the BNG, sent when it ends a session on purpose, is a
  renew straight away.
- **State and events as a USP Service**, so the ISP sees each line's BFD
  state in its ACS.

The simpler probe of draft-patterson-intarea-ipoe-health, which RFC 9747
grew out of, is a separate app,
[app-sample-ipoe-health](https://github.com/cpecontainers/app-sample-ipoe-health).

It is built from the
[cpecontainers app template](https://github.com/cpecontainers/app-template),
on the [usp](https://github.com/cpecontainers/usp) library.

## How it chooses

| Mode | What it does |
|---|---|
| `auto` (default) | Single-hop BFD. If the BNG has not answered after 5 packets, RFC 9747 echo, and single-hop BFD again every 10 minutes |
| `bfd` | Single-hop BFD only |
| `echo` | RFC 9747 echo only |

## Seen working

**Single-hop BFD on RDK-B 2026Q1 against osvbng** (64-bit Arm, emulated
in [cpe-labs](https://github.com/ispx-limited/cpe-labs), the gateway's
WAN on a QinQ access circuit of
[osvbng](https://github.com/veesix-networks/osvbng) with subscriber BFD
on in the service profile):

- the session came Up at 1 second timers, 3 second detection, on both
  ends, each holding the other's discriminator;
- `osvbng clear circuit ac-1`:

  | Time | What happened |
  |---|---|
  | 0 s | The session cleared on osvbng |
  | 0.6 s | AdminDown from osvbng, Diag 7; renew asked of the gateway |
  | 4.3 s | osvbng has the session again, with the same address |
  | 6.7 s | BFD Up on both ends |

- the access link cut: both ends Down, Control Detection Time Expired,
  within 2.8 seconds; Up again 1.2 seconds after it was restored;
- BFD off in osvbng's profile: no answer to single-hop BFD, so RFC 9747
  echo, reflected by osvbng with TTL 254;
- app-sample-ipoe-health ran beside it, Up, on the same port 3785.

**Single-hop BFD against FRR 10.2.1's `bfdd`**, an independent
implementation, configured as a passive peer, with the app on a Linux
host as the gateway:

- the session came Up at 1 second timers, 3 times;
- when FRR changed its intervals to 2 seconds with a Poll Sequence, the
  app answered with a Final and the session stayed Up;
- `shutdown` on FRR's peer reached the app as AdminDown, once;
- with FRR's BFD stopped, the app went Down with Control Detection Time
  Expired after its detection time, and came back Up when FRR did.

**RFC 9747 echo on RDK-B 2026Q1 against osvbng** before it ran BFD:

| Time | What happened |
|---|---|
| | `auto`: no answer to single-hop BFD, so echo, Up through osvbng |
| 0 s | `osvbng clear circuit ac-1` |
| 4 s | Echo Down, Echo Function Failed; renew asked of the gateway |
| 7 s | osvbng has the session again, with the same address |
| 12 s | Echo Up |

osvbng returned every echo packet with TTL 254, which RFC 9747 requires
and the app checks. The same echo also detected loss and recovered
against FRR when its forwarding was switched off and on.

## Settings

| Variable | Sets | Default |
|---|---|---|
| `BFD_MODE` | `auto`, `bfd` or `echo` | `auto` |
| `BFD_DESIRED_MIN_TX_MS` | Desired Min TX Interval | 1000 |
| `BFD_REQUIRED_MIN_RX_MS` | Required Min RX Interval | 1000 |
| `BFD_DETECT_MULT` | Detect Mult, for both methods | 3 |
| `BFD_ECHO_INTERVAL_MS` | Echo's interval once Up. Before Up it is never under 1 second | 1000 |
| `BFD_RENEW` | `1` to renew the lease when the session goes down or the BNG sends AdminDown | off |
| `BFD_INTERFACE` | The WAN interface | the interface of the IPv4 default route |
| `BFD_CLIENT_SOCKET` | The Broker's socket for clients, to renew | `/var/run/usp/broker_agent_path`, then `/run/usp/broker_agent_path` |
| `BFD_SERVICE_SOCKET` | The Broker's socket for Services, to publish | `/var/run/usp/broker_controller_path`, then `/run/usp/broker_controller_path` |

## Why seconds, not milliseconds

BFD is best known for detecting a failure in tens of milliseconds. On a
router that comes from hardware: the line card or network processor
sends and checks the packets itself, so the timers do not depend on a
busy control plane, and a link with a backup path can be switched in
before traffic notices. That is what millisecond BFD is for.

A residential gateway's IPoE session is different:

- **There is nothing to fail over to.** The gateway has one WAN path.
  What BFD buys it is knowing the session is dead, and the recovery is a
  DHCP renew, which takes seconds on its own: 4.3 seconds for osvbng to
  have the session again in the run above. Detecting in 50 ms instead of
  3 s would not bring the line back any sooner.
- **The gateway has no BFD hardware.** This app runs in a container,
  scheduled on a CPU shared with Wi-Fi, routing and everything else on
  the box. It can keep a one-second pace; it cannot promise a
  sub-second one, and a missed deadline would be a false Down and a
  needless renew.
- **The BNG pays per subscriber.** A BNG holds one session for every
  subscriber that runs this. At one packet a second each way, 100,000
  subscribers are 100,000 packets a second; at 50 ms they would be
  2,000,000. osvbng runs subscriber BFD in its data plane and sets a
  floor of one second.
- **The old answer was minutes or hours.** Without BFD a gateway waits
  for its lease to run out. Three seconds is already the change that
  matters.

So the defaults are 1 second and a Detect Mult of 3, and the BNG can ask
for slower through its Required Min RX Interval.

## The object

`Device.X_CPECONTAINERS-IO_BFD.`

| Parameter | Type | Access | |
|---|---|---|---|
| `Mode` | string | read and write | `auto`, `bfd` or `echo` |
| `DesiredMinTxInterval` | unsignedInt | read and write | Milliseconds, 100 to 60000 |
| `RequiredMinRxInterval` | unsignedInt | read and write | Milliseconds, 100 to 60000 |
| `DetectMult` | unsignedInt | read and write | 1 to 255 |
| `EchoInterval` | unsignedInt | read and write | Milliseconds, 1000 to 3600000 |
| `Renew` | boolean | read and write | As the setting |
| `Method` | string | read | `bfd` or `echo`: what is running now |
| `SessionState` | string | read | `Down`, `Init` or `Up` |
| `LocalDiag`, `RemoteDiag` | string | read | RFC 5880 diagnostic, such as `ControlDetectionTimeExpired` |
| `RemoteState` | string | read | The other end's state, as last heard |
| `LocalDiscriminator`, `RemoteDiscriminator` | unsignedInt | read | |
| `TxInterval` | unsignedInt | read | Milliseconds, as negotiated, before jitter |
| `DetectionTime` | unsignedInt | read | Milliseconds |
| `Interface`, `IPAddress`, `Router` | string | read | The WAN, the lease and the BNG checked |
| `PacketsSent`, `PacketsReceived`, `DownCount`, `Renews` | unsignedInt | read | Since start |

| Event | Arguments | |
|---|---|---|
| `Up!` | `Method`, `IPAddress` | The session came Up |
| `Down!` | `Method`, `IPAddress`, `Diag` | The session went Down |
| `AdminDown!` | `IPAddress`, `RemoteDiag` | The BNG ended the session on purpose |

A Set of a timer changes it in place, with a Poll Sequence when the
session is Up. A Set of `Mode` starts again.

## What a BNG has to do

For single-hop BFD, hold a passive session per subscriber:

- create it only on a packet with Your Discriminator 0 from a bound
  subscriber's address on the circuit it arrived on;
- answer from the gateway address the subscriber was given in DHCP, to
  UDP 3784, with TTL 255, and drop anything received without TTL 255;
- when ending a session on purpose, send AdminDown a few times before
  deleting it, so the gateway renews at once.

For echo, nothing beyond routing the gateway's own address back to it,
without strict uRPF.

## What the gateway has to give it

- **The gateway's own network.** Single-hop BFD goes out as ordinary UDP
  from the leased address.
- **A packet socket** (CAP_NET_RAW), for both methods. A gateway's
  firewall drops input by default, and the BNG's BFD replies, from its
  own source port to 3784, match no flow connection tracking knows: on
  RDK-B 2026Q1 they never reached an ordinary socket. The app reads them
  from a packet socket, before the firewall, and keeps a UDP socket bound
  to 3784 only so that the kernel does not answer with ICMP port
  unreachable where they are let in. Echo needs one anyway: an ordinary
  socket cannot send a packet for a local address out of an interface,
  or receive one that comes back with a local source.
- **The Broker's sockets**, to publish the object and to renew.

## Install

### On RDK-B

The release's `bfd-rdkb-arm64.tar` and `bfd-rdkb-armv7.tar` share the
gateway's network, grant CAP_NET_RAW and bind in the Broker's sockets.
They work as they are, in `auto` with renewing off. To change a setting,
make a bundle around the released binary with
[`rdkb/bundle.sh`](rdkb/bundle.sh), which needs `jq`:

```bash
rdkb/bundle.sh bfd-aarch64-unknown-linux-musl arm64 bfd.tar BFD_RENEW=1
```

Serve it from a host whose name has a dot in it, then:

```
Device.SoftwareModules.InstallDU(
  URL="http://<host>/bfd.tar",
  UUID="<a UUID>",
  ExecutionEnvRef="default")
```

### On prplOS and OpenWrt

Not yet. Both run apps in a network of their own, behind the gateway.
TR-181 2.22's `NetworkConfig.ShareParentNetwork` asks for the gateway's
network at install; neither has run with it here.

## Footprint

| | |
|---|---|
| Binary, armv7 | 470 KB |
| Binary, aarch64 | 456 KB |
| Binary, mips64 | 667 KB |
| Binary, x86_64 and the image | 504 KB |
| Resident memory, running on RDK-B 2026Q1 | 484 KB |
| Threads | 2: the session and the Broker connection |
| Writes to storage | none |
| On the wire | One 52-byte IPv4 packet each way per interval |

CI fails a binary over 1 MB.

## Releases

Each release publishes static binaries for armv7, aarch64, x86_64 and mips64
with `SHA256SUMS` and a build provenance attestation each, and an image
for the same architectures at
`ghcr.io/cpecontainers/app-sample-bfd:<version>`, signed with cosign's
keyless signing. `image.txt` on the release gives the image by digest.

Each architecture's image is also tagged by itself, `<version>-amd64`,
`<version>-arm64`, `<version>-armv7` and `<version>-mips64`. `images-by-architecture.txt`
on the release lists them by digest, and each is signed.

Each release also carries `bfd-rdkb-arm64.tar` and `bfd-rdkb-armv7.tar`,
for RDK-B, which pulls no image: OCI bundles around the same binaries,
in the same `SHA256SUMS` and attestations.

## Limitations

- No authentication. RFC 9747 recommends it for echo; per-subscriber keys
  for single-hop BFD cannot be provisioned.
- IPv4 only.
- Echo's source address is the leased address, as the IPoE draft has it.
  RFC 5881 says an echo packet's source SHOULD NOT be in the interface's
  subnet, so the far end does not send ICMP redirects; an IPoE gateway
  usually has no other address. A Linux router with redirects on sent
  none in the lab; osvbng was not checked for them.
- One session, on one interface.
- Run on RDK-B 2026Q1 only, emulated. Not on prplOS, OpenWrt or
  hardware, and not through a reboot, after which RDK-B leaves an app
  stopped until it is set `Active`. The armv7 bundle has not been run.
