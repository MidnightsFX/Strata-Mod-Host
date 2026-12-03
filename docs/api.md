# Strata Mod Host API

A Strata Mod Host server has two APIs:

- **The mod manager listing (v1)** at `/c/{community}/api/v1/`. [Strata](https://github.com/MidnightsFX/Strata-ModManager),
  r2modman and other mod managers install from it.
- **The server's own API (v2)** at `/api/v2/`. It looks up exact packages and versions, many at once if needed, and
  serves READMEs, changelogs, incompatibilities and load priority. It is also how packages are published.

The examples use `https://mods.example.com` as the server. Every URL in a response is absolute and starts with the
server's configured `public_url`.

- [Conventions](#conventions)
- [Mod manager listing (v1)](#mod-manager-listing-v1)
- [API v2](#api-v2)
  - [Objects](#objects)
  - [Communities](#communities)
  - [Packages](#packages)
  - [Lookup](#lookup)
  - [Versions, files and downloads](#versions-files-and-downloads)
- [Publishing](#publishing)
  - [Tokens](#tokens)
  - [Checking a token](#checking-a-token)
  - [Package zips](#package-zips)
  - [Bundles and metadata](#bundles-and-metadata)
  - [Responses](#responses)
- [Modpacks](#modpacks)
  - [Definitions](#definitions)
  - [Reading modpacks](#reading-modpacks)
  - [Pushing a revision](#pushing-a-revision)
  - [Config files](#config-files)
  - [Signing Strata in](#signing-strata-in)

## Conventions

**Names.** A community id uses `a-z`, `0-9` and `-` (`valheim`). An owner (team) and a package name use letters,
digits and `_`. A version is three whole numbers, `1.2.3`. A package id is `Owner-Name` and a version id is
`Owner-Name-1.2.3`. Names in paths are case-sensitive.

**Dates.** v2 dates look like `2026-12-01T21:21:54.000000Z`; v1 dates keep the listing's usual form,
`2026-12-01T21:21:54.000000+00:00`. A version's release date is when its zip was last modified on the server.

**Errors.** A v2 error is JSON with a matching status code:

```json
{"error": "valheim has no package Team-Nope"}
```

A publish error can also list problems per file (see [Responses](#responses)). An unknown path under `/api/` answers
`404` with `{"error": "no such endpoint"}`. The v1 listing answers an unknown community with
`404 {"detail": "Not found."}`, the form mod managers expect.

**Authentication.** Only publishing and [checking a token](#checking-a-token) need a token. Everything else is public.

**Browsers.** The server sends no CORS headers, so a script on another website cannot read the API from a browser.

## Mod manager listing (v1)

| Endpoint | Response |
| --- | --- |
| `GET /c/{community}/api/v1/package-listing-index/` | gzipped JSON array of absolute chunk URLs |
| `GET /c/{community}/api/v1/package-listing-chunk/{hash}/` | gzipped JSON array of packages |
| `GET /c/{community}/api/v1/package/` | every package as one plain JSON array |

These work the way mod managers expect:

- The gzip responses are raw gzip bytes sent as `application/octet-stream`, with no `Content-Encoding`. Decompress
  the body yourself.
- Packages come pinned first, then most recently updated. Each package's versions come newest first.
- All three send `Last-Modified` and answer `If-Modified-Since` with `304 Not Modified`.
- Chunk URLs are content-addressed, so a chunk never changes and is sent with `Cache-Control: immutable`. A rebuild
  keeps the previous chunks reachable, so a client that read the old index still gets its chunks.
- A chunk holds up to `listing_chunk_size` packages (1000 by default).
- The paths end in `/`. A `GET` without it is redirected to the path with it.

```sh
curl -s https://mods.example.com/c/valheim/api/v1/package-listing-index/ | gunzip
# ["https://mods.example.com/c/valheim/api/v1/package-listing-chunk/5f0c.../"]
curl -s https://mods.example.com/c/valheim/api/v1/package-listing-chunk/5f0c.../ | gunzip
```

A package in the listing has the standard v1 shape, with its keys in the standard order:

```json
{
  "name": "Jotunn",
  "full_name": "ValheimModding-Jotunn",
  "owner": "ValheimModding",
  "package_url": "https://mods.example.com/c/valheim/p/ValheimModding/Jotunn/",
  "donation_link": null,
  "date_created": "2026-11-28T09:12:40.000000+00:00",
  "date_updated": "2026-12-01T21:21:54.000000+00:00",
  "uuid4": "8f3e6c2a-91d4-4b7e-a1c3-5d2f0e9b7a64",
  "rating_score": 0,
  "is_pinned": false,
  "is_deprecated": false,
  "has_nsfw_content": false,
  "categories": ["Libraries"],
  "versions": [
    {
      "name": "Jotunn",
      "full_name": "ValheimModding-Jotunn-2.30.3",
      "description": "Jötunn, the Valheim Library.",
      "icon": "https://mods.example.com/api/v2/communities/valheim/packages/ValheimModding/Jotunn/2.30.3/icon",
      "version_number": "2.30.3",
      "dependencies": ["denikson-BepInExPack_Valheim-5.4.2333"],
      "download_url": "https://mods.example.com/api/v2/communities/valheim/packages/ValheimModding/Jotunn/2.30.3/download",
      "downloads": 12,
      "date_created": "2026-12-01T21:21:54.000000+00:00",
      "website_url": "https://github.com/Valheim-Modding/Jotunn",
      "is_active": true,
      "uuid4": "0b6d2e4f-7a1c-4e93-8d5b-2c9f1a3e6b70",
      "file_size": 835744
    }
  ]
}
```

Specific to this server:

- `uuid4` is derived from the community and the package or version name, so it stays the same across restarts.
- `rating_score` is always `0` and `is_active` is always `true`.
- `categories` holds category names. Their slugs are in v2.
- Incompatibilities and load priority are only in v2, so the v1 shape stays standard.
- There are no `/api/experimental` endpoints.

## API v2

All paths start with `/api/v2`. Responses are JSON unless noted.

### Objects

**Community**

| Field | Type | Meaning |
| --- | --- | --- |
| `identifier` | string | the community id, as in the paths |
| `name` | string | display name |
| `discord_url`, `wiki_url` | string or null | links from the server's config |
| `package_count` | number | packages in the community |
| `categories` | array | `{"name", "slug", "package_count"}`; configured categories first, then any others packages use |
| `listing_url` | string | the v1 listing index, for mod managers |
| `packages_url` | string | this community's package list in v2 |

**Package**

| Field | Type | Meaning |
| --- | --- | --- |
| `namespace` | string | the owner (team) |
| `name` | string | the package name |
| `full_name` | string | `Owner-Name` |
| `community` | string | the community id |
| `categories` | array | `{"name", "slug"}` |
| `is_pinned`, `is_deprecated`, `has_nsfw_content` | boolean | from the community's `packages.yaml` |
| `donation_link` | string or null | from `packages.yaml` |
| `date_created` | string | release date of the oldest version |
| `date_updated` | string | release date of the newest version |
| `total_downloads` | number | downloads of every version |
| `package_url` | string | the package's page on the site |
| `latest` | Version | the newest version |
| `versions` | array of Version | every version, newest first; only with `history=true` |

**Version**

| Field | Type | Meaning |
| --- | --- | --- |
| `namespace`, `name` | string | owner and package name |
| `version_number` | string | `1.2.3` |
| `full_name` | string | `Owner-Name-1.2.3` |
| `description`, `website_url` | string | from `manifest.json`; `website_url` may be empty |
| `dependencies` | array of string | `Owner-Name-1.2.3` entries |
| `incompatibilities` | array of string | `Owner-Name` (any version) or `Owner-Name-1.2.3` (that version) |
| `load_priority` | number or null | a whole number; its meaning belongs to the mod manager |
| `icon_url`, `download_url`, `readme_url` | string | the version's files |
| `changelog_url` | string or null | null when the version has no `CHANGELOG.md` |
| `file_size` | number | size of the zip in bytes |
| `downloads` | number | downloads of this version |
| `date_created` | string | the release date |

A package with `history=true`, shortened:

```json
{
  "namespace": "ValheimModding", "name": "Jotunn", "full_name": "ValheimModding-Jotunn",
  "community": "valheim", "categories": [{"name": "Libraries", "slug": "libraries"}],
  "is_pinned": false, "is_deprecated": false, "has_nsfw_content": false, "donation_link": null,
  "date_created": "2026-11-28T09:12:40.000000Z", "date_updated": "2026-12-01T21:21:54.000000Z",
  "total_downloads": 12,
  "package_url": "https://mods.example.com/c/valheim/p/ValheimModding/Jotunn/",
  "latest": {
    "namespace": "ValheimModding", "name": "Jotunn", "version_number": "2.30.3",
    "full_name": "ValheimModding-Jotunn-2.30.3", "description": "Jötunn, the Valheim Library.",
    "website_url": "https://github.com/Valheim-Modding/Jotunn",
    "dependencies": ["denikson-BepInExPack_Valheim-5.4.2333"],
    "incompatibilities": [], "load_priority": null,
    "icon_url": "https://mods.example.com/api/v2/communities/valheim/packages/ValheimModding/Jotunn/2.30.3/icon",
    "download_url": "https://mods.example.com/api/v2/communities/valheim/packages/ValheimModding/Jotunn/2.30.3/download",
    "readme_url": "https://mods.example.com/api/v2/communities/valheim/packages/ValheimModding/Jotunn/2.30.3/readme",
    "changelog_url": "https://mods.example.com/api/v2/communities/valheim/packages/ValheimModding/Jotunn/2.30.3/changelog",
    "file_size": 835744, "downloads": 12, "date_created": "2026-12-01T21:21:54.000000Z"
  },
  "versions": [{"version_number": "2.30.3", "...": "..."}, {"version_number": "2.30.2", "...": "..."}]
}
```

### Communities

`GET /api/v2/communities` returns every community:

```json
{"communities": [{"identifier": "valheim", "name": "Valheim", "package_count": 42, "...": "..."}]}
```

`GET /api/v2/communities/{community}` returns one Community, or `404`.

### Packages

`GET /api/v2/communities/{community}/packages` returns a page of packages:

| Parameter | Default | Meaning |
| --- | --- | --- |
| `q` | | case-insensitive text found in `Owner-Name` or the latest description |
| `category` | | a category slug; an unknown slug matches nothing |
| `sort` | `updated` | `updated` (pinned first, then most recently updated), `created` (newest package first), `name` (A to Z) or `downloads` (most first) |
| `page` | `1` | page number, from 1 |
| `per_page` | `50` | 1 to 500 |
| `history` | `false` | `true` adds `versions` to each package |

```sh
curl "https://mods.example.com/api/v2/communities/valheim/packages?q=jotunn&sort=downloads"
```

```json
{"community": "valheim", "total": 1, "page": 1, "per_page": 50, "packages": [{"full_name": "ValheimModding-Jotunn", "...": "..."}]}
```

A page past the end has an empty `packages`. A parameter that cannot be read answers `400`.

`GET /api/v2/communities/{community}/packages/{owner}/{name}` returns one Package; add `?history=true` for every
version.

### Lookup

`POST /api/v2/communities/{community}/packages/lookup` resolves many ids in one call, for example a whole mod profile.
Send JSON (with `Content-Type: application/json`) holding `ids`, up to 1000 of them, and optionally `"history": true`:

```sh
curl -X POST https://mods.example.com/api/v2/communities/valheim/packages/lookup \
  -H "Content-Type: application/json" \
  -d '{"ids": ["ValheimModding-Jotunn", "ValheimModding-JsonDotNET-13.0.4", "Nobody-Missing"]}'
```

```json
{
  "results": [
    {"id": "ValheimModding-Jotunn", "package": {"...": "..."}},
    {"id": "ValheimModding-JsonDotNET-13.0.4", "package": {"...": "..."}, "version": {"version_number": "13.0.4", "...": "..."}}
  ],
  "missing": ["Nobody-Missing"]
}
```

- An `Owner-Name` id returns the package.
- An `Owner-Name-1.2.3` id returns the package and that version as `version`.
- Results keep the order of `ids`. An id whose package or version is not on the server goes into `missing`.
- An id that is neither form, or a body with other fields, answers `400`.

### Versions, files and downloads

Under `/api/v2/communities/{community}/packages/{owner}/{name}/{version}`:

| Endpoint | Response |
| --- | --- |
| `GET …/{version}` | the Version |
| `GET …/{version}/readme` | `README.md` as `text/markdown; charset=utf-8` |
| `GET …/{version}/changelog` | `CHANGELOG.md` as `text/markdown`, or `404` when the version has none |
| `GET …/{version}/icon` | the 256×256 `icon.png`, cached for a day |
| `GET …/{version}/download` | the zip, as `application/zip` with a file name of `Owner-Name-1.2.3.zip` |

`{version}` is the exact version number; there is no `latest` alias. Use the package's `latest.version_number`.

Downloads support `HEAD` and `Range` requests, so they can be resumed. A `GET` counts as a download unless it resumes
part way through the file, and counts show in the API within the server's rescan interval (30 seconds by default).

## Publishing

`POST /api/v2/communities/{community}/packages` publishes one package zip, or a bundle of several with optional
metadata. The zip is the request body itself, not a form upload:

```sh
# One package. The owner comes from ?owner=, or from the token when it publishes for a single owner.
curl -X POST "https://mods.example.com/api/v2/communities/valheim/packages?owner=MyTeam" \
  -H "Authorization: Bearer $STRATA_MOD_HOST_TOKEN" --data-binary @MyMod.zip

# A bundle: a zip of package zips, plus an optional packages.json (or packages.yaml).
curl -X POST https://mods.example.com/api/v2/communities/valheim/packages \
  -H "Authorization: Bearer $STRATA_MOD_HOST_TOKEN" --data-binary @bundle.zip
```

- A publish is all or nothing: either every package and the metadata are written, or nothing is.
- Published versions cannot be replaced or changed. To fix one, publish a new version number.
- New versions are listed as soon as the request answers.
- The largest upload is the server's `max_upload_mb` (512 MiB by default).
- The community must already exist on the server, as a configured community or a folder.

### Tokens

Send `Authorization: Bearer <token>`. A token comes from one of two places:

- **The server's config.** An admin adds a `publishers` entry with a token and the owners it may publish for; `"*"`
  means any owner.
- **Your account.** When the server has accounts, create a token under "API tokens" on your account page (`/account/`).
  It starts with `mh_`, is shown once, and publishes for the teams you belong to until you revoke it. Your account must
  be approved by an admin first.

A token Strata gets by [signing in](#signing-strata-in) may only push modpacks; publishing packages with it answers
`403` with `this token may only publish modpacks`.

### Checking a token

`GET /api/v2/current-user` says which teams a token may publish under, without publishing anything. It checks the
token exactly as a publish does, and changes nothing on the server: asking does not count as using the token.

```sh
curl https://mods.example.com/api/v2/current-user -H "Authorization: Bearer $STRATA_MOD_HOST_TOKEN"
```

```json
{"kind": "user", "name": "alice", "teams": [{"name": "Alpha"}, {"name": "Beta"}], "any_team": false}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `kind` | string | `user` for an account's `mh_` token, `publisher` for a `publishers` token from the config |
| `name` | string | the account's username, or the `publishers` entry's name |
| `teams` | array | `{"name"}` for each owner a publish with this token accepts: the account's teams A to Z, or the publisher's owners in config order |
| `any_team` | boolean | `true` for a `publishers` token with `"*"`, which may publish for any owner; `teams` is then empty |

An account in no team answers `200` with an empty `teams`: the token is valid, but publishes nothing until the account
joins a team.

| Status | When |
| --- | --- |
| `200` | the token can publish, for the owners above |
| `401` | no token, or one the server does not know |
| `403` | the token's account is waiting for an admin's approval or disabled; `error` says which |

An account waiting for approval answers `403`, as a publish does, rather than `200` with no teams: the question is
whether a publish would be accepted, and `200` would say the token works.

### Package zips

A package zip has at its root:

- `manifest.json`;
- `icon.png`, a 256×256 PNG;
- `README.md`, UTF-8 text;
- optionally `CHANGELOG.md`, UTF-8 text;
- the mod files.

`manifest.json` has these fields:

| Field | Rule |
| --- | --- |
| `name` | letters, digits and `_`, at most 128 characters |
| `version_number` | `1.2.3` |
| `website_url` | empty or an http(s) URL |
| `description` | at most 250 characters |
| `dependencies` | a list of `Owner-Name-1.2.3`, which may be empty |
| `incompatibilities` | optional; a list of `Owner-Name` or `Owner-Name-1.2.3` |
| `load_priority` | optional; a whole number |

A package may not list itself in `dependencies` or `incompatibilities`, or list one package twice.

**The owner** of a package is the team in `Owner-Name-1.2.3`. It comes from the first of these that applies:

1. In a bundle, a file name like `Owner-Name-1.2.3.zip`. Its name and version must match `manifest.json`.
2. The `owner` query parameter.
3. The token, when it publishes for exactly one owner.

The token must be allowed to publish for that owner.

### Bundles and metadata

An upload with `manifest.json` at its root is one package. Anything else is a bundle:

- The `.zip` files at the bundle's root are the packages. Folders and other files are ignored.
- An optional `packages.json` or `packages.yaml` at the root sets listing metadata, keyed by `Owner-Name`.
- A bundle that holds only `packages.json` just updates metadata.

```json
{
  "MyTeam-MyMod": {
    "categories": ["Tools", "Server-side"],
    "pinned": true,
    "deprecated": false,
    "nsfw": false,
    "donation_link": "https://ko-fi.com/myteam"
  }
}
```

Every field is optional. The metadata is merged into the community's `packages.yaml`: fields it gives replace the
stored ones, and the rest are kept. The token must be allowed to publish for each owner it names.

### Responses

On success the server answers `201 Created` with the published versions and the packages whose metadata changed:

```json
{
  "published": [{"full_name": "MyTeam-MyMod-1.0.0", "version_number": "1.0.0", "...": "..."}],
  "metadata_updated": ["MyTeam-MyMod"]
}
```

`published` holds Version objects. Otherwise:

| Status | When |
| --- | --- |
| `400` | the body is empty or could not be read |
| `401` | no token, or one the server does not know |
| `403` | the token may not publish for an owner, or its account is waiting for approval or disabled |
| `404` | the community does not exist |
| `409` | a version already exists, or the server's own `packages.yaml` is invalid |
| `413` | the upload is larger than `max_upload_mb` |
| `422` | a package or the metadata is invalid |

`403`, `409` and `422` can list the problem with each file:

```json
{
  "error": "the upload is not valid",
  "files": [
    {"file": "MyTeam-Broken-1.0.0.zip", "error": "icon.png is 512x512; it must be 256x256"},
    {"file": "packages.json", "error": "\"MyMod\" is not an Owner-Name package id"}
  ]
}
```

`file` is the entry's name inside a bundle, `upload` for a single package, or `packages metadata`.

## Modpacks

A modpack is a numbered series of revisions of one **definition**: the mods of a profile, each at an exact version and
from a named source, and the profile's settings files. A revision holds references, not mod files, so a pack can list
mods from this server, another mod server, or a source every client knows. Strata turns a profile into a modpack, pushes a
new revision whenever the author changes that profile, and keeps subscribers' profiles in step: mods a new revision
adds are installed, mods it drops are removed, and settings the subscriber changed themselves are kept unless the
author changed the same setting.

Modpacks belong to an owner (a team), like packages, and live in a community. The site lists them at
`/c/{community}/modpacks/`, with a page per modpack showing its mods, settings files and the changes of each revision.

### Definitions

```json
{
  "format": 1,
  "community": "valheim",
  "sources": [
    {"id": "our-mods", "name": "Our Mods",
     "listing_url": "https://mods.example.com/c/valheim/api/v1/package-listing-index/",
     "api_base": "https://mods.example.com"}
  ],
  "mods": [
    {"source": "thunderstore", "name": "denikson-BepInExPack_Valheim", "version": "5.4.2202", "enabled": true},
    {"source": "our-mods", "name": "MyTeam-MyMod", "version": "1.0.0", "enabled": false},
    {"source": "nexus", "name": "BetterUI", "display_name": "Better UI", "version": "2.1",
     "mod_id": 189, "file_id": 4511, "enabled": true}
  ],
  "config": [
    {"path": "BepInEx/config/randyknapp.mods.epicloot.cfg", "sha256": "9f2c…", "size": 18342}
  ]
}
```

| Field | Meaning |
| --- | --- |
| `format` | `1` |
| `community` | the community the pack is pushed to |
| `sources` | mod sources other than `thunderstore`, `hexium` and `nexus`, which every client knows. `id` (`a-z`, `0-9`, `-`) only names the source inside this definition; clients recognise it by `listing_url`. URLs are https, or plain http for this server or `localhost` |
| `mods[].source` | `thunderstore`, `hexium`, `nexus`, or an id from `sources` |
| `mods[].name` | `Owner-Name`; for `nexus`, the folder the mod installs into |
| `mods[].version` | the exact version (for `nexus`, the file's version text) |
| `mods[].enabled` | whether the mod is switched on |
| `mods[].mod_id`, `file_id` | `nexus` only: the mod and the exact file |
| `mods[].display_name` | optional, shown instead of `name` |
| `config[].path` | under `BepInEx/config/`, with `/`, ending in `.cfg`, `.yml`, `.yaml`, `.json`, `.txt` or `.ini` |
| `config[].sha256`, `size` | the file's content, stored once under that hash (see [Config files](#config-files)) |

A definition holds at most 1000 mods (each once: by name, or a `nexus` mod by `mod_id`) and 2000 settings files of at
most 8 MiB each and 64 MiB together. Unknown fields are refused, so a definition is stored exactly as it was checked.

### Reading modpacks

| Request | Answer |
| --- | --- |
| `GET /api/v2/communities/{community}/modpacks` | `{community, total, page, per_page, modpacks: [Modpack]}`. Query: `q` (owner, name or description), `sort` (`updated`, `created` or `name`), `page`, `per_page` (at most 100) |
| `GET /api/v2/communities/{community}/modpacks/{owner}/{name}` | a Modpack, plus `latest`: `{revision, date_created, created_by, changelog}`. This is what subscribers poll |
| `GET …/modpacks/{owner}/{name}/revisions` | `{total, revisions: [{revision, date_created, created_by, changelog}]}`, newest first; `page`, `per_page` |
| `GET …/modpacks/{owner}/{name}/revisions/{revision}` | `{revision, date_created, created_by, changelog, community, owner, name, definition}` |

A Modpack is:

```json
{
  "community": "valheim", "owner": "MyTeam", "name": "CozyBuilds", "description": "Building, without the grind",
  "date_created": "2026-12-01T21:21:54.000000Z", "date_updated": "2026-12-02T08:10:00.000000Z",
  "latest_revision": 7,
  "page_url": "https://mods.example.com/c/valheim/modpacks/MyTeam/CozyBuilds/",
  "revisions_url": "https://mods.example.com/api/v2/communities/valheim/modpacks/MyTeam/CozyBuilds/revisions"
}
```

Owner and name match without regard to case.

### Pushing a revision

```sh
curl -X POST https://mods.example.com/api/v2/communities/valheim/modpacks/MyTeam/CozyBuilds/revisions \
  -H "Authorization: Bearer $STRATA_MOD_HOST_TOKEN" -H "Content-Type: application/json" \
  -d '{"base_revision": 6, "definition": {...}, "changelog": "Adds Plant Everything", "description": "Building, without the grind"}'
```

| Field | Meaning |
| --- | --- |
| `base_revision` | the revision the new one was made from; `null` creates the modpack with revision 1 |
| `definition` | the new [definition](#definitions) |
| `changelog` | optional markdown, at most 10,000 characters |
| `description` | optional, one line of at most 250 characters; replaces the modpack's description |

The token must be allowed to publish for the owner, as for packages; owner and name use letters, digits and `_`.

| Status | When |
| --- | --- |
| `201` | stored: `{"revision": 7, "page_url": "…"}` |
| `400` | the definition, changelog or description is invalid; `error` says what |
| `401`, `403` | as for [publishing](#responses) |
| `404` | the community does not exist, or `base_revision` names a modpack that does not |
| `409` | someone pushed since `base_revision`, or the modpack exists and `base_revision` was `null`: `{"error": "…", "latest": 7}` |
| `422` | the server lacks some settings files: `{"error": "upload these config files first", "missing": ["9f2c…"]}` |

After a `409`, read the latest revision and push again on top of it (or push the same definition with `latest` as the
base to replace what is there).

### Config files

Settings files are stored once by their SHA-256, shared by every revision and modpack that names them.

| Request | Answer |
| --- | --- |
| `PUT /api/v2/blobs/{sha256}` | stores the body (at most 8 MiB) under its hash: `201`, or `200` when it is there already. `400` when the body's SHA-256 is not the name. Needs a token that publishes for at least one owner |
| `GET /api/v2/blobs/{sha256}` | the file, cached forever (`immutable`) |

A push answers `422` with the hashes it lacks; upload those and push again. Files no revision names any more are
removed after a day.

### Signing Strata in

Strata gets a token without anyone copying one:

1. Strata makes a random secret (the verifier) and opens
   `/strata/authorize/?state={random}&challenge={hex sha256 of the verifier}&device={computer name}` in the browser.
2. The person signs in if needed, sees which teams Strata may push modpacks for, and approves.
3. The page opens `strata://auth?server={public_url}&code={code}&state={state}`, and also shows the code to paste.
   A code works once, for five minutes.
4. Strata checks `state` and sends `POST /api/v2/auth/token` with `{"code": "…", "verifier": "…"}`. The answer is
   `{"token": "mh_…", "username": "alice", "teams": [{"name": "Alpha"}]}`; `400` for an unknown, used or expired code
   or a verifier that does not match, `403` for an account waiting for approval or disabled.

The token is listed on the account page as "Strata on {device}", may only push modpacks, and works until it is revoked.
