# Mod managers

## Strata buttons

The home page and the Valheim community page start with two buttons:

- **Add to Strata Modmanager** opens `strata://add-source?url={public_url}&community=valheim&name={site_name}`. Strata asks once,
  then adds the server to its Valheim mod sources, or says it has it already. Strata takes mods from servers only for
  Valheim so far, so other communities don't show this button.
- **Download Strata Modmanager** links straight to the Windows installer of Strata's latest GitHub release. Without a
  release it leads to `/strata/`, which says Strata isn't available for download yet. `/strata/` also lists the Linux
  downloads and how to add the server by hand.

The server asks GitHub for the latest release of the repository named in `strata` once an hour, and keeps the answer
in `<data_dir>/strata-release.json` so a restart offers it at once:

```yaml
strata:
  github_repo: MidnightsFX/Steam_ModManager
```

Without `github_repo` it never calls GitHub. It calls without a token, so it sees only public releases (not drafts or
pre-releases), and GitHub allows 60 calls an hour per address; unchanged answers don't count. Strata's release workflow
names its files `strata_<version>_x64-setup.exe`, `_amd64.AppImage` and `_amd64.deb`, and the buttons pick them by
those endings.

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
