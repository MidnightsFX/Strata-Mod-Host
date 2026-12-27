# Running and configuring

```sh
strata-mod-host                                         # reads ./strata-mod-host.yaml if it exists
strata-mod-host --config path/to/strata-mod-host.yaml
```

Strata Mod Host works in the folder it starts in. The Windows installer's Start menu entry starts it in the install
folder, `%LOCALAPPDATA%\Programs\Strata Mod Host`. With no config it serves `./packages` on 127.0.0.1:8080 and keeps
download counts and the accounts database in `./data`. To change settings, copy
[strata-mod-host.example.yaml](../strata-mod-host.example.yaml) to `strata-mod-host.yaml`; it lists every setting with
its default.

## Environment variables

| Variable | Overrides |
| --- | --- |
| `STRATA_MOD_HOST_CONFIG` | the config file's path |
| `STRATA_MOD_HOST_BIND_ADDRESS`, `STRATA_MOD_HOST_PORT` | `bind_address`, `port` |
| `STRATA_MOD_HOST_PUBLIC_URL` | `public_url` |
| `STRATA_MOD_HOST_PACKAGES_DIR`, `STRATA_MOD_HOST_DATA_DIR` | `packages_dir`, `data_dir` |
| `STRATA_MOD_HOST_STEAM_API_KEY`, `STRATA_MOD_HOST_DISCORD_CLIENT_SECRET`, `STRATA_MOD_HOST_GITHUB_CLIENT_SECRET`, `STRATA_MOD_HOST_SMTP_URL` | the secrets of sections the config has (see [Accounts and uploads](accounts.md)) |

## public_url

Every URL in the listing (downloads, icons, chunks) is absolute and built from `public_url`, and sign-in only works
when it is the address people open in their browser. Set it to the address clients use, for example
`https://mods.example.com`. It defaults to `http://localhost:<port>`.

## Documentation link

Every page links to the [API docs](api.md) at the top right. To link somewhere else, such as your own copy of the docs,
set `docs_url`; `docs_url: ""` removes the link.

## The site's pages

| Page | Contents |
| --- | --- |
| `/` | the Strata buttons, and each community as its game's cover art with package, download and modpack counts |
| `/c/{community}/` | the game's art and the Strata buttons, packages as cards with search, category filter, sort and paging, the URLs to add the community to a mod manager, and the skipped files. A community without packages leads to its modpacks |
| `/c/{community}/p/{owner}/{name}/` | the README, changelog and versions with download links in tabs, beside the download button, numbers, linked dependencies, incompatibilities and load priority |
| `/c/{community}/modpacks/` | the community's modpacks, with their icons |
| `/c/{community}/modpacks/{owner}/{name}/` | a modpack's icon and README, its mods with links to where they come from, its load order, the game version it is made for, its settings files, the changes of each revision, and a **Subscribe in Strata** button where Strata follows the community's modpacks |
| `/signin/`, `/signup/`, `/forgot/` | signing in, creating a password account, resetting a password |
| `/account/` | username, sign-in methods, email and password, teams and API tokens |
| `/teams/{name}/` | a team's members and packages |
| `/upload/`, `/c/{community}/upload/` | uploading a package |
| `/admin/` | accounts, invites, teams and recent uploads (admins only) |
| `/strata/` | Strata's downloads, and how to add the server to Strata by hand |

README and changelog markdown comes from uploaded packages, so it is sanitized before rendering.

## Modpacks

Every community takes [modpacks](api.md#modpacks). What a modpack may hold depends on the game, and the server knows
what Strata uses for each game it manages: Valheim, Conan Exiles, RimWorld, Minecraft, V Rising, Hades II, Skyrim,
Skyrim Special Edition and Grounded 2 (see the table in the [API docs](api.md#definitions)). Another game gets
Thunderstore-style and Nexus mods with settings under `BepInEx/config/`. A community's entry can change this:

```yaml
communities:
  - identifier: my-game
    packages: true              # serve packages from packages/my-game; defaults to whether that folder exists
    strata_modpacks: true       # Strata follows this community's modpacks: a Subscribe button, and format 2 pushes
    mod_kinds: [thunderstore, nexus, custom]   # also hexium, workshop, curseforge, modrinth, official
    config_dirs: [BepInEx/config/]              # folders, from the game's profile, whose settings modpacks share
    nexus_domain: mygame        # nexusmods.com/<domain>/mods/<id>, for links to Nexus mods
```

`strata_modpacks` is on for the games above and off for any other. Format 1 modpacks can hold only
Thunderstore-style, Nexus and custom mods, so a community whose `mod_kinds` include another kind takes only format 2,
and only with `strata_modpacks` on.

### Modpacks-only communities

Conan Exiles, RimWorld, Minecraft, Skyrim and Grounded 2 mods come from the Steam Workshop, Modrinth, CurseForge or
Nexus Mods, not from mod servers. A community entry with no folder under `packages/` holds only modpacks:

```yaml
communities:
  - identifier: conan-exiles
  - identifier: minecraft
```

Such a community has no package listing (the v1 API answers 404), no upload form and no Add to Strata button; its
page leads to its modpacks, and publishing a package to it is refused. `packages: false` does the same for a
community that has a folder.

## Game art

Community pages show the game's cover and banner art from Steam. The server downloads each image once, keeps it in
`data_dir/art/` and serves it itself, so visitors' browsers never contact Steam. Valheim, Conan Exiles, RimWorld,
V Rising, Hades II, Skyrim, Skyrim Special Edition, Grounded 2, Lethal Company, Risk of Rain 2, Dyson Sphere Program,
H3VR, GTFO, Content Warning, R.E.P.O., Inscryption and Subnautica are known by their usual community id. For another
game, set its Steam app id (the number in its store page's URL):

```yaml
communities:
  - identifier: my-game
    name: My Game
    steam_app_id: 1234560
```

The server looks for each image at Steam's classic address first. Newer games keep their art only at an address
that Steam's store API names, so for an image missing there the server asks the store API, which needs no key. A
community without art shows its initial instead. A failed download is tried again after six hours.
