# syntax=docker/dockerfile:1.6

FROM node:24-alpine AS fe-builder

WORKDIR /app

ENV PNPM_HOME=/pnpm
ENV PATH=${PNPM_HOME}:${PATH}
ENV NODE_OPTIONS=--max-old-space-size=4096

RUN corepack enable
RUN pnpm config set store-dir /pnpm/store

COPY pnpm-lock.yaml pnpm-workspace.yaml package.json ./
COPY .npmrc ./
COPY patches/ patches/
COPY packages/local-web/package.json packages/local-web/package.json
COPY packages/ui/package.json packages/ui/package.json
COPY packages/web-core/package.json packages/web-core/package.json

RUN --mount=type=cache,id=pnpm,target=/pnpm/store \
    pnpm install --frozen-lockfile

COPY packages/local-web/ packages/local-web/
COPY packages/public/ packages/public/
COPY packages/ui/ packages/ui/
COPY packages/web-core/ packages/web-core/
COPY shared/ shared/

RUN pnpm -C packages/local-web build

FROM rust:1.94-slim-bookworm AS rust-toolchain

ENV CARGO_REGISTRIES_CRATES_IO_PROTOCOL=sparse
ENV CARGO_NET_GIT_FETCH_WITH_CLI=true
ENV CARGO_TARGET_DIR=/app/target
ENV CARGO_BUILD_JOBS=2

WORKDIR /app

