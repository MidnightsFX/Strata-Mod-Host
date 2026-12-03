# Steam ModHost

![ModHost's home page with three game communities](docs/images/landing-page.png)

A self-hosted mod source for Steam games. Drop mod package zips into a folder per game and ModHost serves them to mod
managers such as Strata and r2modman, with a browsable site, an API, modpacks, and optional sign-in, teams and uploads.
One binary for Windows and Linux, or a Docker image.

## Install

### Manually

Needs [Rust](https://rustup.rs).

```sh
git clone https://github.com/MidnightsFX/PrivateModHost.git
cd PrivateModHost
cargo build --release
./target/release/modhost
```

Put package zips in a folder per game under `packages/` (for example `packages/valheim/`) and open
http://localhost:8080. To change settings, copy [modhost.example.yaml](modhost.example.yaml) to `modhost.yaml`.

### Docker Compose

```sh
git clone https://github.com/MidnightsFX/PrivateModHost.git
cd PrivateModHost/examples/compose
docker compose up -d --build
```

Put package zips in `examples/compose/packages/valheim/` and open http://localhost:8080. Settings are in
`examples/compose/modhost.yaml`.

## Documentation

- [Running and configuring](docs/configuration.md): settings, environment variables, `public_url` and the site's pages
- [Packages](docs/packages.md): the packages folder, the zip format and `packages.yaml`
- [Accounts and uploads](docs/accounts.md): sign-in methods, admins, teams, uploading and moderation
- [Mod managers](docs/mod-managers.md): the Strata buttons, adding the server by hand, and HTTPS
- [Docker](docs/docker.md): the image, the Compose example and running on the internet
- [Home server](examples/home-server/README.md): hosting publicly from a home network with Caddy and Cloudflare
- [API](docs/api.md): the v1 listing, the v2 API, publishing and modpacks

### Adding a game

Any folder under `packages/` already serves a game's mods. A PR for a new game turns on Strata for it:

1. Check that [Strata](https://github.com/MidnightsFX/Steam_ModManager) supports the game.
2. Add the game's community id, as Strata names it (for example `lethal-company`), to `COMMUNITIES` in
   [src/strata.rs](src/strata.rs).
3. Modpacks share only settings under `BepInEx/config/` ([src/modpacks.rs](src/modpacks.rs)). If the game's mods keep
   theirs elsewhere, handle that in the same PR.
4. Run `cargo test` and `cargo clippy --all-targets`.
5. Open the PR against `master`, naming the game, its community id and the Strata release that supports it.
