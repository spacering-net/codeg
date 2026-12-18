# Two images from one file:
#   docker build .                  -> codeg-server (the last stage, the default)
#   docker build --target relay .   -> codeg-relay, the relay server
# BuildKit (the default builder) builds only the stages the chosen target
# needs, so neither image pays for the other's.

# Where the relay image takes its binary from: `relay-build` compiles it here;
# the relay release workflow passes `relay-prebuilt` to package the binaries
# it has already built for each architecture instead of compiling under QEMU.
ARG RELAY_BIN_STAGE=relay-build

# Relay stage 1: build only `codeg-relay`. It depends on no other codeg
# package (its Shell is committed under apps/codeg-relay/shell/, so no node
# is needed), but cargo needs the whole workspace to resolve it.
FROM rust:slim-bookworm AS relay-build
WORKDIR /app/src-tauri
COPY src-tauri/ ./
RUN cargo build --release --locked -p codeg-relay \
 && mkdir -p /out \
 && cp target/release/codeg-relay /out/codeg-relay

# Relay stage 1, prebuilt variant: `dist/relay/<arch>/codeg-relay` from the
# build context (see RELAY_BIN_STAGE above).
FROM scratch AS relay-prebuilt
ARG TARGETARCH
COPY dist/relay/${TARGETARCH}/codeg-relay /out/codeg-relay

FROM ${RELAY_BIN_STAGE} AS relay-bin

# Relay stage 2: runtime. TLS is terminated in front of it (Caddy in
# docker-compose.relay.yml); its own outbound HTTPS (the SpaceRing JWKS)
# carries its root certificates in the binary, ca-certificates is only a
# fallback. Runs as an unprivileged user; /data holds relay.json (the hashed
# access key), so it must persist.
FROM debian:bookworm-slim AS relay
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --system --gid 10001 codeg-relay \
 && useradd --system --uid 10001 --gid codeg-relay --home-dir /data \
      --no-create-home --shell /usr/sbin/nologin codeg-relay \
 && mkdir -p /data \
 && chown codeg-relay:codeg-relay /data \
 && chmod 700 /data
COPY --from=relay-bin /out/codeg-relay /usr/local/bin/codeg-relay
USER codeg-relay
VOLUME /data
EXPOSE 8080
# SIGTERM starts the drain (Hosts are told to move, spliced devices keep
# their tunnels for 30 s); give the container at least that long to stop
# (`docker stop -t 40`, compose `stop_grace_period`).
STOPSIGNAL SIGTERM
# No curl in the image: the binary fetches its own /healthz (on the default
# port below; pass `healthcheck --url ...` when listening elsewhere).
HEALTHCHECK --interval=30s --timeout=10s --start-period=10s --retries=3 \
  CMD ["codeg-relay", "healthcheck"]
ENTRYPOINT ["codeg-relay"]
# `--public-url` has no default: pass the whole command, e.g.
#   serve --listen 0.0.0.0:8080 --data-dir /data --public-url https://relay.example.com
CMD ["serve", "--listen", "0.0.0.0:8080", "--data-dir", "/data"]

# Stage 1: Build Next.js static export
FROM node:24-alpine AS frontend
RUN corepack enable
WORKDIR /app
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
# patchedDependencies in pnpm-workspace.yaml are applied during install.
COPY patches/ ./patches/
RUN pnpm install --frozen-lockfile
COPY src/ ./src/
COPY public/ ./public/
COPY next.config.ts tsconfig.json tsconfig.build.json postcss.config.mjs components.json ./
RUN pnpm build

# Stage 2: Build Rust server binary + codeg-mcp companion + codeg-cli
FROM rust:slim-bookworm AS backend
RUN apt-get update && apt-get install -y pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*
WORKDIR /app/src-tauri
# The whole Cargo workspace: the server's package and the crates it is split
# into (`crates/`, `apps/`, `build_support/`).
COPY src-tauri/ ./
# codeg-mcp is the stdio MCP companion the runtime injects per session
# (see apps/codeg-mcp/src/companion.rs). It must ship next to codeg-server so
# `locate_codeg_mcp_binary()` finds it via the exe-sibling lookup. It and
# codeg-cli are workspace packages of their own, built in one invocation.
RUN cargo build --release --no-default-features --features server-bin --bin codeg-server \
 && cargo build --release -p codeg-mcp -p codeg-cli

# Stage 3: Runtime
FROM node:24-bookworm-slim
RUN apt-get update && apt-get install -y \
    libsqlite3-0 \
    git \
    openssh-client \
    ca-certificates \
    curl \
    python3 \
    python3-pip \
    libicu72 \
    && rm -rf /var/lib/apt/lists/*
# libicu72: OfficeCLI ships as a self-contained binary with an embedded .NET
# runtime, which requires the system ICU library at startup. node:*-bookworm-slim
# bundles Node's own ICU statically and so does NOT install system libicu — without
# this, every `officecli` invocation aborts with "Couldn't find a valid ICU package
# installed on the system", breaking both skill sync and office file preview in the
# server/Docker mode. The version (72) is pinned to Debian bookworm; bump it to match
# if the base image moves to a newer Debian release (e.g. trixie ships libicu76).

COPY --from=backend /app/src-tauri/target/release/codeg-server /usr/local/bin/codeg-server
COPY --from=backend /app/src-tauri/target/release/codeg-mcp /usr/local/bin/codeg-mcp
# codeg-cli: `docker exec <container> codeg-cli run …` finds this server through
# its discovery file under CODEG_DATA_DIR (/data/cli).
COPY --from=backend /app/src-tauri/target/release/codeg-cli /usr/local/bin/codeg-cli
COPY --from=frontend /app/out /app/web

ENV CODEG_STATIC_DIR=/app/web
ENV CODEG_DATA_DIR=/data
ENV CODEG_PORT=3080
ENV CODEG_HOST=0.0.0.0
ENV SHELL=/bin/bash
# In-place self-update markers: tells the running server it is a container
# (for the post-upgrade "also pull the image" hint) and how long the
# supervisor waits before relaunching the worker after an upgrade.
ENV CODEG_RUNTIME=docker
ENV CODEG_RESTART_DELAY_MS=2000

EXPOSE 3080
# Port bridge for dev servers (CODEG_BRIDGE_PORTS; default CODEG_PORT+1..+10).
# Not needed when CODEG_BRIDGE_HOST_PATTERN names the dev servers by hostname
# instead: those answer on 3080, and no range has to be guessed in advance.
EXPOSE 3081-3090
VOLUME /data

# Run under the built-in supervisor (PID 1) so an in-place upgrade can swap
# the binary and have the worker relaunched without stopping the container.
CMD ["codeg-server", "--supervise"]
