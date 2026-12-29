# reel-watcher

An Instagram bot you run yourself. Send it a reel and it watches the video, listens to it, notes what
and where it is, and files it. Months later, ask for it in your own words.

```
you   (share a reel)
bot   Saved: Cinnamon Kitchen Cookie Tin
      Filed in food, #8
you   find cookie tin
bot   1. Cinnamon Kitchen Cookie Tin
```

One small Rust program, one SQLite file. It runs on free tiers, needs no open port, and each person
only sees their own reels.

## What you need

- A computer or server that stays on, with [Docker](https://docs.docker.com/engine/install/). Any 64-bit
  Linux works, Intel or Arm.
- An Instagram account for the bot, set to Business or Creator.
- A free key for a model that looks at the videos: Google Gemini, Cloudflare Workers AI, or both.
- A way into Instagram's messages: [Zernio](https://zernio.com) (free for two accounts), or a Meta app
  of your own.

## Set up

**1. Get the code**

```bash
git clone -b reel-watcher https://github.com/git-lakshy/gotcha.git reel-watcher
cd reel-watcher
cp .env.example .env
chmod 600 .env
```

`.env` holds all settings and keys, each explained in place. Never commit it.

**2. Add a model**

Set `GEMINI_API_KEY` in `.env`, with a key from [Google AI Studio](https://aistudio.google.com/apikey).
Google may use what is sent on its free tier. For Workers AI, see [docs/cloudflare.md](docs/cloudflare.md).

**3. Build it and try one reel, without connecting Instagram**

```bash
docker compose build
docker compose run --rm bot reel-bot doctor
docker compose run --rm bot reel-bot add "https://www.instagram.com/reel/..."
```

The first build takes 5 to 10 minutes. `doctor` lists what is still missing; that Instagram is not
connected is fine for now.

**4. Connect Instagram**

Follow [docs/instagram.md](docs/instagram.md), then start the bot:

```bash
docker compose up -d
```

**5. Let yourself in**

The bot ignores everybody until you say otherwise. Send it any message from your own Instagram, then:

```bash
docker compose logs bot | grep "not allowed"
```

Put the `sender` from that line into `ALLOWED_SENDER_IDS` in `.env` and run `docker compose up -d` again.
Now share a reel with it.

To let others in, add their ids too, or set `OPEN_SIGNUP=true` with a limit in `MAX_PEOPLE`. Set
`BOT_USERNAME` if greetings should ask people to follow the bot.

## More guides

- [How it works](docs/pipeline.md): each step in pictures, what it costs, free limits
- [On a server](docs/server.md): updates, backups, a public address
- [With Cloudflare](docs/cloudflare.md): Workers AI, the website and waitlist, a tunnel
- [Instagram](docs/instagram.md): Zernio or your own Meta app

## What it understands

| Message | What happens |
|---|---|
| a shared reel, or a pasted link | It is saved |
| `find momos in delhi` | Searches your reels, typos included |
| `recent`, `food`, `travel`, ... | Lists them, five at a time; `more` goes on |
| `places`, `places delhi` | Reels with a place |
| `recat 8 food` | Moves a reel to another category |
| `delete 8` | Deletes one |
| `web` | A private page with everything (needs a public address) |
| `forget me` | Deletes all you saved |
| `help` | All commands |

## What to know before you rely on it

- Instagram allows a reply only within 24 hours of a person's last message.
- Free tiers have daily limits. When they are used up, reels wait for the next day.
- Pasted links are opened with yt-dlp. Instagram's terms do not allow automated page access; set
  `OPEN_LINKS=false` to do without. Shared reels never need it.
- Frames and sound of each reel go to the model you chose, and place names to OpenStreetMap unless
  `GEOCODER=false`.
- Replies and pages say "gotcha", the name of the original. To change it, see the texts in
  `src/app/replies.rs` and `web/`.

## How the code is laid out

| Folder | What is in it |
|---|---|
| `src/app/` | The bot: messages in, replies out, the worker that saves reels, the web server |
| `src/instagram/` | Zernio, Meta's API, opening public links |
| `src/models/` | Gemini, Workers AI, Claude, local models, and the prompt |
| `src/db/` | SQLite: reels, search, the queue |
| `src/cli/` | The commands of `reel-bot` |
| `web/` | The private page of the bot, and the public website |
| `site/` | Puts the website and waitlist on Cloudflare |
| `tests/` | The whole bot from message to reply, without network |

To work on it you need Rust and ffmpeg (yt-dlp for pasted links):

```bash
cargo run -- doctor
cargo test
cargo fmt --check && cargo clippy --all-targets -- -D warnings
```

## License

[MIT](LICENSE)
