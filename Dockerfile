# Stage 1: UI Builder
FROM node:22-bookworm-slim AS ui-builder
WORKDIR /ui
COPY ui/package*.json ./
RUN npm ci
COPY ui/ .
RUN npm run build

# Stage 2: Build the server with the repository's lockfile.
FROM rust:1.88-bookworm AS builder
RUN apt-get update && apt-get install -y --no-install-recommends \
    cmake pkg-config libssl-dev libcurl4-openssl-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY . .
RUN cargo build --locked --release -p acteon-server

# Stage 3: Apply Debian's OpenSSL security update until distroless includes it.
# Preserve package metadata so SBOM and vulnerability scans see the real version.
FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime-security
WORKDIR /packages
RUN apt-get update && apt-get download libssl3=3.0.22-1~deb12u2 \
    && dpkg-deb --extract libssl3_*.deb /runtime-overlay \
    && dpkg-deb --control libssl3_*.deb /package-control \
    && mkdir -p /runtime-overlay/var/lib/dpkg/status.d \
    && cp /package-control/control /runtime-overlay/var/lib/dpkg/status.d/libssl3 \
    && cp /package-control/md5sums /runtime-overlay/var/lib/dpkg/status.d/libssl3.md5sums

# Stage 4: Match the builder's Debian release; no shell or package manager.
# Keep the distro explicit and update this digest with container scan validation.
FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f AS runtime
COPY --from=runtime-security /runtime-overlay/ /
WORKDIR /app
COPY --from=builder /app/target/release/acteon-server /usr/local/bin/acteon-server
COPY --from=ui-builder /ui/dist /app/ui/dist
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/acteon-server"]
