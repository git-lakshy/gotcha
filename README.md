# reel-watcher

An Instagram bot you run yourself. Send it a reel and it watches the video, listens to it, notes what it is,
and files it. Months later, ask for it in your own words.

```
you   (share a reel)
bot   Saved: Mini random number generator
      Filed in tech, #8

you   find tech
bot   3 saved in tech, newest today

      1. Mini random number generator
      2. Mechanical keyboard from scratch
      3. Three terminal shortcuts

you   find projects
bot   2 found for projects

      1. Mini random number generator
      2. Mechanical keyboard from scratch
```

On a phone, cards with each reel's cover and a Watch button follow the list.

One small Rust program and one SQLite file. It runs on free tiers and needs no domain, no open port and no
website.

## Set up

You need a computer or server that stays on, with [Docker](https://docs.docker.com/engine/install/) (64-bit Linux,
Intel or Arm), and an Instagram account for the bot, set to Business or Creator.

**1. Get two free keys**

- [Google AI Studio](https://aistudio.google.com/apikey): the model that watches the reels.
- [Zernio](https://zernio.com): connect the bot's Instagram account there, then create an API key. It passes the
  messages on.

**2. Put them into `.env`**

```bash
git clone -b reel-watcher https://github.com/git-lakshy/gotcha.git reel-watcher
cd reel-watcher
cp .env.example .env
nano .env
```

**3. Start it**

```bash
docker compose up -d --build
```

The first build takes 5 to 10 minutes.

**4. Say hi**

Write to the bot from your own Instagram right after it has started. The first person to write is let in, and
nobody else. Then share a reel with it.

No answer? These say what is missing:

```bash
docker compose run --rm bot reel-watcher doctor
docker compose logs --tail 50 bot
```

## What it understands

| Message | What happens |
|---|---|
| a shared reel, or a pasted link | It is saved |
| `find zener diode` | Searches your reels, typos included |
| `find tech`, or just `tech` | Lists a category: food, travel, shopping, fitness, tech, learning, entertainment, other |
| `recent` | The latest ones |
| `more` | The next five of the last list |
| `places`, `places delhi` | Reels that name a place |
| `recat 8 tech` | Moves a reel to another category |
| `delete 8` | Deletes one |
| `forget me` | Deletes all you saved |
| `help` | All commands |

## Guides

- [Settings](docs/settings.md): let more people in, use another model
- [On a server](docs/server.md): updates, backups
- [With Cloudflare](docs/cloudflare.md): a second free model, a public address
- [Instagram](docs/instagram.md): Zernio, or a Meta app of your own
- [How it works](docs/pipeline.md): each step in pictures, costs, free limits

## Good to know

- Instagram allows a reply only within 24 hours of a person's last message.
- Free tiers have daily limits. When they are used up, reels wait for the next day.
- Pictures and sound of each reel go to the model you chose. Google may use what is sent on its free tier.
- Pasted links are opened with yt-dlp. Instagram's terms do not allow automated page access; set `OPEN_LINKS=false`
  to do without. Shared reels never need it.

## The code

| Look here | For |
|---|---|
| `src/chat/` | Messages: which command it is, the answer, the text of every reply |
| `src/saving/` | From a shared reel to a filed one: queue, download, pictures and sound |
| `src/models/` | Gemini, Workers AI, Claude, local models, and the prompt they get |
| `src/db/` | SQLite: reels, search, the queue |
| `src/instagram/` | Messages in and out, by Zernio or by Meta |
| `src/server/` | The web server, for those with a public address |
| `src/cli/` | The commands of `reel-watcher`, like `doctor` |
| `src/config.rs` | Every setting |
| `tests/bot/` | The whole bot, from message to reply, without network |

To change what the bot says, edit `src/chat/replies.rs`. To change how reels are described and sorted, edit
`src/models/prompt.rs`. To add a command, start in `src/chat/commands.rs`.

You need Rust and ffmpeg, and yt-dlp for pasted links:

```bash
cargo run -- doctor
cargo run -- add some-video.mp4
cargo test
cargo fmt --check && cargo clippy --all-targets -- -D warnings
```

## License

[MIT](LICENSE)
