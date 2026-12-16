# syntax=docker/dockerfile:1.7
#
# Static musl builds for every target architecture, cross-compiled on the
# build host with cargo-zigbuild, then a scratch image per platform:
#
#   docker buildx build --platform linux/arm/v7,linux/arm64,linux/amd64,linux/mips64 -t bfd .
#   docker build --target binaries -o out .     # just the binaries
#   docker build --target test-mips64 .         # the tests, run as mips64
FROM --platform=$BUILDPLATFORM rust:1.94-slim-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends python3-pip xz-utils \
    && pip3 install --break-system-packages --no-cache-dir ziglang==0.13.0 \
    && rm -rf /var/lib/apt/lists/*
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    cargo install --locked cargo-zigbuild@0.19.8 \
    && rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl armv7-unknown-linux-musleabihf
# linux/mips64 (big-endian, n64) has no prebuilt std, so std is built
# from source on a pinned nightly, linked by zig against its own musl.
# That nightly is the last whose std carries libc 0.2.189: in 0.2.190
# and 0.2.191, mips64 gets the generic SOL_SOCKET and SO_* values and
# every socket option fails. A Cargo.lock with libc holds it at 0.2.189.
ARG MIPS64_NIGHTLY=nightly-2026-10-15
RUN rustup toolchain install "$MIPS64_NIGHTLY" --profile minimal --component rust-src \
    && printf '#!/bin/sh\nexec python3 -m ziglang cc -target mips64-linux-musl "$@"\n' >/usr/local/bin/zcc-mips64 \
    && chmod +x /usr/local/bin/zcc-mips64
ENV CARGO_TARGET_MIPS64_UNKNOWN_LINUX_MUSLABI64_LINKER=zcc-mips64 \
    CARGO_TARGET_MIPS64_UNKNOWN_LINUX_MUSLABI64_RUSTFLAGS="-C target-feature=+crt-static -C link-self-contained=no"
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    set -e; mkdir -p /out; \
    for t in x86_64-unknown-linux-musl aarch64-unknown-linux-musl armv7-unknown-linux-musleabihf; do \
      cargo zigbuild --locked --release --target "$t"; \
      cp "target/$t/release/bfd" "/out/bfd-$t"; \
    done; \
    t=mips64-unknown-linux-muslabi64; \
    cargo "+$MIPS64_NIGHTLY" build --locked --release --target "$t" -Zbuild-std=std,panic_abort; \
    cp "target/$t/release/bfd" "/out/bfd-$t"; \
    ls -l /out

# The tests on a big-endian CPU, under qemu: /proc and network byte
# order bugs show here and nowhere else.
FROM build AS test-mips64
RUN apt-get update && apt-get install -y --no-install-recommends qemu-user && rm -rf /var/lib/apt/lists/*
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    CARGO_TARGET_MIPS64_UNKNOWN_LINUX_MUSLABI64_RUNNER=qemu-mips64 \
    cargo "+$MIPS64_NIGHTLY" test --locked --target mips64-unknown-linux-muslabi64 -Zbuild-std

FROM scratch AS binaries
COPY --from=build /out/ /

FROM --platform=$BUILDPLATFORM busybox:1.36 AS pick
ARG TARGETARCH
ARG TARGETVARIANT
COPY --from=build /out/ /out/
RUN case "$TARGETARCH$TARGETVARIANT" in \
      amd64) t=x86_64-unknown-linux-musl ;; \
      arm64) t=aarch64-unknown-linux-musl ;; \
      armv7) t=armv7-unknown-linux-musleabihf ;; \
      mips64) t=mips64-unknown-linux-muslabi64 ;; \
      *) echo "unsupported $TARGETARCH$TARGETVARIANT" >&2; exit 1 ;; \
    esac; cp "/out/bfd-$t" /bfd

FROM scratch
COPY --from=pick /bfd /usr/bin/bfd
ENTRYPOINT ["/usr/bin/bfd"]
