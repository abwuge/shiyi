FROM rust:1.94-bookworm AS build
WORKDIR /src

# Pre-compile third-party dependencies in a layer keyed only on Cargo manifests and lockfile.
COPY Cargo.toml Cargo.lock ./
COPY crates/shiyi-proto/Cargo.toml crates/shiyi-proto/Cargo.toml
COPY crates/shiyi-engine/Cargo.toml crates/shiyi-engine/Cargo.toml
COPY crates/shiyi/Cargo.toml crates/shiyi/Cargo.toml
COPY crates/shiyid/Cargo.toml crates/shiyid/Cargo.toml
RUN mkdir -p crates/shiyi-proto/src crates/shiyi-engine/src crates/shiyi/src crates/shiyid/src \
    && touch crates/shiyi-proto/src/lib.rs crates/shiyi-engine/src/lib.rs crates/shiyi/src/lib.rs \
    && printf 'fn main() {}\n' | tee crates/shiyi/src/main.rs crates/shiyid/src/main.rs >/dev/null \
    && cargo build --release --locked --bin shiyid \
    && rm -rf target/release/shiyid* target/release/deps/libshiyi* target/release/deps/shiyi* target/release/.fingerprint/shiyi*

ARG SHIYI_VERSION=""
ENV SHIYI_VERSION=${SHIYI_VERSION}
COPY scripts/install.sh scripts/install.sh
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
