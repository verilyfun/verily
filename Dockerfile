# syntax=docker/dockerfile:1
#
# Build from the repository root:
#   docker build --platform linux/amd64 -t verily-kit .
#
# MediaPipe's Linux native runtime is published for x86_64, so production images
# target linux/amd64. The build stage runs `leptoskit build --release --platform web`
# to produce both the `verily-kit` server binary and the optimized browser Wasm
# bundle (`dist/index.html`, `dist/pkg/`, `dist/assets/`), plus the static
# landing page (`dist/site/`).

# The LeptosKit CLI comes from its release archive, checked against the
# published SHA-256. Change both lines with the `leptoskit` version in
# Cargo.toml.
ARG LEPTOSKIT_VERSION=0.5.2
ARG LEPTOSKIT_SHA256=2596a88f88cd434d5bed6408b0700a2a5ead84c65d40504611248bdc3a8e2cc1
ARG BINARYEN_VERSION=132
ARG ESBUILD_VERSION=0.27.2
ARG ESBUILD_SHA256=4ac0a36a8573ef6b612263661e7c77343a38789485344e1875cf33a498292310

FROM --platform=linux/amd64 rust:1-trixie AS tools
ARG LEPTOSKIT_VERSION
ARG LEPTOSKIT_SHA256
ARG BINARYEN_VERSION
ARG ESBUILD_VERSION
ARG ESBUILD_SHA256

RUN apt-get update \
    && apt-get install --yes --no-install-recommends curl pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*

# Install the LeptosKit CLI, binaryen (`wasm-opt`) and the `esbuild` that
# LeptosKit's release web bundler expects.
RUN curl --fail --silent --show-error --location --retry 5 --retry-all-errors \
      --output /tmp/leptoskit.tar.gz \
      "https://github.com/leptoskit/leptoskit/releases/download/v${LEPTOSKIT_VERSION}/leptoskit-x86_64-unknown-linux-musl-v${LEPTOSKIT_VERSION}.tar.gz" \
    && echo "${LEPTOSKIT_SHA256}  /tmp/leptoskit.tar.gz" | sha256sum --check --strict \
    && tar -xzf /tmp/leptoskit.tar.gz -C /usr/local/bin leptoskit \
    && rm /tmp/leptoskit.tar.gz \
    && leptoskit --version \
    && curl --fail --silent --show-error --location --retry 5 --retry-all-errors \
      --output /tmp/binaryen.tar.gz \
      "https://github.com/WebAssembly/binaryen/releases/download/version_${BINARYEN_VERSION}/binaryen-version_${BINARYEN_VERSION}-x86_64-linux.tar.gz" \
    && tar -xzf /tmp/binaryen.tar.gz -C /opt \
    && rm /tmp/binaryen.tar.gz \
    && ln -s "/opt/binaryen-version_${BINARYEN_VERSION}/bin/wasm-opt" /usr/local/bin/wasm-opt \
    && curl --fail --silent --show-error --location --retry 5 --retry-all-errors \
      --output /tmp/esbuild.tgz \
      "https://registry.npmjs.org/@esbuild/linux-x64/-/linux-x64-${ESBUILD_VERSION}.tgz" \
    && echo "${ESBUILD_SHA256}  /tmp/esbuild.tgz" | sha256sum --check --strict \
    && tar -xzf /tmp/esbuild.tgz -C /opt \
    && mv /opt/package "/opt/esbuild-${ESBUILD_VERSION}" \
    && rm /tmp/esbuild.tgz \
    && ln -s "/opt/esbuild-${ESBUILD_VERSION}/bin/esbuild" /usr/local/bin/esbuild

WORKDIR /workspace
COPY rust-toolchain.toml ./rust-toolchain.toml
RUN rustup target add wasm32-unknown-unknown

FROM tools AS build
COPY . .

