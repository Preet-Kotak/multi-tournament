# Multi-stage Dockerfile optimized for Render Free Tier (small ~30MB final image, cached layers).
FROM lukemathwalker/cargo-chef:latest-rust-1-bookworm AS chef
WORKDIR /app

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
ENV CARGO_BUILD_JOBS=1
RUN cargo chef cook --release --recipe-path recipe.json
COPY . .
RUN cargo build --release --bin tourney-bot

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
RUN useradd -r -u 10001 botuser
WORKDIR /app
COPY --from=builder /app/target/release/tourney-bot /usr/local/bin/tourney-bot
USER botuser
EXPOSE 8080
CMD ["tourney-bot"]
