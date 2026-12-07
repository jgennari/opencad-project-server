FROM rust:1-bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY web ./web
RUN cargo build --release --locked --bin opencad-project-server

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates git \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 project-server \
    && useradd --uid 10001 --gid 10001 --no-create-home --home-dir /app project-server \
    && mkdir -p /app /data \
    && chown 10001:10001 /data
WORKDIR /app
COPY --from=build /build/target/release/opencad-project-server /usr/local/bin/opencad-project-server
ENV PROJECT_SERVER_BIND=0.0.0.0:8080 \
    PROJECT_SERVER_DATA_DIR=/data
EXPOSE 8080
VOLUME ["/data"]
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/opencad-project-server"]
