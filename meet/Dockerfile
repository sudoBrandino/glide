# Build it in this folder:  docker build -t glide-meet .
FROM rust:1-alpine@sha256:8d4d01b8a90fa378730b35ca7a07c6dae02c95a3b4ca5e4905807206f26ae997 AS build
RUN apk add --no-cache build-base cmake perl
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN cargo build --release --locked --bin glide-meet

# Nothing but the program: no shell, no package manager, not root.
FROM scratch
COPY --from=build /src/target/release/glide-meet /glide-meet
USER 65532:65532
EXPOSE 8080/tcp 3478/udp
ENTRYPOINT ["/glide-meet"]
CMD ["run"]
