# Accounts and uploads

Accounts are off until the config turns on a sign-in method. Without one the site has no sign-in link and only
`publishers` tokens from the config can publish.

```yaml
signups: approval           # anyone can sign up and waits for an admin; or invite: only invite links create accounts
admins: ["steam:76561198000000000", "email:me@example.com"]

auth:                       # each method listed turns on, even with nothing under it; enabled: false turns it off again
  steam:

  discord:
    client_id: "123456789012345678"
    client_secret: "..."    # or STRATA_MOD_HOST_DISCORD_CLIENT_SECRET

  github:
    client_id: Iv1....
    client_secret: "..."    # or STRATA_MOD_HOST_GITHUB_CLIENT_SECRET

  password:                 # needs email, so forgotten passwords can be reset

email:
  smtp_url: smtps://user:password@smtp.example.com:465   # or STRATA_MOD_HOST_SMTP_URL
  from: Strata Mod Host <mods@example.com>
```

## Sign-in methods

Sign-in only works when `public_url` is the address people open in their browser.

- **Steam** needs nothing registered. An optional `api_key` (a [Steam Web API key](https://steamcommunity.com/dev/apikey),
  or `STRATA_MOD_HOST_STEAM_API_KEY`) shows Steam names; without it new accounts are named like `Steam_user_5678`,
  after the end of the SteamID.
- **Discord:** create an application in the [Discord developer portal](https://discord.com/developers/applications).
  Under OAuth2, add the redirect `{public_url}/auth/discord/callback` and copy the client id and secret.
- **GitHub:** create an OAuth app under Settings → Developer settings → [OAuth Apps](https://github.com/settings/developers)
  with the callback URL `{public_url}/auth/github/callback`, then copy the client id and generate a secret.
- **Email and password:** sign-up sends a confirmation link (valid 24 hours), and the account cannot sign in until it
  is opened. "Forgot your password?" sends a single-use reset link (valid 1 hour) and signs the account out
  everywhere. Failed sign-ins are limited to 10 per account and per client in 15 minutes, and emails to 3 per address.
  Behind a reverse proxy, set `behind_proxy: true` so these limits use the client's address from `X-Forwarded-For`.

## Who can upload

A new account starts out waiting. It can sign in and see its account page, but cannot create teams, tokens or uploads,
or like packages, until an admin approves it on `/admin/`. An invite link, which an admin creates on `/admin/`, works once for 7 days and
creates an approved account in either mode. In `invite` mode, signing up without one is refused.

**Admins** are listed by sign-in identity: `steam:<SteamID64>`, `discord:<user id>`, `github:<user id>` or
`email:<address>` (counted once the address is confirmed). Your account page shows your identities to copy from.
Admins are always approved.

## Teams

A team's name is the owner in `Owner-Name-1.2.3`, so members can publish packages with that owner. Any approved user
can create a team, and team owners add members by username. A name that matches an owner already on the server (a
package or a `publishers` owner) is reserved. Only an admin can create that team and give it to someone, which is how
existing packages get a team that can update them.

## Uploading

`/c/{community}/upload/` takes a zip (one package, or a [bundle](api.md#bundles-and-metadata)) for one of your teams.
For scripts, create an API token on your account page: it starts with `mh_`, is shown once, and works with the
[publish API](api.md#publishing) for your teams until you revoke it. Versions go live at once. A script can check its
token first with `GET /api/v2/current-user` ([Checking a token](api.md#checking-a-token)).

## Likes

Approved accounts like packages with the button on a package's page, or with any of their tokens through the
[API](api.md#likes), which is how Strata likes them. Everyone sees how many likes a package has: on its page, in the
API, and as the listing's `rating_score`, which r2modman and other mod managers show.

## Moderation

Team members and admins can deprecate or undeprecate a package on its page, which updates `packages.yaml`. Admins can
remove a version: its zip moves to `<data_dir>/removed/<community>/`, from where it can be put back by hand. On
`/admin/` admins also disable accounts (which signs them out and revokes their tokens), create teams for users, and see
the last 50 uploads.

## Data

Accounts, sessions, teams, tokens, likes and the upload log are in `<data_dir>/strata-mod-host.db` (SQLite). Back it up with
the server stopped, or with `sqlite3 strata-mod-host.db ".backup backup.db"` while it runs. Sessions, API tokens,
invites and email links are stored only as SHA-256 hashes, and passwords as Argon2id hashes. Sign-in cookies are
`HttpOnly` and `SameSite=Lax`, and `Secure` when `public_url` is https. Every form carries a per-session token and must come from
`public_url`'s origin.
