# Add a server to SMUX

Copy **one** of the blocks below to add a new server to your SMUX fleet. The
new server shows up on the dashboard (`https://smux.space`) within a few seconds
and keeps itself up to date automatically.

> ⚠️ **Replace `YOUR_INGEST_TOKEN`** with the real token before using these blocks.
> Find it in `/etc/smux/hub.env` on the hub (`SMUX_INGEST_TOKEN=…`). It is a secret
> that lets a machine send metrics to your hub, so keep it out of public places and
> share it only with servers you control. Rotate it by editing `/etc/smux/hub.env`
> and running `systemctl restart smux`.

---

## Option A — paste this to an AI agent (Claude Code, etc.) running on the new server

The agent must have **root** on the target Linux server.

```text
Install the SMUX monitoring agent on THIS server and connect it to my hub.

Hub:   https://smux.space
Token: YOUR_INGEST_TOKEN

Steps:
1. Confirm this is a systemd-based Linux host on x86_64 with curl and sha256sum
   available. If something is missing, install it with the system package
   manager before continuing.
2. Download and run the official installer, passing the hub URL and token:

     curl -fsS https://smux.space/agent/install.sh \
       | SMUX_HUB_URL=https://smux.space \
         SMUX_TOKEN=YOUR_INGEST_TOKEN \
         sh

   (Optionally set SMUX_NODE=<name> before `sh` to label this server; the
   default is the machine hostname.)
3. Verify the agent is running:  systemctl is-active smux-agent
   and that auto-update is armed:  systemctl is-active smux-agent-update.timer
4. Report the node name you used and the output of `journalctl -u smux-agent -n 20`.

Do not open any public ports. The agent only makes outbound HTTPS requests to
the hub. Do not change anything else on the server.
```

---

## Option B — run it yourself (one command, as root)

```sh
curl -fsS https://smux.space/agent/install.sh \
  | SMUX_HUB_URL=https://smux.space \
    SMUX_TOKEN=YOUR_INGEST_TOKEN \
    sh
```

Give the server a custom name instead of its hostname:

```sh
curl -fsS https://smux.space/agent/install.sh \
  | SMUX_HUB_URL=https://smux.space \
    SMUX_TOKEN=YOUR_INGEST_TOKEN \
    SMUX_NODE=web-1 sh
```

---

## What the installer does

- Downloads the SMUX binary from the hub (`/agent/smux`) and verifies its
  SHA-256 against the hub manifest.
- Writes config to `/etc/smux/agent.env` (mode `0600`).
- Installs and starts `smux-agent.service` — samples CPU, memory, disk, network
  and uptime every 5s and pushes them to the hub over HTTPS. **No inbound ports.**
- Installs `smux-agent-update.timer` — hourly, it compares its binary's SHA-256
  to the hub's. When they differ (i.e. you updated the hub), it downloads the new
  binary, verifies it, and restarts the agent. **The whole fleet tracks the hub.**

## Requirements on the target server

- Linux with **systemd**, **x86_64** (same architecture as the hub binary).
- `curl` and `sha256sum` (coreutils). Outbound HTTPS to the hub.
- Root (the installer writes systemd units).

## Managing a server

```sh
systemctl status smux-agent          # health
journalctl -u smux-agent -n 50       # logs
systemctl restart smux-agent         # restart
# Remove an agent:
systemctl disable --now smux-agent smux-agent-update.timer
rm -f /usr/local/bin/smux /usr/local/bin/smux-agent-update \
      /etc/systemd/system/smux-agent*.{service,timer} /etc/smux/agent.env
systemctl daemon-reload
```

A removed/stopped agent keeps showing on the dashboard as **offline** until the
hub restarts (history is in memory). That is intentional — a server going dark is
information.

## Updating the whole fleet

Update the hub, and every agent follows within the hour:

```sh
# on the hub (smux.space):
cd /opt/smux-src && git pull        # or re-upload new source
cargo build --release --locked
sudo install -m 0755 target/release/smux /usr/local/bin/smux
sudo systemctl restart smux         # hub now serves the new binary + manifest
```
