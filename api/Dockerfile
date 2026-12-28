# syntax=docker/dockerfile:1
FROM rust:1-bookworm AS build
WORKDIR /app

# Cache dependencies: build a stub first so only source changes rebuild our crate.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs && cargo build --release && rm -rf src

COPY migrations ./migrations
COPY openapi.yaml ./openapi.yaml
COPY src ./src
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home app
COPY --from=build /app/target/release/fin-api /usr/local/bin/fin-api
USER app
ENV BIND_ADDR=0.0.0.0:8080 RUST_LOG=info LOG_FORMAT=json
EXPOSE 8080
HEALTHCHECK --interval=10s --timeout=3s --retries=5 CMD curl -fs http://localhost:8080/health || exit 1
CMD ["fin-api"]
