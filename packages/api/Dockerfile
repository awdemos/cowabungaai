ARG LOCAL_VERSION

FROM cgr.dev/chainguard/rust:latest-dev@sha256:7452caa52b29b5594d20481ec9808b36bc2e7fc7c97b60e6d90dbead8811db73 AS builder
USER 0:0

# Wolfi protoc ships /usr/bin/protoc and protobuf-dev ships well-known .proto includes; build-base is preinstalled.
# Retry transient CDN package download errors and verify protoc exists.
RUN for _ in 1 2 3 4 5; do \
      if apk add --no-cache --timeout 20 protoc protobuf-dev && /usr/bin/protoc --version && test -f /usr/include/google/protobuf/empty.proto; then break; fi; \
      sleep 3; \
    done && /usr/bin/protoc --version && test -f /usr/include/google/protobuf/empty.proto

WORKDIR /build
COPY rust/Cargo.toml rust/Cargo.lock rust/rust-toolchain.toml ./
COPY rust/crates ./crates
COPY rust/proto ./proto
COPY rust/migrations ./migrations
COPY rust/.cargo ./.cargo
COPY rust/deny.toml ./

# Release image builds should not fail on new lints from a newer pinned compiler; CI enforces -D warnings on 1.85.
# /usr/local/bin/cargo in Chainguard rust images wraps cargo with cargo-auditable for SBOM metadata.
ENV RUSTFLAGS="" \
    CARGO_HOME=/tmp/cargo-home
RUN cargo build --release --locked -p cowabunga-api --bin cowabunga-api \
    && mkdir -p /out/data && chown 65532:65532 /out/data

FROM cgr.dev/chainguard/glibc-dynamic:latest@sha256:8d154854285799e1f29d173513103a977f92d5445dd67477cda6d81c63f6042d AS runtime

LABEL org.opencontainers.image.title="CowabungaAI API"
LABEL org.opencontainers.image.description="Rust inference-as-a-service API with OpenAI-compatible endpoints"
LABEL org.opencontainers.image.vendor="CowabungaAI"
LABEL org.opencontainers.image.authors="CowabungaAI Team"
LABEL org.opencontainers.image.source="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.documentation="https://github.com/awdemos/cowabungaai"
LABEL org.opencontainers.image.licenses="BSL-1.1"
LABEL org.opencontainers.image.version="0.14.0"
LABEL maintainer="CowabungaAI Team"

COPY --from=builder /build/target/release/cowabunga-api /usr/local/bin/cowabunga-api
# Ship the lockfile so image SBOM scanners (syft) can attribute crate-level deps.
COPY --from=builder /build/Cargo.lock /usr/local/share/cowabunga/Cargo.lock
COPY --from=builder --chown=65532:65532 /out/data /data

USER 65532:65532

EXPOSE 8080

ENTRYPOINT ["/usr/local/bin/cowabunga-api"]
