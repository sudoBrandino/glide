# Build from the repository's root:  docker build -f meet/Dockerfile -t glide-meet .
FROM rust:1-alpine AS build
RUN apk add --no-cache build-base cmake perl
WORKDIR /src
COPY meet/ .
RUN cargo build --release --locked --bin glide-meet

# Nothing but the program: no shell, no package manager, not root.
FROM scratch
COPY --from=build /src/target/release/glide-meet /glide-meet
USER 65532:65532
EXPOSE 8080/tcp 3478/udp
ENTRYPOINT ["/glide-meet"]
CMD ["run"]
