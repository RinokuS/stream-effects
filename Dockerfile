FROM rust:1.89-slim-trixie AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src/ src/
RUN cargo build --locked --release

FROM debian:trixie-slim
WORKDIR /app
RUN install -d -o 10001 -g 10001 /app/.local
COPY --from=build /build/target/release/stream-effects /usr/local/bin/
COPY LICENSE ./
USER 10001:10001
ENTRYPOINT ["stream-effects"]
CMD ["demo"]