# The cache mounts keep downloaded crates and compiled dependencies between
# builds. The binary is copied out, since the target directory is a cache.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/workspace/target \
    --mount=type=cache,target=/workspace/.leptoskit \
    leptoskit build --release --platform web \
    && cp target/release/verily-kit /usr/local/bin/verily-kit \
    && cargo run --release --package verily_site --locked -- /workspace/dist/site

# The library that replays on-device checks, checked against its SHA-256.
FROM --platform=linux/amd64 debian:trixie-slim AS mediapipe

RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates curl unzip \
    && rm -rf /var/lib/apt/lists/*
COPY tool/install_mediapipe.sh /usr/local/bin/install_mediapipe.sh
RUN install_mediapipe.sh /opt/mediapipe

FROM --platform=linux/amd64 debian:trixie-slim AS runtime-deps

RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates curl ffmpeg libstdc++6 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 app \
    && useradd --system --uid 10001 --gid app --no-create-home app

FROM runtime-deps AS runtime
WORKDIR /app

COPY --from=build /usr/local/bin/verily-kit /app/bin/verily-kit
COPY --from=build /workspace/leptoskit.toml /app/leptoskit.toml
COPY --from=build /workspace/monosecret.toml /app/monosecret.toml
COPY --from=build /workspace/dist /app/dist

# The build fails here when the image lacks something the library links to.
COPY --from=mediapipe /opt/mediapipe /opt/mediapipe
RUN linked="$(ldd /opt/mediapipe/libmediapipe.so)" \
    && ! echo "$linked" | grep "not found"
ENV MEDIAPIPE_LIBRARY_PATH=/opt/mediapipe/libmediapipe.so

# Pre-bake and SHA-256 verify the pinned MediaPipe local-check models so the
# server never downloads model weights at runtime. It looks each one up as
# `<sha256>.model`.
RUN mkdir -p /app/local-check-models \
    && cd /app/local-check-models \
    && curl --fail --silent --show-error --location --retry 5 --retry-all-errors \
       --output 97952348cf6a6a4915c2ea1496b4b37ebabc50cbbf80571435643c455f2b0482.model \
       https://storage.googleapis.com/mediapipe-models/gesture_recognizer/gesture_recognizer/float16/1/gesture_recognizer.task \
    && curl --fail --silent --show-error --location --retry 5 --retry-all-errors \
       --output 0720bf247bd76e6594ea28fa9c6f7c5242be774818997dbbeffc4da460c723bb.model \
       https://storage.googleapis.com/mediapipe-models/object_detector/efficientdet_lite0/int8/1/efficientdet_lite0.tflite \
    && curl --fail --silent --show-error --location --retry 5 --retry-all-errors \
       --output 4d8b4a53282dc83ef04e3e7dbc4fbc98082e34e44ed798e16c3a0cdd4c584faf.model \
       https://storage.googleapis.com/mediapipe-models/audio_classifier/yamnet/float32/1/yamnet.tflite \
    && for file in *.model; do \
         echo "${file%.model}  $file" | sha256sum --check --strict || exit 1; \
       done

ENV VERILY_BIND_ADDRESS=0.0.0.0 \
    VERILY_PORT=8184 \
    LEPTOS_ENV=PROD \
    LEPTOS_OUTPUT_NAME=verily_app \
    LEPTOS_SITE_ROOT=/app/dist \
    LEPTOS_SITE_PKG_DIR=pkg \
    VERILY_LOCAL_CHECK_MODEL_CACHE=/app/local-check-models \
    VERILY_EVIDENCE_STORAGE_MODE=b2

# By number: a cluster that refuses root can't tell what a named user is.
USER 10001:10001
EXPOSE 8184

HEALTHCHECK --interval=15s --timeout=5s --start-period=20s --retries=4 \
    CMD ["curl", "--fail", "--silent", "--output", "/dev/null", "http://127.0.0.1:8184/healthz"]

ENTRYPOINT ["/app/bin/verily-kit"]
