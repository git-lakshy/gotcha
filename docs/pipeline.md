# How it works, and what it costs

Prices and free limits are from December 2026 and change: check them with each provider. Times and sizes
are measurements from one setup and will differ on yours.

## Saving a reel

![Saving a reel, step by step, with the cost of each step](images/saving.png)

## Any message, and finding

![What happens to any message, and how search works](images/finding.png)

## What has a limit

| Step | Free | If paid |
|---|---|---|
| Cloudflare Workers AI (Whisper, Gemma 4) | 10,000 neurons a day: about 73 reels of 91 seconds, or 150 of 32 | $0.70 to $1.50 per 1,000 reels |
| Gemini 3.5 Flash-Lite | A number of requests a day, one for each reel; Google AI Studio shows yours | $3.30 to $4.70 per 1,000 reels |
| Zernio, messages sent | 10,000 a month; receiving is free | $1 per 10,000 |
| Zernio, calls | 60 a minute with 1 or 2 accounts | 600 a minute from a third account on, $6 a month |
| OpenStreetMap | 1 lookup a second | |

Downloads and covers come from Instagram and cost nothing. When every model is used up for the day, reels wait
for the next one. With a Meta app of your own the two Zernio rows fall away and Meta's limits apply.

What each thing uses with Zernio:

| | Messages sent | Calls | Requests to a model |
|---|---|---|---|
| Looking for messages | none | 15 a minute | none |
| Saving | 1 | 2 | 1 (Workers AI: 2) |
| Searching | 2 (list, cards) | 3 | none |
| A greeting | 1 | 2 | none |

So 60 calls a minute leave room for about 15 searches or 22 saves a minute. With a
[public address](server.md#a-public-address) messages are delivered, nothing has to be asked for, and it is about
30 searches.

## What it needs from your server

- About 15 seconds of processor time and at most 150 MB of memory while saving a reel, 3 MB when idle.
- 92 MB for the container: the bot 13, ffmpeg about 12, yt-dlp with Python about 60.
- About 40 KB of disk for each reel, most of it the thumbnail. The video is deleted, unless the reel came without
  a link: then it is kept to send it back (`KEEP_VIDEOS`).

`compose.yaml` gives it one processor and 1 GB, a read-only disk apart from its data, and no open port.

## How many reels it can hold

Measured with made-up reels, 100 for each person; the time is for one person's request:

| Reels in all | Search | Search with a typo | Database |
|---|---|---|---|
| 10,000 | 1 ms | 54 ms | 38 MB |
| 100,000 | 11 ms | 334 ms | 373 MB |
| 400,000 | 42 to 97 ms | 1,270 ms | 1.5 GB |

The free models are the first limit, long before the database.
