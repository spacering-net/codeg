# Three images from one file:
#   docker build .                  -> codeg-server (the last stage, the default)
#   docker build --target relay .   -> codeg-relay, the relay server
#   docker build --target push .    -> codeg-push, the push gateway
# BuildKit (the default builder) builds only the stages the chosen target
# needs, so no image pays for another's.

# Where the relay image takes its binary from: `relay-build` compiles it here;
# the relay release workflow passes `relay-prebuilt` to package the binaries
# it has already built for each architecture instead of compiling under QEMU.
ARG RELAY_BIN_STAGE=relay-build
# The same for the push gateway image (push-release.yml passes
# `push-prebuilt`).
ARG PUSH_BIN_STAGE=push-build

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

# Push gateway stage 1: build only `codeg-push`. It depends on no other
# codeg package, but cargo needs the whole workspace to resolve it.
FROM rust:slim-bookworm AS push-build
WORKDIR /app/src-tauri
COPY src-tauri/ ./
RUN cargo build --release --locked -p codeg-push \
 && mkdir -p /out \
 && cp target/release/codeg-push /out/codeg-push

# Push gateway stage 1, prebuilt variant: `dist/push/<arch>/codeg-push` from
# the build context (see PUSH_BIN_STAGE above).
FROM scratch AS push-prebuilt
ARG TARGETARCH
COPY dist/push/${TARGETARCH}/codeg-push /out/codeg-push

FROM ${PUSH_BIN_STAGE} AS push-bin

# Push gateway stage 2: runtime. TLS is terminated in front of it (the
# node's Caddy); its own outbound HTTPS (APNs, FCM, Google OAuth) carries
# its root certificates in the binary, ca-certificates is only a fallback.
# Runs as its own unprivileged user, never root: the secrets (the APNs key,
# the FCM service account, the handle keys) are mounted read-only and
# readable by UID 10002 only. It keeps no state: no /data, no volume.
FROM debian:bookworm-slim AS push
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --system --gid 10002 codeg-push \
 && useradd --system --uid 10002 --gid codeg-push --home-dir /nonexistent \
      --no-create-home --shell /usr/sbin/nologin codeg-push
COPY --from=push-bin /out/codeg-push /usr/local/bin/codeg-push
USER codeg-push
EXPOSE 8080
# SIGTERM: stop taking requests, finish the ones in flight (at most 10 s).
STOPSIGNAL SIGTERM
# No curl in the image: the binary fetches its own /healthz (on the default
# port below; pass `healthcheck --url ...` when listening elsewhere).
HEALTHCHECK --interval=30s --timeout=10s --start-period=10s --retries=3 \
  CMD ["codeg-push", "healthcheck"]
ENTRYPOINT ["codeg-push"]
# The credentials have no defaults: pass the whole command, e.g.
#   serve --listen 0.0.0.0:8080 --trust-proxy --handle-keys /secrets/handle-keys.json \
#     --apns-key-file /secrets/apns.p8 --apns-key-id ... --apns-team-id ... \
#     --fcm-credentials /secrets/fcm.json
CMD ["serve", "--listen", "0.0.0.0:8080", "--handle-keys", "/secrets/handle-keys.json"]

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

# Stage 3: voice input's speech engine (C++, so cmake and a C++ compiler; the
# script is node). For the CPU only: without the GPU backend it needs no
# Vulkan SDK here. It comes with a library for each generation of processors
# and picks one when it starts, so the image runs on any machine, whatever
# built it.
FROM rust:slim-bookworm AS speech
RUN apt-get update && apt-get install -y --no-install-recommends cmake make g++ nodejs && rm -rf /var/lib/apt/lists/*
WORKDIR /app/src-tauri
COPY src-tauri/ ./
RUN node scripts/build-speech.mjs --no-vulkan --out /out/codeg-speech

# Stage 4: Runtime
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
# The server looks for the speech engine in `codeg-speech/` beside itself.
COPY --from=speech /out/codeg-speech /usr/local/bin/codeg-speech
COPY --from=frontend /app/out /app/web

# What npm installs globally goes into the data volume, so the agents installed
# with it are still there in the next container. npm creates the folder itself,
# as the user the server runs as. The prefix is set in npm's global config, not
# as NPM_CONFIG_PREFIX: nvm refuses to run with that in the environment. A login
# shell (a terminal in Codeg) starts from Debian's own PATH, hence the profile
# script.
RUN mkdir -p /usr/local/etc \
    && echo 'prefix=/data/npm-global' > /usr/local/etc/npmrc \
    && echo 'PATH="/data/npm-global/bin:$PATH"' > /etc/profile.d/npm-global.sh
ENV PATH=/data/npm-global/bin:$PATH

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
# /data is Codeg's own, with the agents installed through npm. The agents keep
# their sign-ins, settings and sessions in the home directory (`~/.claude`,
# `~/.codex`, `~/.pi` …), which has to outlive the container as well.
VOLUME ["/data", "/root"]

# Run under the built-in supervisor (PID 1) so an in-place upgrade can swap
# the binary and have the worker relaunched without stopping the container.
CMD ["codeg-server", "--supervise"]
