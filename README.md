# SMUX

**SYSTEM MONITORING UNIVERSAL X-TION**

SMUX is a lightweight, self-hosted monitoring dashboard for a single Linux server. It shows CPU and memory usage, root filesystem usage, download and upload rates, and system uptime. The dashboard offers 15-minute and one-hour charts.

SMUX ships as a single Rust binary with embedded web assets. It reads metrics from `/proc` and runs `df` every five seconds. It keeps up to 720 samples in memory and starts a new history on restart. Network totals include all non-loopback interfaces. Bridges and virtual interfaces can count the same traffic more than once.

## Run on Linux

Install Rust 1.70 or newer and make sure `df` is available at `/usr/bin/df`.

```sh
cargo test --locked
cargo build --release --locked
./target/release/smux
```

Open `http://127.0.0.1:8080`. To use a different port, start SMUX with `SMUX_BIND=127.0.0.1:8081`. The `/healthz` endpoint checks that the HTTP server responds, and `/api/samples` returns the sample history as JSON.

## Run as a systemd service

```sh
sudo install -m 0755 target/release/smux /usr/local/bin/smux
sudo install -m 0644 deploy/smux.service /etc/systemd/system/smux.service
sudo systemctl daemon-reload
sudo systemctl enable --now smux
sudo systemctl status smux
curl -fsS http://127.0.0.1:8080/healthz
```

For private access from another machine, open an SSH tunnel and visit `http://127.0.0.1:8080` in your local browser.

```sh
ssh -N -L 8080:127.0.0.1:8080 USER@SERVER
```

For access through a domain, point a reverse proxy at `127.0.0.1:8080` and enable HTTPS and authentication on every route. SMUX binds to loopback and relies on the SSH tunnel or reverse proxy for authentication.

## References

- [Beszel](https://github.com/henrygd/beszel) for lightweight monitoring and historical metrics
- [Komari](https://github.com/komari-monitor/komari) for an easy-to-scan server overview
- [Nezha](https://github.com/nezhahq/nezha) for self-hosted monitoring
