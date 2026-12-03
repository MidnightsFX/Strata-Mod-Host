# Running and configuring

```sh
modhost                                  # reads ./modhost.yaml if it exists
modhost --config path/to/modhost.yaml
```

modhost works in the folder it starts in. The Windows installer's Start menu entry starts it in the install folder,
`%LOCALAPPDATA%\Programs\ModHost`. With no config it serves `./packages` on 127.0.0.1:8080 and keeps download counts
and the accounts database in `./data`. To change settings, copy [modhost.example.yaml](../modhost.example.yaml) to `modhost.yaml`; it lists every
setting with its default.

## Environment variables

| Variable | Overrides |
| --- | --- |
| `MODHOST_CONFIG` | the config file's path |
| `MODHOST_BIND_ADDRESS`, `MODHOST_PORT` | `bind_address`, `port` |
| `MODHOST_PUBLIC_URL` | `public_url` |
| `MODHOST_PACKAGES_DIR`, `MODHOST_DATA_DIR` | `packages_dir`, `data_dir` |
| `MODHOST_STEAM_API_KEY`, `MODHOST_DISCORD_CLIENT_SECRET`, `MODHOST_GITHUB_CLIENT_SECRET`, `MODHOST_SMTP_URL` | the secrets of sections the config has (see [Accounts and uploads](accounts.md)) |

## public_url

Every URL in the listing (downloads, icons, chunks) is absolute and built from `public_url`, and sign-in only works
when it is the address people open in their browser. Set it to the address clients use, for example
`https://mods.example.com`. It defaults to `http://localhost:<port>`.

## Documentation link

Every page links to the [API docs](api.md) at the bottom. To link somewhere else, such as your own copy of the docs,
set `docs_url`; `docs_url: ""` removes the link.

## The site's pages

| Page | Contents |
| --- | --- |
| `/` | the Strata buttons, and each community as its game's cover art with package and download counts |
| `/c/{community}/` | the game's art and the Strata buttons, packages as cards with search, category filter, sort and paging, the URLs to add the community to a mod manager, and the skipped files |
| `/c/{community}/p/{owner}/{name}/` | the README, changelog and versions with download links in tabs, beside the download button, numbers, linked dependencies, incompatibilities and load priority |
| `/signin/`, `/signup/`, `/forgot/` | signing in, creating a password account, resetting a password |
| `/account/` | username, sign-in methods, email and password, teams and API tokens |
| `/teams/{name}/` | a team's members and packages |
| `/upload/`, `/c/{community}/upload/` | uploading a package |
| `/admin/` | accounts, invites, teams and recent uploads (admins only) |
| `/strata/` | Strata's downloads, and how to add the server to Strata by hand |

README and changelog markdown comes from uploaded packages, so it is sanitized before rendering.

## Game art

Community pages show the game's cover and banner art from Steam. The server downloads each image once, keeps it in
`data_dir/art/` and serves it itself, so visitors' browsers never contact Steam. Valheim, Lethal Company, Risk of Rain
2, Dyson Sphere Program, H3VR, GTFO, Content Warning, R.E.P.O., Inscryption, RimWorld and Subnautica are known by their
usual community id. For another game, set its Steam app id (the number in its store page's URL):

```yaml
communities:
  - identifier: my-game
    name: My Game
    steam_app_id: 1234560
```

A community without art shows its initial instead. A failed download is tried again after six hours.
