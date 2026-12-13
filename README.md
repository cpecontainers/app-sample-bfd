# app-template

A starting point for an app that runs on a broadband gateway.

It holds everything around the app and almost no app: a static build
for three architectures, an image that contains only the binary, a size
budget that CI enforces, signed releases, a manifest, and a procedure
for proving an install on real gateway firmware. The code is a
heartbeat of about a hundred lines, there so that all of that can be
seen working before the first line of a real app is written.

[app-sample-probe](https://github.com/cpecontainers/app-sample-probe) is an app built from
this template.

## The space an app gets

A gateway is a networking appliance with a little room left over. Plan
for an app container of about 16 MB of memory and a few megabytes of
disk for everything in it; some gateways give no more. The gateway's
total memory is not the number that matters.

The heartbeat, measured, is the floor an app starts from:

| | |
|---|---|
| Binary, armv7 | 364 KB |
| Binary, aarch64 | 351 KB |
| Binary, x86_64 and the image | 380 KB |
| Resident memory, running on prplOS 5.2.1 | 344 KB |
| Processes and threads | 1 |
| Writes to storage | none |

Three choices keep an app near it:

- **One static binary in an empty image.** No shell, no libc, no base
  layer. What the image holds is what the gateway stores and loads.
- **No TLS library.** One is about a megabyte. The heartbeat reports
  over plain HTTP; add TLS when the app needs it and state what it
  cost.
- **Bounded everything.** A fixed number of sockets and buffers, totals
  and not samples, nothing kept that grows.

## Run it

```bash
cargo run -- --once
APP_INTERVAL_SECONDS=5 APP_COLLECTOR_URL=http://collector.example/reports cargo run
```

Settings are environment variables, because that is the one channel
every software module runtime gives an app at install.

| Variable | Sets | Default |
|---|---|---|
| `APP_INTERVAL_SECONDS` | Time between heartbeats | 60 |
| `APP_COLLECTOR_URL` | `http://` URL each heartbeat is posted to | none |

Each heartbeat is one line on stdout and, with a collector, one POST:

```json
{"app":"app","version":"0.0.0","time":1796938963,"count":1}
```

On a gateway stdout usually goes nowhere, so the POST is the only sign
of life anyone outside can see. An app needs one.

## Start an app from it

Use this repository as a template, then:

1. Rename `app`: the package in `Cargo.toml`, the binary in
   `Dockerfile`, `.github/workflows/release-please.yml`,
   `.github/workflows/ci.yml` and `rdkb/config.json`, and the name in
   `app.yaml`.
2. Replace `src/main.rs` with the app. `src/report.rs`, the HTTP POST,
   is worth keeping. Keep the settings in the environment, and report
   what the container could not do instead of failing quietly.
3. Give `rdkb/config.json` what the app needs on RDK-B: its settings
   and their defaults in `env`, and the mounts. It shares the gateway's
   network and resolver as it stands; a USP Service also needs the
   Broker's sockets, `/var/run/usp`, bound in.
4. Set the app's size budget in `app.yaml` and
   `.github/workflows/ci.yml`. Raise it deliberately, with the reason.
5. Run the procedure in [docs/testing.md](docs/testing.md) and keep
   what it showed.

Name the repository for what it is. In the cpecontainers organisation a
sample app is `app-sample-<name>` and a maintained app is
`app-<name>`; `app-template` is this repository and no app takes that
name. The image is published under the repository's name, so the two
never differ. Repositories elsewhere are named as their owners like.

`app.yaml` says what the app is, what it ships and what it needs from a
gateway. List what it needs under `spec.requires`, by the names in the
index's [features.yaml](https://github.com/cpecontainers/index/blob/main/features.yaml),
each as required or optional, with what the app does without it. The
catalogue shows each with its description, and
[cpecontainers.io/features](https://cpecontainers.io/features/) lists
them all with how a gateway provides each. A need no name covers is
added there by pull request, not invented in one app.

[docs/gateways.md](docs/gateways.md) is what a gateway gives an app and
what it withholds without saying so. Read it before the first install:
on each firmware it describes, a mistake can end with the app reported
as running and doing nothing.

## Releases

Merging the Release PR tags the version and publishes, from the release
workflow: static binaries for armv7, aarch64 and x86_64 with
`SHA256SUMS` and a build provenance attestation each, and an image for
the same three architectures at `ghcr.io/<owner>/<repo>:<version>`,
signed with cosign's keyless signing. `image.txt` on the release gives
the image by digest.

Each architecture's image is also tagged by itself, `<version>-amd64`,
`<version>-arm64` and `<version>-armv7`, for gateways whose puller
cannot read a multi-architecture image. `images-by-architecture.txt` on
the release lists them by digest, and each is signed.

Two settings belong to the repository's owner:

- The Release PR is opened by the workflow. Allow it under Settings,
  Actions, General, "Allow GitHub Actions to create and approve pull
  requests", for the organisation and the repository. Without it the
  release workflow fails on its first run.
- A new package on `ghcr.io` starts private. Make it public in the
  package's settings after the first release.

RDK-B pulls no image. Its software module manager fetches a tar of an
OCI bundle over HTTP and runs it with Dobby, so each release also
carries `<name>-rdkb-arm64.tar` and `<name>-rdkb-armv7.tar`, around the
same binaries and in the same sums and attestations. An install passes
an app no settings on RDK-B; they are in the bundle. To change one,
make a bundle around the released binary:

```bash
rdkb/bundle.sh app-aarch64-unknown-linux-musl arm64 app.tar \
  APP_COLLECTOR_URL=http://collector.example/reports
```

Serve it over HTTP from a host whose name has a dot in it, and install
it by URL with `ExecutionEnvRef="default"`.

No gateway we know of checks a signature at install. The signatures are
for whoever serves the package to the gateway to check first.

This repository publishes no releases of its own; its release workflow
is switched off here and runs in the repositories made from it.

## Limitations

- `http://` collectors only, and no credentials.
- Settings are read at start. Changing one is a reinstall or a restart.
- The heartbeat has run on prplOS 5.2.1 (x86-64, emulated) and, from
  its bundles, on RDK-B 2026Q1 (64-bit Arm, emulated). The gateway
  notes also cover OpenWrt, from runs of
  [app-sample-probe](https://github.com/cpecontainers/app-sample-probe). Nothing here says
  anything runs on other firmware, or on hardware.
- The RDK-B bundles have run on the 64-bit Arm reference image only,
  the armv7 one as a 32-bit process on its 64-bit kernel. Neither has
  run on a 32-bit gateway.
