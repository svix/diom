# syntax=docker/dockerfile:1
#
# NOTE: build from the root directory with `docker build -f infra/operator/Dockerfile .`

# Using https://github.com/LukeMathWalker/cargo-chef for better layer caching

ARG TARGETARCH

# Wolfi's Rust package is built without PGO, BOLT or jemalloc, which makes release builds much
# slower, so use the official toolchain. To bump it, take the hashes from
# https://static.rust-lang.org/dist/rust-<version>-<arch>-unknown-linux-gnu.tar.xz.sha256
# and keep the version in sync with ci_toolchain_rust in the workflows.
FROM scratch AS rust-dist-amd64
ADD --checksum=sha256:5326b36c53de11d148c8f8dab6553a3d1006c2cfd32123683073fad3c302605b \
    https://static.rust-lang.org/dist/rust-1.98.1-x86_64-unknown-linux-gnu.tar.xz /rust.tar.xz

FROM scratch AS rust-dist-arm64
ADD --checksum=sha256:0b514a8cc1cbcd939bff0f151661fe58b6ea5c7a7f645a5098c69e32e8c1e0a2 \
    https://static.rust-lang.org/dist/rust-1.98.1-aarch64-unknown-linux-gnu.tar.xz /rust.tar.xz

# hadolint ignore=DL3006
FROM rust-dist-${TARGETARCH} AS rust-dist

# Base image for planner and build - keep in sync with root Dockerfile
FROM cgr.dev/chainguard/wolfi-base@sha256:37b0731176b66bf79b928f00b7f0c650d18c633a862ac6b131eef58d2072e709 AS chef
SHELL ["/bin/sh", "-eux", "-c"]
RUN --mount=target=/var/cache/apk,type=cache,sharing=locked --mount=target=/tmp,type=cache,sharing=locked <<EOF
    apk add bash~5 \
        xz~5 \
        build-base~1 \
        openssl-dev~4 \
        zlib-dev~1.3 \
        git~2
EOF

# hadolint ignore=DL4006
RUN --mount=type=bind,from=rust-dist,target=/tmp/rust-dist <<EOF
    mkdir /tmp/rust
    xz -dc /tmp/rust-dist/rust.tar.xz | tar -x -C /tmp/rust
    bash /tmp/rust/rust-*/install.sh --prefix=/usr/local --disable-ldconfig \
        --components="rustc,cargo,rust-std-$(uname -m)-unknown-linux-gnu"
    rm -rf /tmp/rust
EOF

SHELL ["/bin/sh", "-eux", "-c"]

RUN <<EOF
    cargo install --locked cargo-chef@0.1.77
    cargo install --locked cargo-sbom@0.10.0
EOF

WORKDIR /app

# Build plan environment
FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

# Build environment
FROM chef AS build
SHELL ["/bin/sh", "-eux", "-c"]

ARG __BUST_DOCKER_BUILD_CACHE=2026-09-14

COPY --from=planner /app/recipe.json recipe.json

# Build dependencies - this is the caching Docker layer
RUN cargo chef cook --release -p diom-operator --recipe-path recipe.json

# Build the operator
COPY . .

ARG CARGO_LOG
ARG GITHUB_SHA
ARG RELEASE_VERSION
ARG WRITE_EXECUTABLE_METADATA="1"
RUN <<EOF
    cargo build --release -p diom-operator --bin diom-operator --frozen
    cargo sbom > /app/diom-operator.spdx
    strip target/release/diom-operator
    # Keep only the binary in this layer: exporting the target dir to the build cache is slow
    mv target/release/diom-operator /app/diom-operator-bin
    rm -rf target
EOF

# Production
FROM cgr.dev/chainguard/wolfi-base@sha256:37b0731176b66bf79b928f00b7f0c650d18c633a862ac6b131eef58d2072e709 AS prod
SHELL ["/bin/sh", "-eux", "-c"]

RUN --mount=target=/var/cache/apk,type=cache,sharing=locked --mount=target=/tmp,type=cache,sharing=locked <<EOF
    apk update
    apk add ca-certificates~20260909-r3
    update-ca-certificates
EOF

RUN <<EOF
    mkdir -p /app
    addgroup -S -g 1000 appgroup
    adduser -G appgroup -S -u 1000 appuser
    chown -R appuser:appgroup /app
    mkdir -p /home/appuser
    chown -R appuser:appgroup /home/appuser
EOF

USER 1000:1000
WORKDIR /home/appuser

COPY --chown=root:root --chmod=755 --from=build /app/diom-operator-bin /usr/local/bin/diom-operator
COPY --chown=root:root --chmod=644 --from=build /app/diom-operator.spdx /diom-operator.spdx

LABEL org.opencontainers.image.authors="support@svix.com" \
      org.opencontainers.image.url="https://diom.svix.com" \
      org.opencontainers.image.documentation="https://diom.svix.com/docs" \
      org.opencontainers.image.description="The Diom backend components platform, kubernetes operator component" \
      org.opencontainers.image.title="diom operator" \
      org.opencontainers.image.vendor="Svix" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.source="https://github.com/svix/diom" \
      org.opencontainers.image.base.name="cgr.dev/chainguard/wolfi-base"

ENTRYPOINT ["/usr/local/bin/diom-operator"]
