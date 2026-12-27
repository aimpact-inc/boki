# Multi-stage self-hosted build for boki-relay.
# Built standalone from crates/boki-relay so no private workspace git credentials are required.
FROM rust:1.88-slim-bookworm AS builder

WORKDIR /src
COPY crates/boki-relay/Cargo.toml ./Cargo.toml
COPY crates/boki-relay/src ./src

# The only byok crate is byok-relay-wire, from a public repository. It cannot decrypt anything.
RUN printf '\n[workspace]\nresolver = "3"\n' >> Cargo.toml \
    && cargo build --release --bin boki-relay \
    && strip target/release/boki-relay

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 65532 --no-create-home --shell /usr/sbin/nologin boki

COPY --from=builder /src/target/release/boki-relay /usr/local/bin/boki-relay

USER 65532:65532
ENV BOKI_RELAY_BIND=0.0.0.0:8787
EXPOSE 8787

ENTRYPOINT ["/usr/local/bin/boki-relay"]
