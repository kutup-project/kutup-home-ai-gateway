# Builds kutup-ai-gateway and its web app from source:
#
#   docker build -t kutup-ai-gateway .
#
# The published image (ghcr.io/kutup-project/kutup-home-ai-gateway,
# made by deploy/release.Dockerfile) has the same layout.
# distroless, unprivileged (65532).
# Configuration (mounted): /etc/kutup-ai-gateway/config.toml.
# Data: /var/lib/kutup-ai-gateway.
# Example: deploy/compose/compose.yaml.
#
# Layers go from what changes least to what changes most: the toolchains, the dependencies (built
# from Cargo.lock and the pnpm lock file alone), then the sources. The dist stage is what
# scripts/build-dist.sh exports for a release, from the same layers.

# The toolchains: the same text in every Kutup Home app's Dockerfile, so a build of one app
# leaves layers the others start from.
FROM rust:1-alpine AS chef
RUN apk add --no-cache musl-dev && cargo install cargo-chef --locked --version 0.1.78
WORKDIR /src

FROM node:22-alpine AS pnpm
RUN npm install -g pnpm@12.28.0
WORKDIR /src/web

# What the server is built from (and only that: a change to the web app does not rebuild it).
# A file the code embeds with include_str! belongs here too.
FROM scratch AS rust-src
COPY Cargo.toml Cargo.lock /src/
COPY src /src/src
COPY migrations /src/migrations
COPY config.example.toml /src/

FROM chef AS plan
COPY --from=rust-src /src ./
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS server
COPY --from=plan /src/recipe.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json
COPY --from=rust-src /src ./
RUN cargo build --release --locked && install -D target/release/kutup-ai-gateway /out/kutup-ai-gateway

# The packages are fetched from the lock file alone, so they stay
# cached until it changes.
FROM pnpm AS web
COPY web/package.json web/pnpm-lock.yaml web/pnpm-workspace.yaml ./
RUN pnpm fetch --store-dir /pnpm-store
COPY web/ ./
RUN pnpm install --offline --frozen-lockfile --store-dir /pnpm-store && pnpm build

# What a release installs (scripts/build-dist.sh exports it): the same server and web app as
# the image.
FROM scratch AS dist
COPY LICENSE README.md THIRD-PARTY-LICENSES.txt config.example.toml deploy/kutup-ai-gateway.service /
COPY --from=web /src/web/dist /web
COPY --from=server /out/kutup-ai-gateway /

FROM alpine:3 AS dirs
RUN install -d -m 700 -o 65532 -g 65532 /out/var/lib/kutup-ai-gateway

FROM gcr.io/distroless/static-debian13:nonroot
COPY --from=dirs --chown=65532:65532 --chmod=700 /out/var/lib/kutup-ai-gateway /var/lib/kutup-ai-gateway
COPY config.example.toml LICENSE THIRD-PARTY-LICENSES.txt /usr/share/doc/kutup-ai-gateway/
COPY --from=web /src/web/dist /usr/local/share/kutup-ai-gateway/web
COPY --from=server /out/kutup-ai-gateway /usr/local/bin/kutup-ai-gateway
USER 65532:65532
VOLUME /var/lib/kutup-ai-gateway
EXPOSE 8095
ENTRYPOINT ["/usr/local/bin/kutup-ai-gateway"]
CMD ["/etc/kutup-ai-gateway/config.toml"]
