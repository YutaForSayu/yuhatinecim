FROM rust:1-slim AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release

FROM debian:stable-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /app/target/release/yhcdn /usr/local/bin/yhcdn
ENV BIND_ADDR=0.0.0.0:3000
EXPOSE 3000
CMD ["yhcdn"]
