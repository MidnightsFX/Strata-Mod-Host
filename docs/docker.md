# Docker

## The image

```sh
docker build -t modhost .
docker run -d --name modhost -p 8080:8080 \
  -v /srv/mods/packages:/packages -v /srv/mods/data:/data \
  -e MODHOST_PUBLIC_URL=https://mods.example.com \
  modhost
```

To use a config file, mount it at `/config/modhost.yaml`. The image runs as user 10001. On Linux, give it write access
to the mounted folders (for publishing, download counts and the accounts database), or start it with
`--user $(id -u):$(id -g)`. Pass sign-in secrets as `-e MODHOST_DISCORD_CLIENT_SECRET=...` and the like rather than
writing them into the mounted config.

## Docker Compose

[examples/compose](../examples/compose) is a ready-to-run setup with a Valheim community:

```
examples/compose/
  compose.yaml                 builds the image, serves on port 8080, keeps download counts and accounts in a named volume
  modhost.yaml                 the Valheim community: name, wiki link, categories; sign-in settings commented out
  .env.example                 sign-in secrets; copy it to .env
  packages/valheim/
    packages.yaml              categories and pinning for packages in the folder
```

```sh
cd examples/compose
docker compose up -d --build
```

Copy package zips into `packages/valheim/`, named like `ValheimModding-Jotunn-2.30.3.zip`. They are listed within 30
seconds at http://localhost:8080/c/valheim/.

To add another community, create its folder next to `valheim`; it is listed on the next scan. For a display name and
categories, also add a `communities` entry to `modhost.yaml` and run `docker compose restart`. For other machines, set
`MODHOST_PUBLIC_URL` in `compose.yaml` to the HTTPS address in front of the server.

To let people sign in and upload, uncomment `auth` and the sign-in methods you want in `modhost.yaml` and add yourself
to `admins`. Put the secrets in `.env` (copy `.env.example`; git ignores `.env`) and run `docker compose up -d`.

## On the internet

[examples/home-server](../examples/home-server/README.md) runs the server publicly from a home network. Caddy sits in
front with a Let's Encrypt certificate obtained through Cloudflare DNS, and an updater keeps the Cloudflare DNS records
on the network's public address. Its README lists the one-time steps in Cloudflare and on the router.
