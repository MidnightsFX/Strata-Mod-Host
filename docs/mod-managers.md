# Mod managers

## Strata buttons

[Strata](https://github.com/MidnightsFX/Strata-ModManager) is a mod manager for Windows and Linux. The home page and
each community's pages start with buttons for it:

- **Add to Strata Modmanager** opens `strata://add-source?url={public_url}&community={community}&name={site_name}`.
  Strata asks once, then adds the server to the game's mod sources, or says it has it already. Strata takes mods from
  servers for Valheim, V Rising and Hades II, so only the home page and those games' communities that serve packages
  show this button. Strata adds the source to the game it has open, so open that game in Strata first.
- **Download Strata Modmanager** links straight to the Windows installer of Strata's
  [latest release](https://github.com/MidnightsFX/Strata-ModManager/releases/latest). Until the server has seen a
  release it leads to `/strata/`, which links to Strata's releases on GitHub. `/strata/` also lists the Linux
  downloads and how to add the server by hand.

The server asks GitHub for the latest release of Strata's repository once an hour, and keeps the answer in
`<data_dir>/strata-release.json` so a restart offers it at once. `github_repo` names another repository, such as a
fork, and `null` stops the lookups:

```yaml
strata:
  github_repo: MidnightsFX/Strata-ModManager   # the default; null never calls GitHub
```

It calls without a token, so it sees only public releases (not drafts or pre-releases), and GitHub allows 60 calls an
hour per address; unchanged answers don't count. Strata's release workflow
names its files `strata_<version>_x64-setup.exe`, `_amd64.AppImage` and `_amd64.deb`, and the buttons pick them by
those endings.

### Subscribing to a modpack

A modpack's page has a **Subscribe in Strata** button in communities whose modpacks Strata follows: Valheim, Conan
Exiles, RimWorld, Minecraft, V Rising, Hades II, Skyrim, Skyrim Special Edition and Grounded 2, or any community with
`strata_modpacks: true`
([Configuration](configuration.md#modpacks)). It opens
`strata://modpack?server={public_url}&community={community}&owner={owner}&name={name}`, with each value URL-encoded,
and Strata offers to make a profile that follows the modpack.

## Adding the server by hand

In Strata, r2modman or another mod manager that reads the v1 listing, add a custom source with:

- **Listing URL:** `{public_url}/c/{community}/api/v1/package-listing-index/`, for example
  `http://localhost:8080/c/valheim/api/v1/package-listing-index/`. If the index cannot be read, the app falls back to
  `{public_url}/c/{community}/api/v1/package/`.
- **API base:** `{public_url}`. READMEs, changelogs, categories, incompatibilities and load priority come from
  `/api/v2` ([API docs](api.md)).

Each community's card on the home page shows these URLs.

## HTTPS

Strata allows plain `http://` only for `localhost` and `127.0.0.1`. For use from other machines, put the server
behind HTTPS. For example, with Caddy (and `public_url: https://mods.example.com`):

```
mods.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

[examples/home-server](../examples/home-server/README.md) does this from a home network, with a certificate obtained
through Cloudflare DNS.
