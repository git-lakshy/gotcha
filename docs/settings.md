# Settings

They go into `.env`, one `NAME=value` a line. Quote values with spaces. After a change run
`docker compose up -d`. Nothing here is needed beyond the two keys of the [setup](../README.md#set-up).

## Who may use it

| Setting | Default | |
|---|---|---|
| `MAX_PEOPLE` | 1 | How many people are let in by writing to the bot, in the order they write. Everybody else is ignored. |
| `ALLOWED_SENDER_IDS` | | Instagram sender ids, separated by commas, that are always let in. With a list, `MAX_PEOPLE` becomes 0 unless you set it. |

Each person only ever sees their own reels. Ids are in the log (`docker compose logs bot`) and in
`docker compose exec bot reel-watcher people`. If somebody else got in first, put your own id into
`ALLOWED_SENDER_IDS`: that shuts them out.

## The model that watches

Set one or more. They share the work and stand in for each other.

| Setting | Default | |
|---|---|---|
| `GEMINI_API_KEY` | | Google Gemini. Google may use what is sent on its free tier. |
| `GEMINI_MODEL` | `gemini-3.5-flash-lite` | |
| `WORKERS_AI_ACCOUNT`, `WORKERS_AI_TOKEN` | | [Cloudflare Workers AI](cloudflare.md#workers-ai) |
| `WORKERS_AI_MODEL` | `@cf/google/gemma-4-26b-a4b-it` | |
| `ANTHROPIC_API_KEY` | | Claude, paid. It does not listen to the sound. |
| `LLM_EFFORT` | `low` | How hard Claude thinks |
| `LLM_PROVIDER` | all that have a key | To use only some: `gemini`, `cloudflare`, `anthropic`, `local`, `heuristic` (keyword rules, no video) |
| `LLM_BASE_URL` | | For `local`: a server with an OpenAI-style `/v1/chat/completions` that takes pictures, without the `/v1` |
| `LLM_MODEL` | `claude-haiku-5-5` | For `anthropic` and `local` |
| `LLM_API_KEY` | | For `local`, if it asks for one |

## Instagram

See [instagram.md](instagram.md). Set either the Zernio key or the `IG_` ones.

| Setting | Default | |
|---|---|---|
| `ZERNIO_API_KEY` | | |
| `ZERNIO_ACCOUNT_ID` | found by itself | Only needed when several accounts are connected at Zernio |
| `IG_APP_SECRET`, `IG_VERIFY_TOKEN`, `IG_ACCESS_TOKEN` | | A Meta app of your own |
| `IG_ACCOUNT_ID` | | Events for other accounts are then ignored (`reel-watcher whoami` prints it) |
| `IG_API_BASE` | `https://graph.instagram.com/v27.0` | |
| `OPEN_LINKS` | `true` | Open pasted links with yt-dlp. Instagram's terms do not allow automated page access. Shared reels never need it. |

## Address and storage

| Setting | Default | |
|---|---|---|
| `PUBLIC_BASE_URL` | | `https://` address of the bot, for a [public address](server.md#a-public-address) |
| `TUNNEL_TOKEN` | | For the [Cloudflare Tunnel](cloudflare.md#a-public-address) |
| `KEEP_VIDEOS` | `true` | Keep the video of a reel that came without a link, to send it back |
| `MAX_VIDEO_MB` | 100 | Largest video accepted, 1 to 1024 |
| `MEDIA_HOSTS` | `fbsbx.com,fbcdn.net,cdninstagram.com` | Where videos may be downloaded from |
| `DATA_DIR`, `BIND_ADDR` | `data`, `127.0.0.1:8080` | Fixed in `compose.yaml` when it runs in Docker |
| `RUST_LOG` | `info` | How much is logged |
| `GEMINI_BASE_URL`, `WORKERS_AI_BASE_URL`, `ZERNIO_BASE_URL` | | Only to go through a proxy, or for tests |
