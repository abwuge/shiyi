FROM rust:1.94-bookworm AS build
WORKDIR /src

# Pre-compile third-party dependencies in a layer keyed only on Cargo manifests and lockfile.
COPY Cargo.toml Cargo.lock ./
COPY crates/shiyi-core/Cargo.toml crates/shiyi-core/Cargo.toml
COPY crates/shiyi-audit/Cargo.toml crates/shiyi-audit/Cargo.toml
COPY crates/shiyi-client/Cargo.toml crates/shiyi-client/Cargo.toml
COPY crates/shiyi-oauth/Cargo.toml crates/shiyi-oauth/Cargo.toml
COPY crates/shiyi-telemetry/Cargo.toml crates/shiyi-telemetry/Cargo.toml
COPY crates/shiyi-embed/Cargo.toml crates/shiyi-embed/Cargo.toml
COPY crates/shiyi-mcp/Cargo.toml crates/shiyi-mcp/Cargo.toml
COPY crates/shiyid/Cargo.toml crates/shiyid/Cargo.toml
COPY crates/shiyi-hook-gw/Cargo.toml crates/shiyi-hook-gw/Cargo.toml
COPY crates/shiyi-cli/Cargo.toml crates/shiyi-cli/Cargo.toml
RUN mkdir -p crates/shiyi-core/src crates/shiyi-audit/src crates/shiyi-client/src crates/shiyi-oauth/src crates/shiyi-telemetry/src crates/shiyi-embed/src crates/shiyi-mcp/src crates/shiyid/src crates/shiyi-hook-gw/src crates/shiyi-cli/src \
    && touch crates/shiyi-core/src/lib.rs crates/shiyi-audit/src/lib.rs crates/shiyi-client/src/lib.rs crates/shiyi-oauth/src/lib.rs crates/shiyi-telemetry/src/lib.rs crates/shiyi-embed/src/lib.rs crates/shiyi-mcp/src/lib.rs \
    && printf 'fn main() {}\n' | tee crates/shiyid/src/main.rs crates/shiyi-hook-gw/src/main.rs crates/shiyi-cli/src/main.rs >/dev/null \
    && cargo build --release --locked --bin shiyid \
    && rm -rf target/release/shiyid* target/release/deps/libshiyi* target/release/deps/shiyi* target/release/.fingerprint/shiyi*

ARG SHIYI_VERSION=""
ENV SHIYI_VERSION=${SHIYI_VERSION}
COPY crates ./crates
RUN cargo build --release --locked --offline --bin shiyid \
    && cp target/release/shiyid /usr/local/bin/shiyid

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /var/lib/shiyi && chown 10001:10001 /var/lib/shiyi
ENV SHIYI_LISTEN=0.0.0.0:7420
ENV SHIYI_DATA_DIR=/var/lib/shiyi
ENV SHIYI_TRUST_PROXY=true
COPY --from=build /usr/local/bin/shiyid /usr/local/bin/shiyid
USER 10001:10001
EXPOSE 7420
ENTRYPOINT ["/usr/local/bin/shiyid"]
CMD ["serve"]