RUN apt-get update \
  && apt-get install -y --no-install-recommends \
    build-essential \
    ca-certificates \
    git \
    libclang-dev \
    libssl-dev \
    pkg-config \
    cmake \
    nasm \
    perl \
  && rm -rf /var/lib/apt/lists/*

COPY rust-toolchain.toml ./
RUN cargo --version >/dev/null

# Keep the compiler independent of LVK and of build-only helpers: the server
# image also uses it for development, but does not need cargo-chef.
FROM rust-toolchain AS chef
ARG CARGO_CHEF_VERSION=0.1.78
RUN cargo install cargo-chef --version "${CARGO_CHEF_VERSION}" --locked

FROM chef AS planner
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS dependencies
COPY --from=planner /app/recipe.json recipe.json
# These artifacts must be regular layer contents, not cache mounts: registry
# cache exports need to carry them to fresh GitHub Actions runners.
# Stable distribution: scoped to compilation, never runtime/Project environment.
RUN CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_STRIP=symbols \
    CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=off CARGO_PROFILE_RELEASE_OPT_LEVEL=3 \
    CARGO_PROFILE_RELEASE_INCREMENTAL=false cargo chef cook --locked --release --recipe-path recipe.json \
    --bin server --bin agent-process-host --bin lvk-auto-merge-mcp --bin lvk-mcp

FROM dependencies AS builder
ARG LVK_BUILD_REVISION=""
ARG LVK_BUILD_KIND=""
ARG LVK_BUILD_RELEASE_TAG=""
ARG LVK_BUILD_DIRTY=""

COPY Cargo.toml Cargo.lock ./
# Restore the real workspace sources and offline SQLx metadata after cooking.
COPY crates/ crates/
COPY assets/ assets/
COPY skills/lvk-orchestration/SKILL.md skills/lvk-orchestration/SKILL.md
COPY --from=fe-builder /app/packages/web-core/src/i18n/locales packages/web-core/src/i18n/locales
COPY --from=fe-builder /app/packages/local-web/dist packages/local-web/dist

RUN CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_STRIP=symbols \
    CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=off CARGO_PROFILE_RELEASE_OPT_LEVEL=3 \
    CARGO_PROFILE_RELEASE_INCREMENTAL=false cargo build --locked --release --bin server --bin agent-process-host --bin lvk-auto-merge-mcp --bin lvk-mcp \
 && cp /app/target/release/server /usr/local/bin/server \
 && cp /app/target/release/agent-process-host /usr/local/bin/agent-process-host \
 && cp /app/target/release/lvk-mcp /usr/local/bin/lvk-mcp \
 && cp /app/target/release/lvk-auto-merge-mcp /usr/local/bin/lvk-auto-merge-mcp

# Never copy the caller's .git/config, hooks, alternates, credentials or
# unpublished objects. A shallow CI checkout and .dockerignore's .git exclusion
# are intentional: fetch the exact public build commit with all its ancestors.
FROM rust-toolchain AS bundled-source
ARG LVK_BUILD_REVISION=""
COPY deploy/server/bundle-source.sh /usr/local/bin/lvk-bundle-source
RUN sh /usr/local/bin/lvk-bundle-source \
    https://github.com/nagisasaka/lucky-vibe-kanban.git \
    "$LVK_BUILD_REVISION" /opt/lvk/source

FROM python:3.11-slim-bookworm AS issue-embedding
ARG TARGETARCH
COPY assets/issue-embedding.json deploy/server/fetch-issue-embedding.py /build/
RUN case "$TARGETARCH" in amd64) embedding_arch=x86_64 ;; arm64) embedding_arch=aarch64 ;; *) exit 1 ;; esac \
 && python3 /build/fetch-issue-embedding.py --pins /build/issue-embedding.json \
    --platform "linux-$embedding_arch" --output /opt/issue-embedding

FROM node:22-bookworm-slim AS runtime-base
COPY --from=issue-embedding /opt/issue-embedding /opt/lvk/issue-embedding
ENV LVK_EMBEDDING_ASSETS_DIR=/opt/lvk/issue-embedding
# Pin glibc malloc thresholds to prevent dynamic threshold ratcheting (LOCAL-636).
ENV GLIBC_TUNABLES=glibc.malloc.mmap_threshold=262144:glibc.malloc.trim_threshold=4194304

# The adapter and image read the same version pin. Installation of the Codex
# host integration happens at runtime, against the actual user's mounted home.
COPY assets/openwiki-version assets/openwiki-probe.mjs /usr/local/share/lvk/
ENV OPENWIKI_TELEMETRY_DISABLED=1
RUN node -e 'const [major,minor]=process.versions.node.split(".").map(Number);if(major<22||(major===22&&minor<22))throw new Error("OpenWiki requires Node.js >=22.22.0")' \
 && npm install --global --omit=dev "openwiki@$(tr -d '\n' </usr/local/share/lvk/openwiki-version)" \
 && node /usr/local/share/lvk/openwiki-probe.mjs openwiki "$(tr -d '\n' </usr/local/share/lvk/openwiki-version)"

RUN apt-get update \
  && apt-get install -y --no-install-recommends \
    ca-certificates \
    git \
    openssh-client \
    tini \
    wget \
  && rm -rf /var/lib/apt/lists/* \
  && groupadd --gid 10001 appuser \
  && useradd --create-home --uid 10001 --gid 10001 --shell /bin/bash appuser

# Owned by the actual server/agent UID, independent of mounted HOME settings.
# Outside all persistent volumes, so image updates replace the reference repo.
COPY --from=bundled-source --chown=10001:10001 /opt/lvk/source /opt/lvk/source
ENV LVK_SOURCE_PATH=/opt/lvk/source

WORKDIR /repos

# Seed ownership for Docker's first mount of an empty named instance volume.
ENV LVK_INSTANCE_DIR=/lvk
RUN install -d -m 0700 -o appuser -g appuser /lvk /lvk/data \
  && install -d -o appuser -g appuser /repos

USER appuser

ENV HOST=0.0.0.0
ENV PORT=3000

EXPOSE 3000

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD ["/bin/sh", "-c", "wget --spider -q http://127.0.0.1:${PORT:-3000}/health"]

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/server"]

# Retain the small local target without making server tools depend on the app.
FROM runtime-base AS runtime
COPY --from=builder /usr/local/bin/server /usr/local/bin/server
COPY --from=builder /usr/local/bin/agent-process-host /usr/local/bin/agent-process-host
COPY --from=builder /usr/local/bin/lvk-mcp /usr/local/bin/lvk-mcp
COPY --from=builder /usr/local/bin/lvk-auto-merge-mcp /usr/local/bin/lvk-auto-merge-mcp

# Server distribution: prebuilt LVK plus a reusable development toolchain.
# The default final image is this target; --target runtime retains the small,
# unauthenticated local image and must not be published directly to the Internet.
FROM runtime-base AS server-tools
USER root
ARG CODEX_VERSION=0.177.3
ARG CARGO_WATCH_VERSION=8.5.3
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
    nginx apache2-utils openssl curl bash git git-lfs gh ripgrep less nano \
    build-essential libclang-dev libssl-dev pkg-config cmake ninja-build nasm \
    python3 python3-venv unzip zip ffmpeg \
 && rm -rf /var/lib/apt/lists/* \
 && npm install --global --omit=dev "@openai/codex@${CODEX_VERSION}" pnpm@10.13.1 \
 && codex --version

# Pin the native Claude Code binary outside HOME so mounted user homes cannot
# hide it. Verify the official release checksum before executing it.
ARG CLAUDE_CODE_VERSION=2.1.308
ARG CLAUDE_CODE_SHA256=356733f185fa988e6bf3aa9a555269fdd167982a2e2a80d3c8a78037bb92ad58
RUN test "$(dpkg --print-architecture)" = amd64 \
 && curl --fail --silent --show-error --location --retry 3 \
    "https://downloads.claude.ai/claude-code-releases/${CLAUDE_CODE_VERSION}/linux-x64/claude" \
    --output /usr/local/bin/claude \
 && echo "${CLAUDE_CODE_SHA256}  /usr/local/bin/claude" | sha256sum --check --strict \
 && chmod 755 /usr/local/bin/claude \
 && claude --version

# The toolchain stage already resolved the repository's pinned Rust toolchain.
# Keep toolchains in the image, but registry/git/build caches in mounted storage.
COPY --from=rust-toolchain /usr/local/rustup /opt/rustup
# Login shells may reset PATH: keep rustup proxies on the standard system PATH.
COPY --from=rust-toolchain /usr/local/cargo/bin /usr/local/bin
COPY rust-toolchain.toml /usr/local/share/lvk/rust-toolchain.toml
ENV RUSTUP_HOME=/opt/rustup
ENV PATH=/home/appuser/.cargo/bin:${PATH}
RUN rustup default "$(sed -n 's/^channel = "\(.*\)"/\1/p' /usr/local/share/lvk/rust-toolchain.toml)" \
 && rustup component add clippy rustfmt \
 && CARGO_BUILD_JOBS=2 cargo install cargo-watch --version "${CARGO_WATCH_VERSION}" --locked --root /opt/cargo-tools \
 && cp /opt/cargo-tools/bin/cargo-watch /usr/local/bin/cargo-watch \
 && rm -rf /root/.cargo/registry /root/.cargo/git /opt/cargo-tools \
 && chown -R appuser:appuser /opt/rustup \
 && chmod 1777 /var/tmp

# Local compiler caching for LVK development; each repository configures usage.
# Leave cloud/distributed backends and global Cargo wrapper settings disabled.
ARG SCCACHE_VERSION=0.18.0
RUN CARGO_BUILD_JOBS=2 cargo install sccache --version "${SCCACHE_VERSION}" --locked --no-default-features --root /opt/sccache-tools \
 && cp /opt/sccache-tools/bin/sccache /usr/local/bin/sccache \
 && sccache --version \
 && rm -rf /root/.cargo/registry /root/.cargo/git /opt/sccache-tools

# Browser binaries live outside the mounted home. Project tests use the same
# pinned Playwright version; other projects may install into their own cache.
FROM server-tools AS server-browser
COPY deploy/browser/package.json deploy/browser/package-lock.json /opt/lvk-browser/
ENV PLAYWRIGHT_BROWSERS_PATH=/opt/lvk-browsers
RUN cd /opt/lvk-browser && npm ci --omit=dev \
 && node node_modules/playwright/cli.js install --with-deps chromium \
 && rm -rf /var/lib/apt/lists/* /root/.npm \
 && chmod -R a+rX /opt/lvk-browsers
COPY deploy/browser/smoke.mjs /opt/lvk-browser/smoke.mjs

FROM server-browser AS server
LABEL io.lvk.maintenance-queue-barrier="1"
LABEL io.lvk.maintenance-http-barrier="1"
COPY --from=builder /usr/local/bin/server /usr/local/bin/server
COPY --from=builder /usr/local/bin/agent-process-host /usr/local/bin/agent-process-host
COPY --from=builder /usr/local/bin/lvk-mcp /usr/local/bin/lvk-mcp
COPY --from=builder /usr/local/bin/lvk-auto-merge-mcp /usr/local/bin/lvk-auto-merge-mcp
COPY deploy/server/server.mjs deploy/server/healthcheck.mjs deploy/server/nginx.conf.template /opt/lvk-server/
USER appuser
ENV HOME=/home/appuser
ENV CARGO_HOME=/home/appuser/.cargo
ENV HOST=127.0.0.1
# Do not force every project/dev script to use the control plane's PORT.
ENV PORT=""
ENV BACKEND_PORT=3000
EXPOSE 8443
HEALTHCHECK --interval=30s --timeout=10s --start-period=30s --retries=3 \
  CMD ["node", "/opt/lvk-server/healthcheck.mjs"]
ENTRYPOINT ["/usr/bin/tini", "--", "node", "/opt/lvk-server/server.mjs"]
