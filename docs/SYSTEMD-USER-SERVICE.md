# Switchboard User Service

Switchboard can run as a user-level `systemd` service so the local web UI is
always available at:

```text
http://127.0.0.1:7373/
```

This service is intentionally localhost-only. It does not enable LAN mode and it
does not install a root/system service.

## Service Contract

The sample unit lives at:

```text
packaging/systemd/user/switchboard.service
```

It runs:

```bash
/home/mpfeifer/.local/bin/switchboard \
  --db /home/mpfeifer/projects/switchboard/.switchboard/switchboard.sqlite \
  serve \
  --bind 127.0.0.1:7373
```

Important choices:

- `WorkingDirectory=/home/mpfeifer/projects/switchboard`
- absolute installed binary path
- absolute database path
- fixed localhost bind
- `Restart=on-failure`
- logs go to the user journal

The absolute database path avoids accidentally creating an empty `.switchboard`
database from whatever directory the command was launched in.

## Install For This User

Build and install the binary first:

```bash
cd /home/mpfeifer/projects/switchboard
cargo build --release --offline
install -m 755 target/release/switchboard /home/mpfeifer/.local/bin/switchboard
```

Install and start the user service:

```bash
mkdir -p ~/.config/systemd/user
cp packaging/systemd/user/switchboard.service ~/.config/systemd/user/switchboard.service
systemctl --user daemon-reload
systemctl --user enable --now switchboard
```

Check status:

```bash
systemctl --user status switchboard
```

Verify it will be started for future user sessions:

```bash
systemctl --user is-enabled switchboard
```

On machines where Switchboard should start before the first graphical login,
enable lingering for the user:

```bash
loginctl enable-linger "$USER"
```

For normal desktop use, an enabled user service restarts after the user logs in
following a full PC restart.

Follow logs:

```bash
journalctl --user -u switchboard -f
```

Stop or disable:

```bash
systemctl --user stop switchboard
systemctl --user disable switchboard
```

## Smoke Test

```bash
acurl get http://127.0.0.1:7373/health --format compact-json
acurl get http://127.0.0.1:7373/rooms --extract body[0].id
```

The health response should report:

```json
{
  "status": "ok",
  "bind_mode": "local",
  "db_path": "/home/mpfeifer/projects/switchboard/.switchboard/switchboard.sqlite"
}
```

## Troubleshooting

If the service fails because port `7373` is already in use, stop the other
Switchboard process rather than changing ports. The bookmarked URL should stay
stable.

```bash
ss -ltnp | rg ':7373'
```

If the UI opens but looks empty, check which room is selected. `ops` may have no
events while rooms like `a2a`, `project.atlas`, or `project.sentinel` contain
history.

After installing a new Switchboard binary, restart the service and run the suite
health check:

```bash
systemctl --user restart switchboard
/home/mpfeifer/projects/switchboard/scripts/suite-health.sh
```
