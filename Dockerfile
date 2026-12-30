FROM rust:1.100-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
# Dependencies get their own layer, so changing our code does not rebuild them.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked
COPY . .
ARG VERSION=0.0.0
RUN sed -i "s/^version = \"0.0.0\"$/version = \"$VERSION\"/" Cargo.toml Cargo.lock
RUN touch src/main.rs && cargo build --release --locked

FROM alpine:3.24
# Connects the image with the repository on GitHub.
LABEL org.opencontainers.image.source=https://github.com/faffeldt/psychicpaper
RUN adduser -D -u 1000 psychicpaper && install -d -o psychicpaper /data
COPY --from=build /src/target/release/psychicpaper /usr/local/bin/
USER psychicpaper
ENV PSYCHICPAPER_LISTEN=0.0.0.0:8080 PSYCHICPAPER_DB=/data/psychicpaper.db
VOLUME /data
EXPOSE 8080
HEALTHCHECK CMD wget -qO /dev/null "http://127.0.0.1:${PSYCHICPAPER_LISTEN##*:}/health"
CMD ["psychicpaper"]
