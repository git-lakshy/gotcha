# Use it with Cloudflare

The bot itself does not run on Cloudflare: it needs a disk that stays, ffmpeg, and to be on all the time.
Keep it on a [server](server.md). Cloudflare can do three other things, each optional and each with a free plan.

## Workers AI: the model that watches

1. In the Cloudflare dashboard open Workers AI and copy the account id.
2. Create an API token with only the Workers AI permissions, Read and Edit.
3. Put them into `.env` as `WORKERS_AI_ACCOUNT` and `WORKERS_AI_TOKEN`, then run `docker compose up -d`.

With a Gemini key set as well, both work side by side and stand in for each other.

## The website and waitlist

`web/index.html` and `web/join.html` are a public site with a waitlist. `site/` puts them on a Cloudflare
Worker, with the sign-ups in a D1 database. Change the texts first: the name, and the Instagram link at the
end of `web/index.html`, are those of the original.

You need [Node.js](https://nodejs.org). From the folder `site/`:

```bash
npx wrangler login
cp wrangler.example.jsonc wrangler.jsonc
npx wrangler d1 create waitlist
```

The last one prints a `database_id`. Put it into `wrangler.jsonc`, then:

```bash
npx wrangler d1 execute waitlist --remote --file schema.sql
./build.sh
npx wrangler deploy
```

It prints the address of your site. To show the way there to people who are not let in, set `WAITLIST_URL` in
the bot's `.env` to that address with `/join` at the end.

After a change in `web/`, run `./build.sh` and `npx wrangler deploy` again. To read the list:

```bash
npx wrangler d1 execute waitlist --remote --command "SELECT contact, added_at FROM waitlist"
```

These are people's names and addresses: keep them out of git.

## A tunnel to the bot

Gives the bot a public `https://` address without opening a port. You need a domain on Cloudflare.

1. In the dashboard under Zero Trust, Networks, Tunnels, create a tunnel of the type Cloudflared and copy its token.
2. Add a public hostname to it, like `bot.example.com`, with the service `http://bot:8080`.
3. In `.env` set `TUNNEL_TOKEN` to the token and `PUBLIC_BASE_URL` to `https://bot.example.com`.
4. Start both:

```bash
docker compose --profile tunnel up -d
```

`https://bot.example.com/health` then answers `ok`.
