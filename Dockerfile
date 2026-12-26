# syntax=docker/dockerfile:1

# openSUSE bases in both stages (Tom, 2026-12-25: geckonia production
# images use openSUSE bases). The build stage is full Tumbleweed; the
# compiler is NOT the distro rust package, whose version rolls with
# the snapshot -- rustup installs the exact RUST_VERSION pin, which
# the shared toolchain-drift action compares against rust-toolchain.toml.
# Bump RUST_VERSION and rust-toolchain.toml together.
# Both FROMs carry a digest for the same reason the workflows SHA-pin
# actions: the release's two architecture legs run on separate
# runners, and a tag republished between them would build each from
# different base contents. Dependabot's docker ecosystem bumps the
# digests weekly.
FROM registry.opensuse.org/opensuse/tumbleweed:latest@sha256:f1478da346b1dfd65f4edc40e37920bc25816393669111fe88a8542ce8e6c98f AS build
ARG RUST_VERSION=1.100.1
# gcc for aws-lc-sys (the rustls crypto provider compiles C from
# source), cmake plus a make generator for its build, rustup for
# the pinned toolchain.
RUN zypper --non-interactive refresh && \
    zypper --non-interactive install --no-recommends \
        gcc cmake make rustup && \
    zypper clean --all && \
    rustup toolchain install "${RUST_VERSION}" --profile minimal && \
    rustup default "${RUST_VERSION}" && \
    [ "$(rustc --version | cut -d" " -f2)" = "${RUST_VERSION}" ]
ENV PATH=/root/.cargo/bin:$PATH
# Image is a shipped artifact; tarball/deb already embed .dep-v0.
RUN cargo install cargo-auditable --locked --version 0.7.5
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN --mount=type=cache,target=/root/.cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo auditable build --release --locked -p bugwarden && \
    cp target/release/bugwarden /out

# BCI micro: the smallest openSUSE runtime tier (MicroOS-derived,
# ~22 MB, glibc + CA bundle + coreutils). The shell and coreutils
# are removed so the shipped surface stays distroless-shaped:
# no shell or coreutils remain for an attacker who reaches the
# container to run. scripts/container-smoke.sh pins the no-shell
# property, the uid and the CA bundle.
FROM registry.opensuse.org/opensuse/bci/bci-micro:latest@sha256:b061af631c8a1f7d2fcf89dcaa8955edb04e6c2872bf4d8d5b513b1adc2c4e69
RUN rm -rf /usr/bin/* /usr/sbin/*
ARG VERSION=dev
LABEL org.opencontainers.image.title="bugwarden" \
      org.opencontainers.image.url="https://github.com/geckonia/bugwarden" \
      org.opencontainers.image.vendor="geckonia" \
      org.opencontainers.image.source="https://github.com/geckonia/bugwarden" \
      org.opencontainers.image.description="MCP server for Bugzilla with operator-controlled security guards" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.version="${VERSION}"
COPY --from=build /out /usr/local/bin/bugwarden
# The one runtime library BCI micro lacks: the glibc binary needs
# libgcc_s (libc/libm are in micro). Copied from the build stage so
# it matches the compiler that produced the binary; the container
# smoke in CI/release catches any glibc skew between the two
# digest-pinned bases.
COPY --from=build /usr/lib64/libgcc_s.so.1 /usr/lib64/libgcc_s.so.1
# The bare binary falls back to a built-in allow-all policy when --policy is
# absent; naming the mount point here makes the image refuse to start instead.
# SSL_CERT_FILE names the openSUSE bundle explicitly:
# rustls-native-certs probes Debian-shaped paths by default and
# would not find /etc/ssl/ca-bundle.pem on its own.
ENV MCP_TRANSPORT=http \
    MCP_HOST=0.0.0.0 \
    MCP_PORT=8000 \
    BUGWARDEN_POLICY=/etc/bugwarden/policy.toml \
    SSL_CERT_FILE=/etc/ssl/ca-bundle.pem
EXPOSE 8000
# Numeric: BCI micro has no nonroot passwd entry. 65532 is the uid
# the deployment docs pin (compose.yaml, README, quadlet).
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/bugwarden"]
