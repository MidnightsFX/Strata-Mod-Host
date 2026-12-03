# The stock image lacks both modules: Cloudflare DNS challenges, because HTTP and TLS-ALPN
# challenges cannot reach Caddy through Cloudflare's proxy, and Cloudflare's address ranges, so
# only Cloudflare can tell Caddy who the visitor is.
FROM caddy:2.11-builder AS build
RUN xcaddy build \
    --with github.com/caddy-dns/cloudflare \
    --with github.com/WeidiDeng/caddy-cloudflare-ip

FROM caddy:2.11
COPY --from=build /usr/bin/caddy /usr/bin/caddy
