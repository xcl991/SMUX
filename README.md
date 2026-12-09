# SMUX

**SYSTEM MONITORING UNIVERSAL X-TION**

SMUX is a lightweight, self-hosted monitoring dashboard for a fleet of Linux
servers. It shows CPU and memory usage, root filesystem usage, download and
upload rates, and uptime for every server, with 15-minute and one-hour charts.

SMUX ships as a single Rust binary with embedded web assets and no third-party
Rust dependencies. It reads metrics from `/proc` and runs `df` every five seconds,
keeps up to 720 samples per server in memory, and starts a new history on restart.
Network totals include all non-loopback interfaces; bridges and virtual interfaces
can count the same traffic more than once.

## Architecture

One binary, two modes (selected by `SMUX_MODE`):

- **hub** — serves the dashboard and API, accepts metrics from agents, and
  distributes its own binary for fleet auto-update. Binds a loopback address only;
  put a TLS reverse proxy in front for remote access.
- **agent** — samples the local machine and pushes to a hub over HTTPS (using the
  system `curl`). Opens no inbound ports.

```
agents ──HTTPS POST /api/ingest (Bearer token)──▶ hub ──▶ dashboard
hub may also monitor its own host (SMUX_SELF_NODE), acting as hub + agent.
```

## Run the hub

Install Rust 1.70+ and make sure `df` is at `/usr/bin/df`.

```sh
cargo test --locked
cargo build --release --locked
SMUX_SELF_NODE=$(hostname) SMUX_INGEST_TOKEN=$(openssl rand -hex 32) ./target/release/smux
```

Open `http://127.0.0.1:8080`. Set `SMUX_BIND=127.0.0.1:8081` to change the port
(loopback only). Endpoints:

| Path | Purpose |
|------|---------|
| `/` | dashboard |
| `/healthz` | liveness |
| `/api/nodes` | all servers + history (JSON) |
| `/api/ingest` | `POST`, `Authorization: Bearer <SMUX_INGEST_TOKEN>` — agent metrics |
| `/agent/manifest` | current binary version + SHA-256 |
| `/agent/smux` | current binary (for agent install + auto-update) |
| `/agent/install.sh` | agent installer script |

### Hub environment

| Variable | Meaning |
|----------|---------|
| `SMUX_MODE` | `hub` (default) or `agent` |
| `SMUX_BIND` | hub listen address (loopback, default `127.0.0.1:8080`) |
| `SMUX_INGEST_TOKEN` | shared bearer token agents must present; unset disables ingest |
| `SMUX_SELF_NODE` | if set, the hub also samples its own host under this name |

## Add a server (agent)

On each server (Linux + systemd + x86_64, with `curl` and `sha256sum`):

```sh
curl -fsS https://YOUR-HUB/agent/install.sh \
  | SMUX_HUB_URL=https://YOUR-HUB SMUX_TOKEN=<ingest-token> sh
```

The installer downloads the SHA-256-verified binary, starts `smux-agent.service`,
and arms `smux-agent-update.timer`. See [`prompts-agent.md`](prompts-agent.md) for a
copy-paste prompt that lets an AI agent install it for you.

## Auto-update

The hub serves its running binary and a SHA-256 manifest. Each agent checks hourly
and self-replaces when the hashes differ, so **updating the hub upgrades the whole
fleet**:

```sh
git pull && cargo build --release --locked
sudo install -m 0755 target/release/smux /usr/local/bin/smux
sudo systemctl restart smux
```

## Run the hub as a service

```sh
sudo install -m 0755 target/release/smux /usr/local/bin/smux
sudo mkdir -p /etc/smux
printf 'SMUX_INGEST_TOKEN=%s\nSMUX_SELF_NODE=%s\n' "$(openssl rand -hex 32)" "$(hostname)" \
  | sudo tee /etc/smux/hub.env >/dev/null
sudo chmod 0600 /etc/smux/hub.env
sudo install -m 0644 deploy/smux.service /etc/systemd/system/smux.service
sudo systemctl daemon-reload
sudo systemctl enable --now smux
curl -fsS http://127.0.0.1:8080/healthz
```

SMUX binds loopback and relies on a reverse proxy (TLS + authentication) for remote
access. An example nginx site and a standalone login gateway live in
[`gateway/`](gateway/).

## References

- [Beszel](https://github.com/henrygd/beszel) for lightweight monitoring and historical metrics
- [Komari](https://github.com/komari-monitor/komari) for an easy-to-scan server overview
- [Nezha](https://github.com/nezhahq/nezha) for self-hosted monitoring
