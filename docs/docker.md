# Docker

## The image

Each release publishes `ghcr.io/midnightsfx/strata-mod-host`, tagged `latest`, with its version (`1.2.3`) and with
its major and minor version (`1.2`).

```sh
docker run -d --name strata-mod-host -p 8080:8080 \
  -v /srv/mods/packages:/packages -v /srv/mods/data:/data \
  -e STRATA_MOD_HOST_PUBLIC_URL=https://mods.example.com \
  ghcr.io/midnightsfx/strata-mod-host:latest
```

To update, run `docker pull ghcr.io/midnightsfx/strata-mod-host:latest` and start the container again. To build the
image from a checkout instead, run `docker build -t strata-mod-host .`.

To use a config file, mount it at `/config/strata-mod-host.yaml`. The image runs as user 10001. On Linux, give it
write access to the mounted folders (for publishing, download counts and the accounts database), or start it with
`--user $(id -u):$(id -g)`. Pass sign-in secrets as `-e STRATA_MOD_HOST_DISCORD_CLIENT_SECRET=...` and the like rather
than writing them into the mounted config.

## Docker Compose

[examples/compose](../examples/compose) is a ready-to-run setup with a Valheim community:

```
examples/compose/
  compose.yaml                 runs the release image on port 8080, keeps download counts and accounts in a named volume
  strata-mod-host.yaml                 the Valheim community: name, wiki link, categories; sign-in settings commented out
  .env.example                 sign-in secrets; copy it to .env
  packages/valheim/
    packages.yaml              categories and pinning for packages in the folder
```

```sh
cd examples/compose
docker compose up -d
```

To update, run `docker compose pull`, then `docker compose up -d`.

Copy package zips into `packages/valheim/`, named like `ValheimModding-Jotunn-2.30.3.zip`. They are listed within 30
seconds at http://localhost:8080/c/valheim/.

To add another community, create its folder next to `valheim`; it is listed on the next scan. For a display name and
categories, also add a `communities` entry to `strata-mod-host.yaml` and run `docker compose restart`. For other
machines, set `STRATA_MOD_HOST_PUBLIC_URL` in `compose.yaml` to the HTTPS address in front of the server.

To let people sign in and upload, uncomment `auth` and the sign-in methods you want in `strata-mod-host.yaml` and add
yourself to `admins`. Put the secrets in `.env` (copy `.env.example`; git ignores `.env`) and run `docker compose up -d`.

## On the internet

[examples/home-server](../examples/home-server/README.md) runs the server publicly from a home network. Caddy sits in
front with a Let's Encrypt certificate obtained through Cloudflare DNS, and an updater keeps the Cloudflare DNS records
on the network's public address. Its README lists the one-time steps in Cloudflare and on the router.
