FROM rust:1.98-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY .cargo .cargo
COPY packages packages
COPY services services
ARG FEATURES=""
RUN cargo build --release --locked --bin solana-rpc-router --features "$FEATURES"

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /src/target/release/solana-rpc-router /usr/local/bin/solana-rpc-router
ENV CONFIG_PATH=/etc/solana-rpc-router/config.yaml
ENTRYPOINT ["/usr/local/bin/solana-rpc-router"]
