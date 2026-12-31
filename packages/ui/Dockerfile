# syntax=docker/dockerfile:1
FROM cgr.dev/chainguard/rust:latest-dev AS builder

USER root
RUN apk add --no-cache protoc protobuf-dev >/dev/null

ENV CARGO_HOME=/usr/local/cargo \
    CARGO_TARGET_DIR=/target
WORKDIR /cowabungaai

COPY rust/Cargo.toml rust/Cargo.lock rust/rust-toolchain.toml ./
COPY rust/crates ./crates
COPY rust/proto ./proto
COPY rust/migrations ./migrations
COPY rust/.cargo ./.cargo
COPY rust/deny.toml ./

RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/target,sharing=locked \
    cargo build --release -p cowabunga-ui --bin cowabunga-ui && \
    cp /target/release/cowabunga-ui /cowabunga-ui

FROM cgr.dev/chainguard/glibc-dynamic:latest AS runtime

# Add CowabungaAI labels
LABEL org.opencontainers.image.title="CowabungaAI UI"
LABEL org.opencontainers.image.description="Rust/Leptos SSR web UI for CowabungaAI"
LABEL org.opencontainers.image.vendor="CowabungaAI"
LABEL org.opencontainers.image.authors="CowabungaAI Team"
LABEL org.opencontainers.image.source="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.documentation="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.licenses="BSL-1.1"
LABEL org.opencontainers.image.version="0.14.0"
LABEL maintainer="CowabungaAI Team"

COPY --chmod=0755 --from=builder /cowabunga-ui /usr/local/bin/cowabunga-ui
# Ship the lockfile so image SBOM scanners (syft) can attribute crate-level deps
# to the statically stripped binary.
COPY --from=builder /cowabungaai/Cargo.lock /usr/local/share/cowabunga/Cargo.lock

ENV LEPTOS_SITE_ADDR=0.0.0.0:3000
ENV LEPTOS_OUTPUT_NAME=cowabunga-ui

USER 65532:65532

EXPOSE 3000

ENTRYPOINT ["/usr/local/bin/cowabunga-ui"]
