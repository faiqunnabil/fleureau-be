FROM rust:1.100-slim-trixie@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e AS dev
RUN rustup component add clippy rustfmt
WORKDIR /app

FROM dev AS build
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/app/target \
    cargo build --release --locked && cp target/release/fleureau-be /fleureau-be && mkdir /data

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
COPY --from=build /fleureau-be /fleureau-be
COPY --from=build --chown=nonroot:nonroot /data /data
VOLUME /data
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s CMD ["/fleureau-be", "healthcheck"]
ENTRYPOINT ["/fleureau-be"]
