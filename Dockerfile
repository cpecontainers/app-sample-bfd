# syntax=docker/dockerfile:1.7
#
# Static musl builds for every target architecture, cross-compiled on the
# build host with cargo-zigbuild, then a scratch image per platform:
#
#   docker buildx build --platform linux/arm/v7,linux/arm64,linux/amd64 -t app .
#   docker build --target binaries -o out .     # just the binaries
FROM --platform=$BUILDPLATFORM rust:1.94-slim-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends python3-pip xz-utils \
    && pip3 install --break-system-packages --no-cache-dir ziglang==0.13.0 \
    && rm -rf /var/lib/apt/lists/*
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    cargo install --locked cargo-zigbuild@0.19.8 \
    && rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl armv7-unknown-linux-musleabihf
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    set -e; mkdir -p /out; \
    for t in x86_64-unknown-linux-musl aarch64-unknown-linux-musl armv7-unknown-linux-musleabihf; do \
      cargo zigbuild --locked --release --target "$t"; \
      cp "target/$t/release/app" "/out/app-$t"; \
    done; \
    ls -l /out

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
      *) echo "unsupported $TARGETARCH$TARGETVARIANT" >&2; exit 1 ;; \
    esac; cp "/out/app-$t" /app

FROM scratch
COPY --from=pick /app /usr/bin/app
ENTRYPOINT ["/usr/bin/app"]
