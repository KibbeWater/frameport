FROM rust:1-bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY protocol ./protocol
COPY src ./src
RUN cargo test --locked --workspace && cargo build --locked --release --bin frameport-coordinator

FROM debian:bookworm-slim
COPY --from=build /build/target/release/frameport-coordinator /usr/local/bin/
USER 65532:65532
ENTRYPOINT ["frameport-coordinator"]
