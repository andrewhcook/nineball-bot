FROM rust:1-bookworm AS builder
WORKDIR /app
ENV CARGO_BUILD_JOBS=2

COPY Cargo.toml Cargo.lock* ./
RUN mkdir src && echo "fn main() {}" > src/main.rs
RUN cargo build --release && rm -rf src

COPY src ./src
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/nineball-bot /usr/local/bin/nineball-bot

ENV PORT=10000
EXPOSE 10000
CMD ["nineball-bot"]