# Build: docker build -t gotcha .     Run it with compose.yaml.
FROM rust:1-trixie AS build
RUN apt-get update && apt-get install -y --no-install-recommends cmake clang && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
# The dependencies alone first, so that a code change does not rebuild them.
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
    && cargo build --release --locked --features whisper && rm -rf src
COPY src src
COPY web web
RUN touch src/main.rs src/lib.rs && cargo build --release --locked --features whisper

FROM python:3.13-slim-trixie
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --create-home gotcha \
    && install -d -o gotcha -g gotcha -m 700 /data
# Instagram changes often; rebuild with --pull --no-cache when links stop opening.
RUN pip install --no-cache-dir --no-compile "yt-dlp[default]"
COPY --from=build /src/target/release/reel-bot /usr/local/bin/reel-bot
USER gotcha
WORKDIR /data
ENV DATA_DIR=/data BIND_ADDR=0.0.0.0:8080 PYTHONDONTWRITEBYTECODE=1
VOLUME /data
EXPOSE 8080
CMD ["reel-bot", "serve"]
