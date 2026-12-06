#!/usr/bin/env bash
# Finishes the signaling cut-over on the msp-relay VM. Run on the VM AFTER
# the DNS record is flipped (README.md, "DNS and cut-over"):
#
#   vercel dns update rec_81d50dde3c4c218af4e0013e --value 136.67.243.194
#
# Waits until the name resolves here (plus one more TTL, for Let's Encrypt's
# own resolvers), then adds the Caddy site block, validates, reloads Caddy and
# waits for the certificate. Exits 1 without touching Caddy if the name does
# not resolve here within TIMEOUT seconds (default 180). Safe to run again.
set -euo pipefail

NAME=signaling.deepflux.space
IP=136.67.243.194
SITE="${SITE:-/tmp/Caddyfile.site}"
CADDYFILE=/etc/caddy/Caddyfile
BACKUP=/etc/caddy/Caddyfile.bak-before-signaling

test -s "$SITE" || { echo "missing site block: $SITE" >&2; exit 1; }

end=$((SECONDS + ${TIMEOUT:-180}))
until getent ahostsv4 "$NAME" | grep -q "^$IP "; do
  if [ "$SECONDS" -ge "$end" ]; then
    echo "$NAME does not resolve to $IP yet: flip the DNS record first" >&2
    exit 1
  fi
  sleep 5
done
echo "$NAME resolves here; waiting one more TTL for the rest of the internet"
sleep 70

if sudo grep -q "^$NAME " "$CADDYFILE"; then
  echo "site block already present"
else
  sudo cp -a "$CADDYFILE" "$BACKUP"
  { printf '\n'; cat "$SITE"; } | sudo tee -a "$CADDYFILE" >/dev/null
  # An invalid Caddyfile must not outlive this script: Caddy would fail to
  # start after the next reboot.
  if ! sudo caddy validate --config "$CADDYFILE" --adapter caddyfile; then
    sudo cp -a "$BACKUP" "$CADDYFILE"
    echo "the new Caddyfile did not validate; the previous one is back" >&2
    exit 1
  fi
  echo "site block added; previous Caddyfile kept at $BACKUP"
fi
sudo systemctl reload caddy

for _ in $(seq 1 45); do
  code=$(curl -sS -m 5 -o /dev/null -w '%{http_code}' \
    --resolve "$NAME:443:127.0.0.1" "https://$NAME/api/health" 2>/dev/null || true)
  if [ "$code" = "200" ]; then
    echo "https://$NAME answers through Caddy (health 200)"
    exit 0
  fi
  sleep 2
done
echo "no certificate yet. Caddy's last lines about $NAME:" >&2
sudo journalctl -u caddy --since '-5min' --no-pager -o cat | grep -i "$NAME" | tail -5 >&2 || true
exit 1
