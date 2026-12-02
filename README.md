# Steam ModHost

A small self-hosted mod source. Put Thunderstore-format package zips in a folder and `modhost`
serves them:

- **Thunderstore's v1 listing, in its exact shape.** Strata, r2modman and any other
  Thunderstore client can read a community the way they read thunderstore.io or hexium.gg.
- **Its own API (`/api/v2`).** It is community-scoped and has exact package lookups, optional version history,
  READMEs and changelogs, incompatibilities and load priority. It also has a publish endpoint.
- **Browsable pages.** There is a community list, a searchable package list and package pages with the rendered README.
- **Strata buttons.** One click adds the server to the Strata mod manager, and another downloads Strata's latest release.
- **Accounts and uploads (optional).** People sign in with Steam, Discord, GitHub or an email address and password,
  form teams, and upload from the site or with an API token. Admins approve accounts, send invites, and deprecate or
  remove packages.

It is a single binary for Windows and Linux, and can also run in Docker.

## Run it

```sh
cargo build --release
./target/release/modhost                       # reads ./modhost.toml if it exists
./target/release/modhost --config path/to/modhost.toml
```

Open http://localhost:8080. With no config it serves `./packages` on 127.0.0.1:8080 and keeps
download counts and the accounts database in `./data`. To change settings, copy [modhost.example.toml](modhost.example.toml) to `modhost.toml`.
Five environment variables override the matching settings: `MODHOST_BIND_ADDRESS`, `MODHOST_PORT`, `MODHOST_PUBLIC_URL`,
`MODHOST_PACKAGES_DIR` and `MODHOST_DATA_DIR`. `MODHOST_CONFIG` names the config file. Four more fill in sign-in
secrets (see [Accounts and uploads](#accounts-and-uploads)).

`public_url` matters. Every URL in the listing (downloads, icons, chunks) is absolute and built from it.
Set it to the address clients use, for example `https://mods.example.com`.

## Packages folder

```
packages/
  valheim/                          one folder per community (a-z, 0-9, -)
    ValheimModding-Jotunn-2.30.3.zip
    MyTeam-MyMod-1.0.0.zip
    packages.yaml                   optional listing metadata
  lethal-company/
    ...
```

Each zip is a Thunderstore package:
- `manifest.json`, `icon.png` (256×256) and `README.md` at the root;
- an optional `CHANGELOG.md`;
- the mod files.

**Owner (team).** A zip named like Thunderstore's downloads, `Owner-Name-1.2.3.zip`, gets its
owner from the file name. The name and version in the file name must match the manifest. Any
other file name uses the community's `default_owner` from the config. Without one, the zip is skipped.

**manifest.json** is checked the way Thunderstore checks it:
- `name` uses letters, digits and `_`;
- `version_number` is `1.2.3`;
- `website_url` is empty or an http(s) URL;
- `description` is at most 250 characters;
- `dependencies` are `Owner-Name-1.2.3`.

Two optional fields are understood as well:

```json
{
  "incompatibilities": ["Someone-OtherMod", "Someone-Thing-1.0.0"],
  "load_priority": 10
}
```

`incompatibilities` entries are `Owner-Name` (any version) or `Owner-Name-1.2.3` (that version).
`load_priority` is a whole number. Its meaning belongs to the mod manager; this server only
checks and serves it. Both appear in `/api/v2` only. The v1 listing stays exactly Thunderstore's shape.

**packages.yaml** holds what a zip cannot carry. Every field is optional:

```yaml
MyTeam-MyMod:
  categories: [Tools, Server-side]
  pinned: true
  deprecated: false
  nsfw: false
  donation_link: https://ko-fi.com/myteam
```

Categories listed in the config come first. Any other category a package uses is added to the community.

**Changes are picked up** within `rescan_interval_secs` (30 by default). The server polls rather than
watching for file events, because those do not reach Docker bind mounts from Windows hosts or network shares.
Only zips whose size or modification time changed are read again.

A zip that fails a check is skipped. The server logs it, and lists it under "Skipped files" on the
community's page with the reason. The same happens to a second zip that gives an Owner-Name-Version already present.
A version's release date is the zip's modification time.

## Thunderstore-compatible listing

| Endpoint | Response |
| --- | --- |
| `GET /c/{community}/api/v1/package-listing-index/` | gzipped JSON array of absolute chunk URLs |
| `GET /c/{community}/api/v1/package-listing-chunk/{hash}/` | gzipped JSON array of packages |
| `GET /c/{community}/api/v1/package/` | every package as one plain JSON array |

These work the way Thunderstore's do:
- The gzip responses are raw gzip bytes sent as `application/octet-stream`, with no `Content-Encoding`.
- Packages are in Thunderstore's v1 shape. Versions come newest first, and packages are ordered pinned first, then most recently updated.
- All three send `Last-Modified` and answer `If-Modified-Since` with `304`. Chunk URLs are content-addressed.
  A rebuild keeps the previous chunks reachable, so a client that read the old index still gets its chunks.

## API v2

All paths are under `/api/v2`. Responses are JSON, and dates look like `2026-12-01T21:21:54.000000Z`.
An error is `{"error": "..."}` with a matching status code.

| Endpoint | What it returns |
| --- | --- |
| `GET /communities` | every community with its categories, package count and listing URL |
| `GET /communities/{c}` | one community |
| `GET /communities/{c}/packages?q=&category=&sort=&page=&per_page=&history=` | a page of packages |
| `GET /communities/{c}/packages/{owner}/{name}?history=true` | one package |
| `GET /communities/{c}/packages/{owner}/{name}/{version}` | one exact version |
| `POST /communities/{c}/packages/lookup` | many packages or versions at once |
| `GET .../{owner}/{name}/{version}/readme` | `README.md` as `text/markdown` |
| `GET .../{owner}/{name}/{version}/changelog` | `CHANGELOG.md` (404 if the version has none) |
| `GET .../{owner}/{name}/{version}/download` | the zip (supports `Range`) |
| `GET .../{owner}/{name}/{version}/icon` | the PNG |
| `POST /communities/{c}/packages` | publish (see below) |

The list's query parameters:
- `q` searches the name, owner and description.
- `category` is a category slug.
- `sort` is `updated` (the default), `created`, `name` or `downloads`.
- `page` starts at 1, and `per_page` is 50 by default and at most 500.

A package carries its `latest` version. With `history=true` it also carries `versions`, which is every version, newest first:

```json
{
  "namespace": "ValheimModding", "name": "Jotunn", "full_name": "ValheimModding-Jotunn",
  "community": "valheim", "categories": [{"name": "Libraries", "slug": "libraries"}],
  "is_pinned": false, "is_deprecated": false, "has_nsfw_content": false, "donation_link": null,
  "date_created": "...", "date_updated": "...", "total_downloads": 12,
  "package_url": "http://localhost:8080/c/valheim/p/ValheimModding/Jotunn/",
  "latest": {
    "namespace": "ValheimModding", "name": "Jotunn", "version_number": "2.30.3",
    "full_name": "ValheimModding-Jotunn-2.30.3", "description": "...", "website_url": "...",
    "dependencies": ["denikson-BepInExPack_Valheim-5.4.2333"],
    "incompatibilities": [], "load_priority": null,
    "icon_url": ".../icon", "download_url": ".../download", "readme_url": ".../readme",
    "changelog_url": ".../changelog", "file_size": 835744, "downloads": 12, "date_created": "..."
  }
}
```

Lookup resolves a whole profile in one call. Ids are `Owner-Name` (latest) or `Owner-Name-1.2.3`
(that version, returned as `version`):

```sh
curl -X POST http://localhost:8080/api/v2/communities/valheim/packages/lookup \
  -H "Content-Type: application/json" \
  -d '{"ids": ["ValheimModding-Jotunn", "ValheimModding-JsonDotNET-13.0.4", "Nobody-Missing"]}'
# {"results": [{"id": "...", "package": {...}, "version": {...}}, ...], "missing": ["Nobody-Missing"]}
```

### Publishing

A publish needs a token. Either add a `[[publishers]]` entry to the config with a token and the owners (teams) it may
publish for (`"*"` means any owner), or, with accounts on, create an API token on your account page; it publishes for
your teams. Then post a zip as the request body:

```sh
# One package. The owner comes from ?owner=, or from the token when it has a single owner.
curl -X POST "http://localhost:8080/api/v2/communities/valheim/packages?owner=MyTeam" \
  -H "Authorization: Bearer $MODHOST_TOKEN" --data-binary @MyMod.zip

# A bundle: a zip of package zips, plus an optional packages.json (or packages.yaml).
curl -X POST http://localhost:8080/api/v2/communities/valheim/packages \
  -H "Authorization: Bearer $MODHOST_TOKEN" --data-binary @bundle.zip
```

An upload with `manifest.json` at its root is one package. Anything else is a bundle.
- In a bundle, the zips at the root are the packages. Each one gets its owner from its file name
  (`Owner-Name-1.2.3.zip`), then from `?owner=`, then from the token.
- `packages.json` uses the same fields as `packages.yaml`. It is merged into the community's
  `packages.yaml`: fields it gives replace the stored ones, and the rest are kept. The server rewrites the file, so comments in it are lost.
- A bundle that holds only `packages.json` just updates metadata.

A publish is all or nothing. The server answers:
- `401` without a valid token;
- `403` when the token may not publish for an owner, or its account is waiting for approval or disabled;
- `409` when a version already exists (versions cannot be replaced);
- `413` when the upload is larger than `max_upload_mb`;
- `422` with an error per file when something is invalid.

On success it answers `201` with `{"published": [versions], "metadata_updated": ["Owner-Name"]}`. The packages are listed at once.

## Accounts and uploads

Accounts are off until the config turns on a sign-in method. Without one the site has no sign-in link and only
`[[publishers]]` tokens can publish, as before.

```toml
signups = "approval"        # anyone can sign up and waits for an admin; or "invite": only invite links create accounts
admins = ["steam:76561198000000000", "email:me@example.com"]

[auth.steam]                # each [auth.*] section turns that method on; enabled = false turns it off again

[auth.discord]
client_id = "123456789012345678"
client_secret = "..."       # or MODHOST_DISCORD_CLIENT_SECRET

[auth.github]
client_id = "Iv1...."
client_secret = "..."       # or MODHOST_GITHUB_CLIENT_SECRET

[auth.password]             # needs [email], so forgotten passwords can be reset

[email]
smtp_url = "smtps://user:password@smtp.example.com:465"   # or MODHOST_SMTP_URL
from = "Mod Host <mods@example.com>"
```

**Setting up each method.** Sign-in only works when `public_url` is the address people open in their browser.
- **Steam** needs nothing registered. An optional `api_key` (a [Steam Web API key](https://steamcommunity.com/dev/apikey),
  or `MODHOST_STEAM_API_KEY`) shows Steam names; without it new accounts are named like `Steam_user_5678`, after the
  end of the SteamID.
- **Discord:** create an application in the [Discord developer portal](https://discord.com/developers/applications). Under
  OAuth2, add the redirect `{public_url}/auth/discord/callback` and copy the client id and secret.
- **GitHub:** create an OAuth app under Settings → Developer settings → [OAuth Apps](https://github.com/settings/developers)
  with the callback URL `{public_url}/auth/github/callback`, then copy the client id and generate a secret.
- **Email and password:** sign-up sends a confirmation link (valid 24 hours), and the account cannot sign in until it is
  opened. "Forgot your password?" sends a single-use reset link (valid 1 hour) and signs the account out everywhere.
  Failed sign-ins are limited to 10 per account and per client in 15 minutes, and emails to 3 per address.
  Behind a reverse proxy, set `behind_proxy = true` so these limits use the client's address from `X-Forwarded-For`.

**Who can upload.** A new account starts out waiting. It can sign in and see its account page, but cannot create teams,
tokens or uploads until an admin approves it on `/admin/`. An invite link, which an admin creates on `/admin/`, works once
for 7 days and creates an approved account in either mode. In `invite` mode, signing up without one is refused.

**Admins** are listed by sign-in identity: `steam:<SteamID64>`, `discord:<user id>`, `github:<user id>` or
`email:<address>` (counted once the address is confirmed). Your account page shows your identities to copy from.
Admins are always approved.

**Teams.** A team's name is the owner in `Owner-Name-1.2.3`, so members can publish packages with that owner.
Any approved user can create a team, and team owners add members by username. A name that matches an owner already on the
server (a package or a `[[publishers]]` owner) is reserved. Only an admin can create that team and give it to someone,
which is how existing packages get a team that can update them.

**Uploading.** `/c/{community}/upload/` takes a zip (one package, or a bundle as for the API) for one of your teams.
For scripts, create an API token on your account page: it starts with `mh_`, is shown once, and works with the publish API
for your teams until you revoke it. Versions go live at once.

**Moderation.** Team members and admins can deprecate or undeprecate a package on its page, which updates
`packages.yaml`. Admins can remove a version: its zip moves to `<data_dir>/removed/<community>/`, from where it can be
put back by hand. On `/admin/` admins also disable accounts (which signs them out and revokes their tokens), create teams
for users, and see the last 50 uploads.

**Data.** Accounts, sessions, teams, tokens and the upload log are in `<data_dir>/modhost.db` (SQLite). Back it up with
the server stopped, or with `sqlite3 modhost.db ".backup backup.db"` while it runs. Sessions, API tokens, invites and
email links are stored only as SHA-256 hashes, and passwords as Argon2id hashes. Sign-in cookies are `HttpOnly` and
`SameSite=Lax`, and `Secure` when `public_url` is https. Every form carries a per-session token and must come from
`public_url`'s origin.

## Pages

| Page | Contents |
| --- | --- |
| `/` | the Strata buttons, the communities and the URLs to add them to a mod manager |
| `/c/{community}/` | the Strata buttons, packages with search, category filter, sort, paging, and the skipped files |
| `/c/{community}/p/{owner}/{name}/` | the README, linked dependencies, incompatibilities, load priority, the changelog and every version with download links |
| `/signin/`, `/signup/`, `/forgot/` | signing in, creating a password account, resetting a password |
| `/account/` | username, sign-in methods, email and password, teams and API tokens |
| `/teams/{name}/` | a team's members and packages |
| `/upload/`, `/c/{community}/upload/` | uploading a package |
| `/admin/` | accounts, invites, teams and recent uploads (admins only) |
| `/strata/` | Strata's downloads, and how to add the server to Strata by hand |

README and changelog markdown comes from uploaded packages, so it is sanitized before rendering.

## Docker

```sh
docker build -t modhost .
docker run -d --name modhost -p 8080:8080 \
  -v /srv/mods/packages:/packages -v /srv/mods/data:/data \
  -e MODHOST_PUBLIC_URL=https://mods.example.com \
  modhost
```

To use a config file, mount it at `/config/modhost.toml`. The image runs as user 10001. On Linux,
give it write access to the mounted folders (for publishing, download counts and the accounts database), or start it
with `--user $(id -u):$(id -g)`. Pass sign-in secrets as `-e MODHOST_DISCORD_CLIENT_SECRET=...` and the like rather than
writing them into the mounted config.

### Docker Compose

[examples/compose](examples/compose) is a ready-to-run setup with a Valheim community:

```
examples/compose/
  compose.yaml                 builds the image, serves on port 8080, keeps download counts and accounts in a named volume
  modhost.toml                 the Valheim community: name, wiki link, categories; sign-in settings commented out
  .env.example                 sign-in secrets; copy it to .env
  packages/valheim/
    packages.yaml              categories and pinning for packages in the folder
```

```sh
cd examples/compose
docker compose up -d --build
```

Copy package zips into `packages/valheim/`, named like `ValheimModding-Jotunn-2.30.3.zip`. They are listed
within 30 seconds at http://localhost:8080/c/valheim/. The Valheim listing URL for Strata is
`http://localhost:8080/c/valheim/api/v1/package-listing-index/`.

To add another community, create its folder next to `valheim`; it is listed on the next scan. For a display
name and categories, also add a `[[communities]]` entry to `modhost.toml` and run `docker compose restart`. For other machines,
set `MODHOST_PUBLIC_URL` in `compose.yaml` to the HTTPS address in front of the server.

To let people sign in and upload, uncomment the `[auth.*]` sections you want in `modhost.toml` and add yourself to
`admins`. Put the secrets in `.env` (copy `.env.example`; git ignores `.env`) and run `docker compose up -d`.

### On the internet

[deploy](deploy) runs the server publicly from a home network. Caddy sits in front with a Let's Encrypt
certificate obtained through Cloudflare DNS, and an updater keeps the Cloudflare DNS records on the network's
public address. Its [README](deploy/README.md) lists the one-time steps in Cloudflare and on the router.

## Add it to Strata

The home page and the Valheim community page start with two buttons:

- **Add Mod Source to Strata** opens `strata://add-source?url={public_url}&community=valheim&name={site_name}`.
  Strata asks once, then adds the server to its Valheim mod sources, or says it has it already. Strata takes mods from
  servers only for Valheim so far, so other communities don't show this button.
- **Download Strata Modmanager** links straight to the Windows installer of Strata's latest GitHub release. Without a
  release it leads to `/strata/`, which says Strata isn't available for download yet. `/strata/` also lists the Linux
  downloads and how to add the server by hand.

The server asks GitHub for the latest release of the repository named in `[strata]` once an hour, and keeps the answer
in `<data_dir>/strata-release.json` so a restart offers it at once:

```toml
[strata]
github_repo = "MidnightsFX/Steam_ModManager"
```

Without `github_repo` it never calls GitHub. It calls without a token, so it sees only public releases (not drafts or
pre-releases), and GitHub allows 60 calls an hour per address; unchanged answers don't count. Strata's release workflow
names its files `strata_<version>_x64-setup.exe`, `_amd64.AppImage` and `_amd64.deb`, and the buttons pick them by
those endings.

To add the server by hand, or to another Thunderstore client, use a custom source with:

- **Listing URL:** `{public_url}/c/{community}/api/v1/package-listing-index/`, for example
  `http://localhost:8080/c/valheim/api/v1/package-listing-index/`. If the index cannot be read,
  the app falls back to `{public_url}/c/{community}/api/v1/package/`.
- **API base:** `{public_url}`. READMEs, changelogs, categories, incompatibilities and load priority
  come from `/api/v2`. This server has none of Thunderstore's `/api/experimental` endpoints.

Each community's card on the home page shows these URLs.

The app allows plain `http://` only for `localhost` and `127.0.0.1`. For use from other machines, put
the server behind HTTPS. For example, with Caddy (and `public_url = "https://mods.example.com"`):

```
mods.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

## Development

```sh
cargo test      # unit tests, offline; Steam, Discord, GitHub and mail are replaced by local stand-ins
cargo clippy --all-targets
```

`tests/fixtures/thunderstore_v1_sample.json` holds three packages from a real Thunderstore Valheim
chunk, fetched once. The v1 shape test checks the listing's key order and JSON types against it.
