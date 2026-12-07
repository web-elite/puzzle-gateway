# Deployment

Two supported shapes. Both bind the gateway to loopback (directly or through a
published port) and expect a TLS reverse proxy for remote access.

## Docker

```bash
PUZZLE_MASTER_KEY="$(head -c 32 /dev/urandom | base64)" \
  docker compose -f deployments/docker/docker-compose.yml up --build
```

The image builds the dashboard and the release binary in separate stages and runs
as an unprivileged user. Data and the key live in the `puzzle-data` volume.

The bootstrap admin key is printed **once** to the container log:

```bash
docker compose -f deployments/docker/docker-compose.yml logs gateway | head -20
```

## systemd

1. Build: `cargo build --release --locked -p puzzle-server` and `cd frontend && bun install --frozen-lockfile && bun run build`.
2. Install the binary to `/usr/local/bin/puzzle-server`.
3. Copy `frontend/dist` to `/usr/share/puzzle-gateway/web`.
4. Create `/var/lib/puzzle-gateway`, owned by the `puzzle` user.
5. Put the environment in `/etc/puzzle-gateway/puzzle-gateway.env` (mode `0600`).
6. Install `deployments/systemd/puzzle-gateway.service`, then
   `systemctl enable --now puzzle-gateway`.

The unit sets `ProtectSystem=strict` with the data directory as the only writable
path, `NoNewPrivileges`, and a restricted address-family set.

## Reverse proxy notes

- Terminate TLS at the proxy; the gateway itself speaks HTTP.
- Keep the upstream on `127.0.0.1` and proxy `location /` to it.
- Do not add CORS origins you do not control.
- SSE must not be buffered: disable proxy buffering for `/v1/` (nginx:
  `proxy_buffering off;`, or `X-Accel-Buffering: no`).

## Backups

Back up `data/puzzle.db` and `data/master.key` together. The database alone is
useless for credentials, and the key alone is useless without the database.
