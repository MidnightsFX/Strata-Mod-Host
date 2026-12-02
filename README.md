# Steam ModHost

A small self-hosted mod source. Put Thunderstore-format package zips in a folder and `modhost`
serves them:

- **Thunderstore's v1 listing, in its exact shape.** Steam Mod Manager, r2modman and any other
  Thunderstore client can read a community the way they read thunderstore.io or hexium.gg.
- **Its own API (`/api/v2`).** It is community-scoped and has exact package lookups, optional version history,
  READMEs and changelogs, incompatibilities and load priority. It also has a publish endpoint.
- **Browsable pages.** There is a community list, a searchable package list and package pages with the rendered README.

It is a single binary for Windows and Linux, and can also run in Docker.

## Run it

```sh
cargo build --release
./target/release/modhost                       # reads ./modhost.toml if it exists
./target/release/modhost --config path/to/modhost.toml
```

Open http://localhost:8080. With no config it serves `./packages` on 127.0.0.1:8080 and keeps
download counts in `./data`. To change settings, copy [modhost.example.toml](modhost.example.toml) to `modhost.toml`.
Five environment variables override the matching settings: `MODHOST_BIND_ADDRESS`, `MODHOST_PORT`, `MODHOST_PUBLIC_URL`,
`MODHOST_PACKAGES_DIR` and `MODHOST_DATA_DIR`. `MODHOST_CONFIG` names the config file.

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

Add a `[[publishers]]` entry with a token and the owners (teams) it may publish for. `"*"` means any owner.
Then post a zip as the request body:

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
- `403` when the token may not publish for an owner;
- `409` when a version already exists (versions cannot be replaced);
- `413` when the upload is larger than `max_upload_mb`;
- `422` with an error per file when something is invalid.

On success it answers `201` with `{"published": [versions], "metadata_updated": ["Owner-Name"]}`. The packages are listed at once.

## Pages

| Page | Contents |
| --- | --- |
| `/` | communities and the URLs to add them to a mod manager |
| `/c/{community}/` | packages with search, category filter, sort, paging, and the skipped files |
| `/c/{community}/p/{owner}/{name}/` | the README, linked dependencies, incompatibilities, load priority, the changelog and every version with download links |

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
give it write access to the mounted folders (for publishing and download counts), or start it with `--user $(id -u):$(id -g)`.

```yaml
# compose.yaml
services:
  modhost:
    build: .
    ports: ["8080:8080"]
    environment:
      MODHOST_PUBLIC_URL: https://mods.example.com
    volumes:
      - ./packages:/packages
      - ./data:/data
      - ./modhost.toml:/config/modhost.toml:ro
    restart: unless-stopped
```

## Add it to Steam Mod Manager

Add a custom source with:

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
cargo test      # unit tests, offline
cargo clippy --all-targets
```

`tests/fixtures/thunderstore_v1_sample.json` holds three packages from a real Thunderstore Valheim
chunk, fetched once. The v1 shape test checks the listing's key order and JSON types against it.
