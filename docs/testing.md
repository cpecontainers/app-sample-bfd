# Proving an app on gateway firmware

A unit test shows the code is right. It does not show that a gateway
will install the image, give it a network, or let its packets out. This
procedure does, on real gateway firmware in a container, with no
gateway and no ACS.

It uses the prplOS harness from
[cpe-labs](https://github.com/ispx-limited/cpe-labs), which boots the
prpl Foundation's firmware under QEMU. It needs Docker and, for
reasonable speed, `/dev/kvm`. Build the harness image first, from a
checkout of cpe-labs: `docker build -t prplos-harness harness/prplos/`.

## Set up

A network, a registry the gateway can pull from, a receiver that prints
what it is sent, and a gateway:

```bash
docker network create lab

mkdir certs
openssl req -x509 -newkey rsa:2048 -nodes -days 30 -subj "/CN=registry.lab" \
  -addext "subjectAltName=DNS:registry.lab" -keyout certs/key.pem -out certs/cert.pem
docker run -d --name registry --network lab --network-alias registry.lab \
  -v "$PWD/certs:/certs:ro" -e REGISTRY_HTTP_ADDR=0.0.0.0:443 \
  -e REGISTRY_HTTP_TLS_CERTIFICATE=/certs/cert.pem -e REGISTRY_HTTP_TLS_KEY=/certs/key.pem \
  registry:2

docker run -d --name collector --network lab python:3.12-alpine python -c '
import http.server
class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        print(self.rfile.read(int(self.headers["Content-Length"])).decode(), flush=True)
        self.send_response(204); self.end_headers()
    def log_message(self, *a): pass
http.server.ThreadingHTTPServer(("0.0.0.0", 80), H).serve_forever()'

docker run -d --name gateway --network lab --device /dev/kvm \
  -e REGISTRY_INSECURE=1 prplos-harness
```

The gateway's resolver does not answer for names on the lab network, so
give the app the collector's address:

```bash
COLLECTOR=$(docker inspect collector --format '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}')
```

## Install

Build for the gateway's architecture and push:

```bash
docker build --platform linux/amd64 -t app:test .
docker run --rm --network lab -v /var/run/docker.sock:/var/run/docker.sock \
  quay.io/skopeo/stable copy --dest-tls-verify=false \
  docker-daemon:app:test docker://registry.lab/app:test
```

Wait for the execution environment, then install. If it has not come
up two minutes after a first boot, reboot the gateway
(`docker exec gateway prplctl run "(sleep 3; reboot) &"`) and wait again:

```bash
until docker exec gateway prplctl run "ubus-cli 'SoftwareModules.ExecEnv.1.Status?'" | grep -q '"Up"'; do sleep 10; done

UUID=$(python3 -c "import uuid; print(uuid.uuid5(uuid.NAMESPACE_DNS, 'app.example'))")
docker exec gateway prplctl run "ubus-cli \"SoftwareModules.InstallDU(URL='docker://registry.lab/app:test', UUID='$UUID', ExecutionEnvRef='generic', NetworkConfig={AccessInterfaces=[{Reference='Lan'},{Reference='Wan'}]}, EnvVariable=[{Key='APP_INTERVAL_SECONDS',Value='30'},{Key='APP_COLLECTOR_URL',Value='http://$COLLECTOR/reports'}])\""
```

## What to check, and where

| Behaviour | Where to look |
|---|---|
| It installed and started | `ubus-cli 'SoftwareModules.ExecutionUnit.*.Status?'` reads `Active` |
| It is doing its job | `docker logs collector`: a line an interval |
| What it costs | `ubus-cli 'SoftwareModules.ExecutionUnit.*.MemoryInUse?'` |
| It survives a reboot | `prplctl run "(sleep 3; reboot) &"`, then reports resume with nothing done by hand |
| It stops when removed | `ubus-cli 'SoftwareModules.DeploymentUnit.1.Uninstall()'`, then no line for two intervals |

The first row is the weakest evidence and the second the strongest.
Record the firmware build with the result:
`docker exec gateway prplctl run "cat /etc/openwrt_release"`.

Reboot from inside the firmware as above, not with `docker restart`,
and detached as shown, so the command returns before the gateway goes
down. The harness types commands into the gateway's console: one still
being typed during a restart lands in the boot loader and the gateway
stops there. The first command after a reboot can be lost for the same
reason; send it again.

## Record the result

A result is kept in `compatibility.yaml` at the root of the app's
repository, one record per firmware build. The cpecontainers catalogue
reads it from the default branch and shows every build without a record
as unknown.

```yaml
apiVersion: cpecontainers.io/v1alpha1
kind: CompatibilityRecords
records:
  - appVersion: 0.1.0
    date: 2026-12-10
    firmware:
      name: prplOS
      version: 5.2.1
      build: r0+32319-24d86c7a82     # from /etc/openwrt_release
      architecture: x86-64
      target: emulated                # or hardware
    executionEnvironment: generic (lxc:5.0.3)
    evidence:
      tier: reproduced                # this harness; anyone can run it again
      harness: https://github.com/ispx-limited/cpe-labs
    result: pass                      # pass, partial or fail
    measured:
      memoryBytes: 344000             # MemoryInUse
    checks:                           # pass, fail or unavailable
      - name: install
        result: pass
      - name: reboot
        result: pass
        note: Back by itself after a reboot.
```

A run that was not made on a public harness is recorded with
`tier: reported` and `reportedBy`, a `name` and optionally a `url`, in
place of `harness`. Name a check after the requirement in `app.yaml` it
proves where there is one. Write down what was measured and nothing
else: a record for a build is a statement that the run happened.

The template ships no `compatibility.yaml`, so that a new app does not
start with a result it has not earned.

## From a device in the home

An app that changes the gateway or serves the home is checked from a
device on the gateway's LAN. Start the gateway with one:

```bash
docker run -d --name gateway --network lab --device /dev/kvm \
  --cap-add NET_ADMIN --device /dev/net/tun \
  -e REGISTRY_INSECURE=1 -e HOME_DEVICE=1 prplos-harness
```

`home` runs a command as that device, through the gateway:

```bash
docker exec gateway home curl -s -o /dev/null -w '%{http_code}\n' http://collector/
docker exec gateway home curl -s http://192.168.1.1:8080/
```

Record what the device saw, not what the table says. A rule can be
written exactly as intended and do something else.

## What this does not show

The harness is x86-64 and emulated. It says nothing about ARM, about a
vendor's firmware, about Wi-Fi clients, or about memory on real hardware. A result from it
is a result for this firmware build in emulation.
