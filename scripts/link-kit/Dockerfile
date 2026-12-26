FROM rust:1.98-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e

RUN sed -i 's|http://deb.debian.org|https://deb.debian.org|g' /etc/apt/sources.list.d/debian.sources \
    && apt-get update \
    && apt-get install -y --no-install-recommends cmake libclang-dev ninja-build zlib1g-dev \
    && rm -rf /var/lib/apt/lists/*
ARG RUST_TOOLCHAIN
RUN rustup toolchain install "$RUST_TOOLCHAIN" --profile minimal

WORKDIR /work
