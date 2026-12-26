# syntax=docker/dockerfile:1.7
FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY rust-toolchain.toml ./
RUN channel=$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml) \
    && rustup toolchain install "$channel" --profile minimal
COPY Cargo.toml Cargo.lock ./
COPY src src
ARG TARGETPLATFORM
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,id=berth-target-${TARGETPLATFORM} \
    cargo build --release --locked \
    && cp target/release/berth /usr/local/bin/berth

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /usr/local/bin/berth /usr/local/bin/berth
EXPOSE 8080
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/berth"]
