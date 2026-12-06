#!/usr/bin/env bash
# Redeploy the signaling control plane on the msp-relay VM (GCP e2-micro).
# Proves the bundle against the whole contract matrix, uploads it into a
# private directory, checks it arrived intact, installs it, restarts the
# unit and probes it (liveness AND a store round-trip). If the new build
# fails its probes, the previous bundle is put back. One-time provisioning
# (Node 22, the env file, the unit, the Caddy site) is in README.md,
# "VM deployment".
#
#   services/signaling/deploy/deploy-vm.sh user@host
#
# SSH_HOST=user@host may replace the argument, and SSH_KEY (identity file,
# optional) names the key; both must already work for the VM (authorized
# key, host key in known_hosts). Nothing here touches DNS: a redeploy
# restarts one process on loopback behind Caddy. To roll back, check out
# the previous commit and run this again.
set -euo pipefail
cd "$(dirname "$0")/.."

SSH_HOST="${1:-${SSH_HOST:-}}"
if [ -z "$SSH_HOST" ]; then
  echo "usage: deploy-vm.sh user@host    (or: SSH_HOST=user@host deploy-vm.sh)" >&2
  exit 2
fi
SSH=(ssh -o BatchMode=yes -o IdentitiesOnly=yes)
SCP=(scp -o BatchMode=yes -o IdentitiesOnly=yes)
if [ -n "${SSH_KEY:-}" ]; then SSH+=(-i "$SSH_KEY"); SCP+=(-i "$SSH_KEY"); fi

# What the bundle is built from: git reports a non-zero status when the
# tree differs from HEAD, which is worth knowing before it is production.
echo "source  $(git rev-parse --short HEAD 2>/dev/null || echo unknown)$(git diff --quiet 2>/dev/null && git diff --cached --quiet 2>/dev/null || echo ' (with uncommitted changes)')"

# The whole contract matrix against dist/standalone.cjs — the artifact that
# ships — through the production runner. Builds the bundle; fails on a tree
# that drifted from pnpm-lock.yaml.
node --import tsx scripts/contract-headless.mjs --target bundle

SHA=$(sha256sum dist/standalone.cjs | cut -d' ' -f1)
echo "local   $SHA"
# /tmp is world-writable: the upload goes into a directory only this login
# can read, and is installed only once verified to be intact.
REMOTE_DIR=$("${SSH[@]}" "$SSH_HOST" 'umask 077 && mktemp -d /tmp/signaling-deploy.XXXXXX')
"${SCP[@]}" dist/standalone.cjs "$SSH_HOST:$REMOTE_DIR/standalone.cjs"
"${SSH[@]}" "$SSH_HOST" bash -s -- "$SHA" "$REMOTE_DIR" <<'REMOTE'
set -euo pipefail
sha=$1
dir=$2
echo "$sha  $dir/standalone.cjs" | sha256sum -c -

# Liveness alone proves little: /api/health never touches the store. An
# unknown bearer must come back from the store as 401; 503
# store_unavailable means the bundle cannot reach it.
healthy() {
  local code
  for _ in $(seq 1 30); do
    if curl -fsS -m 2 -o /dev/null http://127.0.0.1:38016/api/health 2>/dev/null; then
      code=$(curl -sS -m 12 -o /dev/null -w '%{http_code}' \
        -H 'Authorization: Bearer deploy-probe-not-a-token' \
        'http://127.0.0.1:38016/api/chat?device=0123456789abcdef' 2>/dev/null) || true
      [ "$code" = "401" ]
      return
    fi
    sleep 0.5
  done
  return 1
}

# The running bundle is the rollback for the one about to replace it.
if [ -f /opt/signaling/standalone.cjs ]; then
  sudo cp -a /opt/signaling/standalone.cjs /opt/signaling/standalone.cjs.prev
fi
sudo install -o root -g root -m 0644 "$dir/standalone.cjs" /opt/signaling/standalone.cjs
rm -rf "$dir"
sudo systemctl restart signaling

if healthy; then
  echo "signaling is up on the new bundle"
  exit 0
fi

echo "the new bundle failed its probes; putting the previous one back" >&2
sudo journalctl -u signaling -n 20 --no-pager >&2
if sudo test -f /opt/signaling/standalone.cjs.prev; then
  sudo mv -f /opt/signaling/standalone.cjs.prev /opt/signaling/standalone.cjs
  sudo systemctl restart signaling
  if healthy; then
    echo "previous bundle restored and healthy" >&2
  else
    echo "THE PREVIOUS BUNDLE IS NOT HEALTHY EITHER: signaling is down" >&2
  fi
else
  echo "no previous bundle to restore: signaling is down" >&2
fi
exit 1
REMOTE
