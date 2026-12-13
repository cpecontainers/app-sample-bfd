#!/bin/sh
# Makes the package RDK-B installs: a tar of an OCI bundle, config.json and
# rootfs at its top level. RDK-B's software module manager (dsm) fetches it
# over HTTP and runs it with Dobby. It pulls nothing from a registry, and an
# install passes the app no settings, so the settings are in config.json.
#
#   rdkb/bundle.sh <static binary> <arm64|arm> <output.tar> [NAME=value ...]
#
# Each NAME=value sets one of the app's settings in the bundle, replacing
# the default config.json gives it.
#
# Needs jq and GNU tar.
set -eu

bin=${1:?usage: bundle.sh <binary> <arm64|arm> <output.tar>}
arch=${2:?usage: bundle.sh <binary> <arm64|arm> <output.tar>}
out=${3:?usage: bundle.sh <binary> <arm64|arm> <output.tar>}
shift 3
case $arch in arm64 | arm) ;; *) echo "bundle.sh: arch is arm64 or arm" >&2 && exit 2 ;; esac

config=$(dirname "$0")/config.json
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

target=$(jq -er '.process.args[0]' "$config")
jq --arg arch "$arch" '.platform.arch = $arch' "$config" > "$work/config.json"
for setting in "$@"; do
    case $setting in *=*) ;; *) echo "bundle.sh: $setting is not NAME=value" >&2 && exit 2 ;; esac
    jq --arg s "$setting" --arg n "${setting%%=*}=" \
        '.process.env = [.process.env[] | select(startswith($n) | not)] + [$s]' \
        "$work/config.json" > "$work/next.json"
    mv "$work/next.json" "$work/config.json"
done
mkdir -p "$work/rootfs$(dirname "$target")" "$work/rootfs/dev" "$work/rootfs/proc" \
    "$work/rootfs/tmp" "$work/rootfs/etc" "$work/rootfs/var/run/usp"
# A file must exist for a file to be bind-mounted over it.
: > "$work/rootfs/etc/resolv.conf"
install -m 0755 "$bin" "$work/rootfs$target"

tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner --mode=u+rwX,go+rX,go-w -C "$work" -cf "$out" config.json rootfs
