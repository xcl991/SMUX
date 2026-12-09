#!/bin/sh
# SMUX agent installer.
#
# Installs the SMUX agent on a Linux server (systemd, x86_64) so it reports
# metrics to a SMUX hub, and sets up hourly auto-update that tracks the hub.
#
# Required environment:
#   SMUX_HUB_URL   e.g. https://smux.space
#   SMUX_TOKEN     the hub ingest token
# Optional:
#   SMUX_NODE      display name for this server (default: hostname)
#
# Usage:
#   curl -fsS https://smux.space/agent/install.sh \
#     | SMUX_HUB_URL=https://smux.space SMUX_TOKEN=xxxxx sh
set -eu

HUB="${SMUX_HUB_URL:?set SMUX_HUB_URL (e.g. https://smux.space)}"
TOKEN="${SMUX_TOKEN:?set SMUX_TOKEN (hub ingest token)}"
NODE="${SMUX_NODE:-$(hostname)}"
HUB="$(printf '%s' "$HUB" | sed 's#/*$##')"   # strip trailing slashes

[ "$(id -u)" = "0" ] || { echo "run as root" >&2; exit 1; }
command -v curl >/dev/null || { echo "curl is required" >&2; exit 1; }
command -v systemctl >/dev/null || { echo "systemd is required" >&2; exit 1; }
command -v sha256sum >/dev/null || { echo "sha256sum is required" >&2; exit 1; }

echo "[smux] installing agent '$NODE' -> $HUB"

# --- binary --------------------------------------------------------------- #
tmp="$(mktemp)"
curl -fsS --max-time 120 -o "$tmp" "$HUB/agent/smux"
want="$(curl -fsS --max-time 20 "$HUB/agent/manifest" | sed -n 's/.*"sha256":"\([0-9a-f]*\)".*/\1/p')"
got="$(sha256sum "$tmp" | awk '{print $1}')"
if [ -n "$want" ] && [ "$want" != "$got" ]; then
  rm -f "$tmp"; echo "[smux] checksum mismatch, aborting" >&2; exit 1
fi
install -m 0755 "$tmp" /usr/local/bin/smux
rm -f "$tmp"

# --- config --------------------------------------------------------------- #
mkdir -p /etc/smux
umask 077
cat > /etc/smux/agent.env <<ENV
SMUX_MODE=agent
SMUX_HUB_URL=$HUB
SMUX_TOKEN=$TOKEN
SMUX_NODE=$NODE
ENV
chmod 0600 /etc/smux/agent.env

# --- agent service -------------------------------------------------------- #
cat > /etc/systemd/system/smux-agent.service <<'UNIT'
[Unit]
Description=SMUX agent
After=network-online.target
Wants=network-online.target

[Service]
EnvironmentFile=/etc/smux/agent.env
ExecStart=/usr/local/bin/smux
DynamicUser=yes
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
Restart=on-failure
RestartSec=5s

[Install]
WantedBy=multi-user.target
UNIT

# --- auto-update script --------------------------------------------------- #
cat > /usr/local/bin/smux-agent-update <<'UPDATE'
#!/bin/sh
set -eu
. /etc/smux/agent.env 2>/dev/null || true
HUB="$(printf '%s' "${SMUX_HUB_URL:-}" | sed 's#/*$##')"
[ -n "$HUB" ] || exit 0
BIN=/usr/local/bin/smux
remote="$(curl -fsS --max-time 20 "$HUB/agent/manifest" | sed -n 's/.*"sha256":"\([0-9a-f]*\)".*/\1/p')"
[ -n "$remote" ] || exit 0
current="$(sha256sum "$BIN" 2>/dev/null | awk '{print $1}')"
[ "$remote" = "$current" ] && exit 0
tmp="$(mktemp)"
curl -fsS --max-time 180 -o "$tmp" "$HUB/agent/smux" || { rm -f "$tmp"; exit 0; }
got="$(sha256sum "$tmp" | awk '{print $1}')"
[ "$got" = "$remote" ] || { rm -f "$tmp"; echo "smux update: checksum mismatch" >&2; exit 1; }
install -m 0755 "$tmp" "$BIN"
rm -f "$tmp"
systemctl restart smux-agent
echo "smux: updated agent to $remote"
UPDATE
chmod 0755 /usr/local/bin/smux-agent-update

# --- auto-update timer ---------------------------------------------------- #
cat > /etc/systemd/system/smux-agent-update.service <<'UNIT'
[Unit]
Description=SMUX agent self-update
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
ExecStart=/usr/local/bin/smux-agent-update
UNIT

cat > /etc/systemd/system/smux-agent-update.timer <<'UNIT'
[Unit]
Description=SMUX agent self-update (hourly)

[Timer]
OnBootSec=5min
OnUnitActiveSec=1h
RandomizedDelaySec=10min
Persistent=true

[Install]
WantedBy=timers.target
UNIT

# --- enable --------------------------------------------------------------- #
systemctl daemon-reload
systemctl enable --now smux-agent.service >/dev/null 2>&1 || systemctl enable --now smux-agent.service
systemctl enable --now smux-agent-update.timer >/dev/null 2>&1 || true

sleep 6
if systemctl is-active --quiet smux-agent; then
  echo "[smux] agent running. Check the hub dashboard for node '$NODE'."
else
  echo "[smux] agent did not start; inspect: journalctl -u smux-agent -n 50" >&2
  exit 1
fi
