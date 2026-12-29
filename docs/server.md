# Run it on a server

The [setup](../README.md#set-up) is the same on your own computer and on any Linux server (a VPS): log in with
SSH, install Docker, and follow it there. The bot opens no port. It asks for messages itself, so a firewall
that lets only SSH in is fine.

It starts again by itself after a crash or a restart, if Docker starts with the server:

```bash
sudo systemctl enable --now docker
```

It is held to one processor and 1 GB of memory; it uses far less when idle. Change that in `compose.yaml`.
Building needs more than running. On a very small server, build the image on another computer with the same
kind of processor and send it over:

```bash
docker save reel-watcher | gzip | ssh you@server docker load
```

## Look after it

```bash
docker compose ps
docker compose logs --tail 50 bot
docker compose exec bot reel-watcher doctor
docker compose exec bot reel-watcher people
```

After a change to `.env`, run `docker compose up -d`.

## Update

```bash
git pull
docker compose up -d --build
```

When pasted links stop opening, Instagram has changed something. Build again with the newest yt-dlp:

```bash
docker compose build --pull --no-cache
docker compose up -d
```

## Back up

Everything people saved is in one Docker volume. Stop the bot for a moment and copy it:

```bash
docker compose stop
docker compose run --rm -T bot tar -C /data -czf - . > backup.tar.gz
docker compose start
```

Keep the copy, and your `.env`, somewhere other than the server. They are private.

To put it back on a new server, before the first start:

```bash
docker compose run --rm -T bot tar -C /data -xzf - < backup.tar.gz
docker compose up -d
```

Never run two copies of the bot on one Instagram account: both would answer.

## A public address

Only needed for a Meta app of your own, for sending back videos that came without a link, and for getting
messages at once instead of within 4 seconds. A free Cloudflare Tunnel does it without opening a port: see
[cloudflare.md](cloudflare.md#a-public-address). Any HTTPS proxy in front of port 8080 works too.
