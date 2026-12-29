# Use it with Cloudflare

The bot itself does not run on Cloudflare: it needs a disk that stays, ffmpeg, and to be on all the time.
Keep it on a [server](server.md). Cloudflare can do two other things, both optional, both with a free plan.

## Workers AI

A second model that watches the reels, or the only one. What is sent is not used for training.

1. In the Cloudflare dashboard open Workers AI and copy the account id.
2. Create an API token with only the Workers AI permissions, Read and Edit.
3. Put them into `.env` as `WORKERS_AI_ACCOUNT` and `WORKERS_AI_TOKEN`, then run `docker compose up -d`.

With a Gemini key as well, both work side by side and stand in for each other.

## A public address

A Cloudflare Tunnel gives the bot an `https://` address without opening a port. Most people need none: see
[what it is for](server.md#a-public-address). You need a domain on Cloudflare.

1. In the dashboard under Zero Trust, Networks, Tunnels, create a tunnel of the type Cloudflared and copy its token.
2. Add a public hostname to it, like `bot.example.com`, with the service `http://bot:8080`.
3. In `.env` set `TUNNEL_TOKEN` to the token and `PUBLIC_BASE_URL` to `https://bot.example.com`.
4. Start both:

```bash
docker compose --profile tunnel up -d
```

`https://bot.example.com/health` then answers `ok`. With Zernio, run this once, since the bot no longer asks for
messages itself:

```bash
docker compose exec bot reel-watcher subscribe
```
