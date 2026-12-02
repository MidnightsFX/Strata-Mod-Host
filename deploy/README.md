# Deploying on a home server

This folder runs modhost at `https://strata.arcnxs.com` from a server on the home network
(192.168.1.185), in three containers:

- **modhost**, built from this repository. It publishes no port. Only Caddy reaches it.
- **caddy** answers on ports 80 and 443 and passes requests on to modhost. It gets a Let's Encrypt
  certificate for `MODHOST_DOMAIN` and renews it by itself. It proves it owns the name with a DNS
  record set through the Cloudflare API, so this works while Cloudflare proxies the name.
- **ddns** ([favonia/cloudflare-ddns](https://github.com/favonia/cloudflare-ddns)) checks the
  network's public IPv4 address every 5 minutes and points the A records of `DDNS_DOMAINS`
  (`strata.arcnxs.com` and `nexus.arcnxs.com`, the game servers' name) at it. It changes only the
  address, so each record keeps its proxy setting and TTL. A name with no record gets a new one,
  proxied for `MODHOST_DOMAIN` and DNS-only for the rest. AAAA records are left alone.

## Once, in Cloudflare

1. Create an API token under My Profile → API Tokens → Create Token → Custom token, with the
   permissions Zone → Zone → Read and Zone → DNS → Edit, for the zone `arcnxs.com` only.
2. Under SSL/TLS → Overview, set the encryption mode to **Full (strict)**. With Flexible,
   Cloudflare talks plain HTTP to the server, Caddy redirects it to HTTPS, and visitors get a
   redirect loop.
3. Under DNS → Records, switch `nexus` to DNS only (grey cloud). Proxied, it gives game clients
   Cloudflare's addresses, and Cloudflare carries only web traffic, so no game would connect. The
   updater keeps the setting from then on.
4. On the same page, delete any AAAA record for `strata` or `nexus`. The updater keeps only the A
   records current, so an AAAA record would go stale.
5. Leave Security → Bots → Bot Fight Mode off. It can answer mod managers with a challenge page
   instead of the listing.

## Once, on the router

Forward TCP 443 and TCP 80 to 192.168.1.185. Port 80 only redirects to HTTPS. Forwarding UDP 443
as well lets browsers that connect directly use HTTP/3.

## On the server

It needs Docker with the compose plugin.

```sh
git clone <this repository> steam-modhost
cd steam-modhost/deploy
cp .env.example .env                  # then fill in CLOUDFLARE_API_TOKEN
mkdir -p packages/valheim
sudo chown -R 10001 packages          # the modhost container's user publishes into it
docker compose up -d --build
```

To check that it is working:

```sh
docker compose logs ddns              # the detected address and the records it set
docker compose logs caddy | grep "certificate obtained"
curl -I https://strata.arcnxs.com/
```

To update modhost later: `git pull`, then `docker compose up -d --build`.

## Notes

- Cloudflare's proxy refuses uploads over 100 MB on the free plan, so `modhost.toml` sets
  `max_upload_mb = 100`. For larger uploads, switch `strata` to DNS only as well and raise the
  setting. `nexus` already makes the home address public, so the proxy does not hide it.
- A DNS-only name resolves to the public address, so players on the home network reach the game
  servers through `nexus.arcnxs.com` only if the router supports NAT loopback.
- Caddy holds ports 80 and 443 on this server, and the game servers' ports are untouched. UniFi
  Network uses 8080 and 8443, which is one more reason modhost publishes no port.
- Through Cloudflare, Caddy hands modhost the visitor's address from `CF-Connecting-IP`, and only
  when the request came from one of Cloudflare's address ranges. With `behind_proxy = true`,
  modhost's sign-in limits count per visitor rather than per Cloudflare server.
