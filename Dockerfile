# syntax=docker/dockerfile:1.7
# Vexil: one image, one static-ish binary (runtime + admin API + embedded Leptos UI).
# Build:  docker build -t vexil:dev .
# Run:    docker run --rm -p 8080:8080 -p 8081:8081 -p 9090:9090 -e VEXIL_DATABASE_URL=... vexil:dev serve

ARG RUST_VERSION=1
ARG TRUNK_VERSION=0.21.14

# ---- chef: toolchain + cargo-chef + trunk ------------------------------------
FROM lukemathwalker/cargo-chef:latest-rust-${RUST_VERSION}-bookworm AS chef
ARG TRUNK_VERSION
ARG TARGETARCH
WORKDIR /src
# rust-toolchain.toml pins the channel and the wasm32 target; install them once here.
COPY rust-toolchain.toml ./
RUN rustup show active-toolchain || rustup toolchain install \
 && rustup target add wasm32-unknown-unknown
RUN set -eux; \
    case "${TARGETARCH:-amd64}" in \
      amd64) T=x86_64-unknown-linux-gnu ;; \
      arm64) T=aarch64-unknown-linux-gnu ;; \
      *) echo "unsupported arch ${TARGETARCH}"; exit 1 ;; \
    esac; \
    curl -fsSL "https://github.com/trunk-rs/trunk/releases/download/v${TRUNK_VERSION}/trunk-${T}.tar.gz" \
      | tar -xz -C /usr/local/bin trunk; \
    trunk --version

# ---- planner: dependency recipe -------------------------------------------------
FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

# ---- deps: cache compiled dependencies (native server + wasm UI) ---------------
FROM chef AS deps
COPY --from=planner /src/recipe.json recipe.json
RUN cargo chef cook --release --locked -p vexil --recipe-path recipe.json
RUN cargo chef cook --release --locked -p vexil-ui --target wasm32-unknown-unknown --recipe-path recipe.json

# ---- ui: Leptos CSR bundle ------------------------------------------------------
FROM deps AS ui
COPY . .
RUN cd crates/vexil-ui && trunk build --release --dist dist

# ---- build: the binary, with the UI embedded by rust-embed ---------------------
FROM deps AS build
COPY . .
COPY --from=ui /src/crates/vexil-ui/dist /src/crates/vexil-ui/dist
RUN cargo build --release --locked -p vexil \
 && install -D -m 0755 target/release/vexil /out/vexil \
 && mkdir -p /out/snapshot

# ---- runtime image ---------------------------------------------------------------
FROM gcr.io/distroless/cc-debian12:nonroot
LABEL org.opencontainers.image.title="vexil" \
      org.opencontainers.image.description="Self-hosted feature flags, Flagsmith SDK compatible" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.source="https://github.com/scarecrowgit/vexil"
COPY --from=build /out/vexil /vexil
COPY --from=build --chown=65532:65532 /out/snapshot /var/lib/vexil/snapshot
USER 65532:65532
EXPOSE 8080 8081 9090
ENV VEXIL_LOG_FORMAT=json
ENTRYPOINT ["/vexil"]
CMD ["serve"]
