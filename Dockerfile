# syntax=docker/dockerfile:1
# 사용: docker build --target gateway|telemetry|operator|admin -t nopsy-<target> .
FROM node:22-bookworm-slim AS frontend-build
WORKDIR /frontend
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci
COPY frontend/ ./
RUN npm run build

FROM rust:1.94-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release -p nopsy-gateway -p nopsy-telemetry -p nopsy-operator -p nopsy-admin \
 && mkdir /out \
 && cp target/release/nopsy-gateway target/release/nopsy-telemetry target/release/nopsy-operator target/release/nopsy-admin /out/

FROM debian:bookworm-slim AS runtime-base
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 nopsy
LABEL org.opencontainers.image.logo="https://raw.githubusercontent.com/yoosungung/aura/main/services/admin-ui/public/aura-logo.jpg" \
      dev.orbstack.icon="https://raw.githubusercontent.com/yoosungung/aura/main/services/admin-ui/public/aura-logo.jpg"

FROM runtime-base AS gateway
COPY --from=build /out/nopsy-gateway /usr/local/bin/nopsy-gateway
USER 10001
EXPOSE 8080 9090
ENTRYPOINT ["/usr/local/bin/nopsy-gateway"]
CMD ["--config", "/etc/nopsy/config/gateway.yaml"]

# 텔레메트리는 Kubelet 소켓(hostPath)을 읽으므로 root로 실행한다(DaemonSet에서 읽기 전용 마운트).
FROM runtime-base AS telemetry
COPY --from=build /out/nopsy-telemetry /usr/local/bin/nopsy-telemetry
EXPOSE 9400
ENTRYPOINT ["/usr/local/bin/nopsy-telemetry"]
CMD ["--config", "/etc/nopsy/telemetry.yaml"]

FROM runtime-base AS operator
COPY --from=build /out/nopsy-operator /usr/local/bin/nopsy-operator
USER 10001
ENTRYPOINT ["/usr/local/bin/nopsy-operator"]
CMD ["run"]

FROM runtime-base AS admin
COPY --from=build /out/nopsy-admin /usr/local/bin/nopsy-admin
COPY --from=frontend-build /frontend/dist /usr/share/nopsy/console
USER 10001
EXPOSE 8081
ENTRYPOINT ["/usr/local/bin/nopsy-admin"]
CMD ["run", "--config", "/etc/nopsy/config/admin.yaml"]
