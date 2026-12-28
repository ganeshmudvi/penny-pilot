# syntax=docker/dockerfile:1
# Alpine builds a program that needs no system libraries, so the image is little more than the program.
FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev gcc g++ make cmake perl linux-headers
WORKDIR /app

# Cache dependencies: build a stub first so only source changes rebuild our crate.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs && cargo build --release --locked && rm -rf src

COPY migrations ./migrations
COPY openapi.yaml ./openapi.yaml
COPY src ./src
RUN touch src/main.rs && cargo build --release --locked

FROM alpine:3.22
RUN adduser -S -D -H -u 10001 app
COPY --from=build /app/target/release/fin-api /usr/local/bin/fin-api
USER app
ENV BIND_ADDR=0.0.0.0:8080 RUST_LOG=info LOG_FORMAT=json
EXPOSE 8080
HEALTHCHECK --interval=10s --timeout=3s --retries=5 CMD wget -qO /dev/null http://127.0.0.1:8080/health || exit 1
CMD ["fin-api"]
