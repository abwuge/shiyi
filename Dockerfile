FROM rust:1.94-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked --bin shiyid

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /var/lib/shiyi && chown 10001:10001 /var/lib/shiyi
ENV SHIYI_LISTEN=0.0.0.0:7420
ENV SHIYI_DATA_DIR=/var/lib/shiyi
ENV SHIYI_TRUST_PROXY=true
COPY --from=build /src/target/release/shiyid /usr/local/bin/shiyid
USER 10001:10001
EXPOSE 7420
ENTRYPOINT ["/usr/local/bin/shiyid"]
CMD ["serve"]
