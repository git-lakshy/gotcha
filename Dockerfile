# syntax=docker/dockerfile:1
# Build: docker build -t gotcha .     Run it with compose.yaml.

FROM rust:1-alpine3.25 AS bot
RUN apk add --no-cache build-base cmake
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
# The dependencies alone first, so that a code change does not rebuild them.
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
    && cargo build --release --locked && rm -rf src
COPY src src
COPY web web
RUN touch src/main.rs src/lib.rs && cargo build --release --locked

# These tools read files made by strangers, so they get only what src/media.rs
# asks for, and no network.
FROM alpine:3.25 AS ffmpeg
ARG FFMPEG=9.1
ARG FFMPEG_SHA512=9f1578270ebe924fad8309d254b6adbef9a710d0d5a8a78628b94ef01ae0f8ce9286a780901d9aa37f663d26c685acffaa8f4c2d6ffce956a06b6a0928d2cf96
RUN apk add --no-cache build-base nasm pkgconf x264-dev opus-dev dav1d-dev zlib-dev
WORKDIR /src
# Its own site turns some build machines away, so there are other places to get it from.
RUN for from in https://ffmpeg.org/releases https://sources.buildroot.net/ffmpeg \
        https://distfiles.alpinelinux.org/distfiles/v3.25; do \
      wget -T 60 -qO ffmpeg.tar.xz "$from/ffmpeg-$FFMPEG.tar.xz" \
        && echo "$FFMPEG_SHA512  ffmpeg.tar.xz" | sha512sum -c - \
        && break; \
    done \
    && tar xf ffmpeg.tar.xz --strip-components 1
RUN ./configure --prefix=/usr --enable-shared --disable-static \
      --disable-everything --disable-autodetect --disable-network --disable-avdevice \
      --disable-doc --disable-debug --disable-ffplay \
      --enable-gpl --enable-libx264 --enable-libopus --enable-libdav1d --enable-zlib \
      --enable-protocol=file,pipe \
      --enable-demuxer=mov,matroska,avi,ogg,image_jpeg_pipe,image_png_pipe,image_webp_pipe \
      --enable-decoder=h264,hevc,vp8,vp9,libdav1d,mpeg4,h263,mjpeg,png,webp \
      --enable-decoder=aac,aac_fixed,mp3,mp3float,opus,vorbis,flac,alac,ac3,eac3 \
      --enable-decoder=pcm_s16le,pcm_s16be,pcm_u8,pcm_f32le \
      --enable-parser=h264,hevc,vp8,vp9,av1,mpeg4video,h263,mjpeg,png,webp \
      --enable-parser=aac,mpegaudio,opus,vorbis,flac,ac3 \
      --enable-encoder=mjpeg,libopus,aac,libx264 \
      --enable-muxer=image2pipe,ogg,opus,mp4 \
      --enable-filter=scale,hstack,format,null,transpose,hflip,vflip,rotate,trim \
      --enable-filter=aformat,aresample,anull,atrim \
    && make -j"$(nproc)" \
    && make install-progs install-libs DESTDIR=/out \
    && strip /out/usr/bin/* /out/usr/lib/*.so*

FROM alpine:3.25 AS ytdlp
RUN apk add --no-cache python3 py3-pip
RUN pip install --no-cache-dir --no-compile --no-deps --target /opt/yt-dlp yt-dlp
# Compiles the parts that are used, which halves the time it takes to start.
RUN PYTHONPATH=/opt/yt-dlp python3 -S -c "import yt_dlp, yt_dlp.__main__; \
    yt_dlp.YoutubeDL().get_info_extractor('Instagram')" \
    && rm -rf /opt/yt-dlp/bin /opt/yt-dlp/share \
    && printf '#!/bin/sh\nPYTHONPATH=/opt/yt-dlp exec python3 -S -m yt_dlp "$@"\n' > /usr/local/bin/yt-dlp \
    && chmod 755 /usr/local/bin/yt-dlp

FROM alpine:3.25
RUN apk add --no-cache ca-certificates-bundle python3 x264-libs opus libdav1d \
    && rm -rf /usr/lib/python3*/ensurepip /usr/lib/python3*/idlelib /usr/lib/python3*/pydoc_data \
    && adduser -D -u 10001 gotcha \
    && install -d -o gotcha -g gotcha -m 700 /data
COPY --from=ffmpeg /out/usr/ /usr/
# Instagram changes often; rebuild with --pull --no-cache when links stop opening.
COPY --from=ytdlp /opt/yt-dlp /opt/yt-dlp
COPY --from=ytdlp /usr/local/bin/yt-dlp /usr/local/bin/yt-dlp
COPY --from=bot /src/target/release/reel-bot /usr/local/bin/reel-bot
USER gotcha
WORKDIR /data
ENV DATA_DIR=/data BIND_ADDR=0.0.0.0:8080
VOLUME /data
EXPOSE 8080
CMD ["reel-bot", "serve"]
