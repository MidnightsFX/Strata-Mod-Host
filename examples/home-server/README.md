# Running Strata Mod Host from a home server

This folder runs Strata Mod Host on the internet from a server on a home network, where the public
address can change and the domain's DNS is on Cloudflare. Three containers:

- **strata-mod-host**, the latest release image. It publishes no port. Only Caddy reaches it.
- **caddy** answers on ports 80 and 443 and passes requests on to strata-mod-host. It gets a Let's Encrypt
  certificate for `STRATA_MOD_HOST_DOMAIN` and renews it by itself. It proves it owns the name with a DNS
  record set through the Cloudflare API, so this works while Cloudflare proxies the name, and
  needs no open port to do so.
- **ddns** ([favonia/cloudflare-ddns](https://github.com/favonia/cloudflare-ddns)) checks the
  network's public IPv4 address every 5 minutes and points the A records of `DDNS_DOMAINS` at it.
  It changes only the address, so each record keeps its proxy setting and TTL. A name with no
  record gets a new one, proxied for `STRATA_MOD_HOST_DOMAIN` and DNS-only for the rest. AAAA records are
  left alone.

## Once, in Cloudflare

1. Create an API token under My Profile → API Tokens → Create Token → Custom token, with the
   permissions Zone → Zone → Read and Zone → DNS → Edit, for your zone only.
2. Under SSL/TLS → Overview, set the encryption mode to **Full (strict)**. With Flexible,
   Cloudflare talks plain HTTP to the server, Caddy redirects it to HTTPS, and visitors get a
   redirect loop.
3. Under DNS → Records, keep any name that is not a website on DNS only (grey cloud). Cloudflare's
   proxy carries only web traffic, so a proxied name for game servers would reach no game.
4. On the same page, delete any AAAA record for the names in `DDNS_DOMAINS`. The updater keeps only
   the A records current, so an AAAA record would go stale.
5. Leave Security → Bots → Bot Fight Mode off. It can answer mod managers with a challenge page
   instead of the listing.

## Once, on the router

Forward TCP 443 and TCP 80 to the server's address on the home network. Port 80 only redirects to
HTTPS. Forwarding UDP 443 as well lets browsers that connect directly use HTTP/3.

## On the server

It needs Docker with the compose plugin.

```sh
git clone https://github.com/MidnightsFX/Strata-Mod-Host
cd Strata-Mod-Host/examples/home-server
cp .env.example .env                  # then fill in your names and CLOUDFLARE_API_TOKEN
mkdir -p packages/valheim
sudo chown -R 10001 packages          # the strata-mod-host container's user publishes into it
docker compose up -d --build
```

In `strata-mod-host.yaml`, set the sign-in callback addresses to your name when you turn sign-in on.

To check that it is working:

```sh
docker compose logs ddns              # the detected address and the records it set
docker compose logs caddy | grep "certificate obtained"
curl -I https://mods.example.com/
```

To update Strata Mod Host later: `docker compose pull strata-mod-host`, then `docker compose up -d`.

## Notes

- Cloudflare's proxy refuses requests over 100 MB on the free plan, so the site's upload page takes
  no larger zip: Cloudflare answers with its own error page. Publish a larger one through the API
  [in parts](../../docs/api.md#uploading-in-parts), up to `max_upload_mb` (512 by default).
- A DNS-only name resolves to the public address, so devices on the home network reach it only if
  the router supports NAT loopback.
- Caddy holds ports 80 and 443 on the server. The strata-mod-host container publishes no port, so it
  doesn't clash with anything else on the server that uses 8080.
- Through Cloudflare, Caddy hands Strata Mod Host the visitor's address from `CF-Connecting-IP`, and
  only when the request came from one of Cloudflare's address ranges. With `behind_proxy: true`,
  Strata Mod Host's sign-in limits count per visitor rather than per Cloudflare server.
