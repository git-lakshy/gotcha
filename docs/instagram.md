# Connect Instagram

The bot's account has to be a Business or Creator account: in the Instagram app, Settings, Account type
and tools. Then choose one of two ways. Set the keys of only one.

## Zernio (the short way)

Zernio passes messages on through its own approved Meta app, so you need none. Its free plan covers two
accounts; look at its site for today's limits.

1. Sign up at [zernio.com](https://zernio.com), connect the bot's Instagram account and create an API key.
2. Put the key into `.env` as `ZERNIO_API_KEY` and start the bot with `docker compose up -d`.

It finds the account by itself. If several are connected, it stops and logs their ids: put the bot's into `.env`
as `ZERNIO_ACCOUNT_ID`. It asks Zernio for new messages every few seconds, so it needs no public address.
Messages from before the first start are not answered.

With a [public address](server.md#a-public-address) messages can be delivered at once instead. Set
`PUBLIC_BASE_URL`, start the bot again, then once:

```bash
docker compose run --rm bot reel-watcher subscribe
```

## A Meta app of your own

This way has been used less than Zernio, and it needs a [public address](server.md#a-public-address).

1. At [developers.facebook.com/apps](https://developers.facebook.com/apps) create an app of type Business
   and add the product Instagram.
2. Under API setup with Instagram login, add the bot's account and generate a token.
3. Fill in `.env`: the app secret as `IG_APP_SECRET`, the token as `IG_ACCESS_TOKEN`, and a long random
   text of your own as `IG_VERIFY_TOKEN`. Set `PUBLIC_BASE_URL`.
4. Print the account's id and put it into `.env` as `IG_ACCOUNT_ID`:

```bash
docker compose run --rm bot reel-watcher whoami
```

5. Start the bot. In the app's webhook settings enter `https://your-address/webhook` and the same verify
   token, and choose the field `messages`. Then once:

```bash
docker compose run --rm bot reel-watcher subscribe
```

Whether Meta passes on messages from people without a role in your app depends on the app's mode and
review. Add them as testers first, and read Meta's current rules.
