# Packages

## The packages folder

```
packages/
  valheim/                          one folder per community (a-z, 0-9, -)
    ValheimModding-Jotunn-2.30.3.zip
    MyTeam-MyMod-1.0.0.zip
    packages.yaml                   optional listing metadata
  lethal-company/
    ...
```

Every folder is a community, with or without an entry in the config. An entry under `communities` adds a display
name, links, a category list, a `default_owner` and a `steam_app_id` for the game's art (see
[strata-mod-host.example.yaml](../strata-mod-host.example.yaml) and [Game art](configuration.md#game-art)).

## Package zips

Each zip is one mod package. At its root it has:

- `manifest.json`;
- `icon.png`, a 256×256 PNG;
- `README.md`;
- optionally `CHANGELOG.md`;
- the mod files.

**Owner (team).** A zip named `Owner-Name-1.2.3.zip` gets its owner from the file name. The name and version in the
file name must match the manifest. Any other file name uses the community's `default_owner` from the config. Without
one, the zip is skipped.

**manifest.json** is checked:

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

`incompatibilities` entries are `Owner-Name` (any version) or `Owner-Name-1.2.3` (that version). `load_priority` is a
whole number. Its meaning belongs to the mod manager; this server only checks and serves it. Both appear in `/api/v2`
only, so the v1 listing keeps its standard shape.

## packages.yaml

It holds what a zip cannot carry. Every field is optional:

```yaml
MyTeam-MyMod:
  categories: [Tools, Server-side]
  pinned: true
  deprecated: false
  nsfw: false
  donation_link: https://ko-fi.com/myteam
```

Categories listed in the config come first. Any other category a package uses is added to the community.

## Changes and skipped files

Changes are picked up within `rescan_interval_secs` (30 by default). The server polls rather than watching for file
events, because those do not reach Docker bind mounts from Windows hosts or network shares. Only zips whose size or
modification time changed are read again.

A zip that fails a check is skipped. The server logs it and lists it under "Skipped files" on the community's page
with the reason. The same happens to a second zip that gives an Owner-Name-Version already present. A version's
release date is the zip's modification time.
