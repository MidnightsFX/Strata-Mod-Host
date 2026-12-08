# Strata Mod Host

![Strata Mod Host's home page with three game communities](docs/images/landing-page.png)

A self-hosted mod source for Steam games. Drop mod package zips into a folder per game and Strata Mod Host serves
them to mod managers such as [Strata](https://github.com/MidnightsFX/Strata-ModManager) and r2modman, with a browsable site, an API, modpacks, and optional sign-in, teams
and uploads. One binary for Windows and Linux, or a Docker image.

## Install

### Manually

Download the installer for your system from the
[latest release](https://github.com/MidnightsFX/Strata-Mod-Host/releases/latest):

- **Windows:** run `strata-mod-host-<version>-windows-x64-setup.exe`, then start **Strata Mod Host** from the Start
  menu.
- **Debian or Ubuntu:** `sudo apt install ./strata-mod-host_<version>_amd64.deb`, then run `strata-mod-host`.
- **Other Linux:** extract `strata-mod-host-<version>-linux-x64.tar.gz` and run `./strata-mod-host`.

Put package zips in a folder per game under `packages/` (for example `packages/valheim/`) and open
http://localhost:8080. `packages/` is in the folder Strata Mod Host runs in: on Windows, open it from the Start menu
with **Strata Mod Host folder**. To change settings, copy [strata-mod-host.example.yaml](strata-mod-host.example.yaml)
to `strata-mod-host.yaml` there.

### Docker Compose

Save this as `compose.yaml`:

```yaml
services:
  strata-mod-host:
    image: ghcr.io/midnightsfx/strata-mod-host:latest
    ports: ["8080:8080"]
    volumes:
      - ./packages:/packages
      - data:/data
    restart: unless-stopped
volumes:
  data:
```

```sh
mkdir -p packages/valheim
docker compose up -d
```

Put package zips in `packages/valheim/` and open http://localhost:8080. [examples/compose](examples/compose) adds a
config file and sign-in settings.

## Documentation

- [Running and configuring](docs/configuration.md): settings, environment variables, `public_url` and the site's pages
- [Packages](docs/packages.md): the packages folder, the zip format and `packages.yaml`
- [Accounts and uploads](docs/accounts.md): sign-in methods, admins, teams, uploading and moderation
- [Mod managers](docs/mod-managers.md): the Strata buttons, adding the server by hand, and HTTPS
- [Docker](docs/docker.md): the image, the Compose example and running on the internet
- [Home server](examples/home-server/README.md): hosting publicly from a home network with Caddy and Cloudflare
- [API](docs/api.md): the v1 listing, the v2 API, publishing and modpacks
- [Building and releasing](docs/building.md): building from source, and how a release is published
- [Changelog](CHANGELOG.md): what changed in each release

### Adding a game

Any folder under `packages/` already serves a game's mods, and a community entry can describe its modpacks
([Configuration](docs/configuration.md#modpacks)). A PR for a new game makes that the default for everyone:

1. Check that [Strata](https://github.com/MidnightsFX/Strata-ModManager) supports the game.
2. Add the game to `STRATA_GAMES` in [src/config.rs](src/config.rs): its community id as Strata names it (for example
   `lethal-company`), its name and Steam app id, the kinds of mods its modpacks hold, the folders whose settings they
   share, its Nexus Mods domain, and whether Strata installs its packages from mod servers (which turns on the Add to
   Strata button).
3. Add the game to the communities of
   [tests/fixtures/modpack-definitions.json](tests/fixtures/modpack-definitions.json), which Strata's tests read too,
   and to the community table in [docs/api.md](docs/api.md#definitions).
4. Run `cargo test` and `cargo clippy --all-targets`.
5. Open the PR against `master`, naming the game, its community id and the Strata release that supports it.
