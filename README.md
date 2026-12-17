# selu

Your own Selu: a personal assistant that runs on your machine, knows what you
are waiting for, and tells you when something needs you — in the web app, on
your phone, or in the messenger you already use.

**Website:** [selu.bot](https://selu.bot)

**Documentation:** [docs.selu.bot](https://docs.selu.bot)

## Run it

The easy way is the installer on [selu.bot](https://selu.bot). To run this
checkout instead:

```sh
cp .env.example .env          # set SELU__ENCRYPTION_KEY: openssl rand -base64 32
docker compose up -d --build  # then open http://localhost:3000
```

[SETUP.md](SETUP.md) explains how Selu is put together and how to develop it.
[AGENTS.md](AGENTS.md) holds the rules every change follows.

## License

[MIT](LICENSE)
