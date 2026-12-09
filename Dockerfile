# Stage 1: UI Builder
FROM node:22-bookworm-slim AS ui-builder
WORKDIR /ui
COPY ui/package*.json ./
RUN npm ci
COPY ui/ .
RUN npm run build

# Stage 2: Build the server with the repository's lockfile.
FROM rust:1.91.1-bookworm AS builder
RUN apt-get update && apt-get install -y --no-install-recommends \
    cmake pkg-config libssl-dev libcurl4-openssl-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY . .
RUN cargo build --locked --release -p acteon-server

# Stage 3: Apply Debian's OpenSSL and glibc security updates until distroless includes them.
# Preserve package metadata so SBOM and vulnerability scans see the real versions.
FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime-security
WORKDIR /packages
RUN apt-get update && apt-get download libssl3=3.0.22-1~deb12u2 libc6=2.36-9+deb12u15 \
    && mkdir -p /runtime-overlay/var/lib/dpkg/status.d \
    && for pkg in libssl3 libc6; do \
         dpkg-deb --extract "${pkg}_"*.deb /runtime-overlay; \
         rm -rf /package-control; \
         dpkg-deb --control "${pkg}_"*.deb /package-control; \
         cp /package-control/control "/runtime-overlay/var/lib/dpkg/status.d/${pkg}"; \
         cp /package-control/md5sums "/runtime-overlay/var/lib/dpkg/status.d/${pkg}.md5sums"; \
       done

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
