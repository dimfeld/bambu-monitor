# Install the Linux server

Use a Linux host that can reach the A1 over the private LAN. Reserve the
printer address. Allow outbound TCP 8883 for status and TCP 6000 for the
camera. The monitor does not need inbound access from the internet. For
push delivery the server also needs DNS, a correct clock, trusted CA
certificates and outbound HTTPS with HTTP/2 to Apple.

## Build and install

Install the current stable Rust toolchain, build tools, CMake, Perl and
the SQLite CLI. On a Debian system with Rust already installed, run these
commands from the repository root.

```sh
sudo apt-get install build-essential cmake perl pkg-config ca-certificates openssl sqlite3
(cd server && cargo build --release --locked)
sudo install -m 0755 server/target/release/bambu-monitor /usr/local/bin/bambu-monitor
```

The executable contains the database migrations and the demo image.
There is no separate database server. Use one daemon per database.

For the first installation, create a service user, a private configuration
directory and a copy of the [example](../deploy/config.example.toml).

```sh
sudo useradd --system --user-group --home-dir /var/lib/bambu-monitor \
  --no-create-home --shell /usr/sbin/nologin bambu-monitor
sudo install -d -o root -g bambu-monitor -m 0750 /etc/bambu-monitor
sudo install -o root -g bambu-monitor -m 0640 deploy/config.example.toml \
  /etc/bambu-monitor/config.toml
```

## Identify the printer

Check the address and serial number on the printer display. Start with the
printer's normal connection mode. See [A1 behavior](printer-protocol.md).
On a trusted LAN, inspect both leaf certificates. Replace the example host.

```sh
HOST=192.168.1.100
for PORT in 8883 6000; do
  printf 'Port %s\n' "$PORT"
  timeout 10 openssl s_client -connect "$HOST:$PORT" -showcerts </dev/null 2>/dev/null |
    openssl x509 -noout -fingerprint -sha256
done
```

This [OpenSSL command](https://docs.openssl.org/3.0/man1/openssl-x509/)
shows what answered at the address. It cannot establish the printer identity
by itself. Check the address and fingerprints through an independent trusted
connection if possible. Do this before you supply the access code.

Edit `/etc/bambu-monitor/config.toml` with `sudoedit`. Set `printer.host`,
`printer.serial`, `printer.name` and `printer.tls_sha256`. Use the 64 hex
digits after the equals sign for port 8883. Colons are optional. If the
camera fingerprint differs, set `camera.tls_sha256` to the value for port
6000. If you cannot verify the camera, set `camera.enabled = false` in
the camera section by changing its `enabled` field.

Only the printer adapter uses pinned TLS. The SHA-256 digest of the complete
DER leaf certificate is the trust anchor. Rustls checks the handshake
signature. The pin replaces the normal CA, host name and validity checks
for these two connections. A replacement certificate requires verification
and a configuration change. Investigate any unexpected change before you
replace a pin. The iPhone and APNs connections use normal HTTPS trust.

## Set credentials

Run these commands once. They create private files without printing either
secret. Type the LAN access code from the printer when prompted. The shell
refuses to overwrite existing credentials.

```sh
sudo bash -c '
  set -eC
  umask 077
  cd /etc/bambu-monitor
  read -r -s -p "A1 LAN access code: " code
  printf "\n"
  test -n "$code"
  printf "%s\n" "$code" > printer-code
  openssl rand -hex 32 > api-token
'
```

Use a private channel to transfer the API token to the phone. Keep the
printer code and any APNs key on the server. The API token grants full
access to status, images, history and device registration. To revoke it,
replace the token file with a new private random value, restart the service
and update the phone. Remove obsolete device registrations separately.

The [unit](../deploy/bambu-monitor.service) uses
[systemd credentials and a state directory](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec).
Use a systemd release with `LoadCredential=` and the `%d` specifier.
The service gets read-only copies of the secrets. It can write to
`/var/lib/bambu-monitor`, which systemd creates with mode 0700. Outside
systemd, set `BAMBU_API_TOKEN_FILE` and `BAMBU_ACCESS_CODE_FILE` to private
files readable by the process, with mode 0600 or 0400. File paths take
precedence over `BAMBU_API_TOKEN` and `BAMBU_ACCESS_CODE`.

## Start the service

```sh
sudo install -m 0644 deploy/bambu-monitor.service /etc/systemd/system/
sudo systemd-analyze verify /etc/systemd/system/bambu-monitor.service
sudo systemctl daemon-reload
sudo systemctl enable --now bambu-monitor
sudo systemctl status bambu-monitor
sudo journalctl -u bambu-monitor -n 40 --no-pager
curl -fsS http://127.0.0.1:8080/healthz
sudo awk '{print "Authorization: Bearer " $0}' /etc/bambu-monitor/api-token |
  curl -fsS --header @- http://127.0.0.1:8080/api/v1/status
```

The server returns `healthy: true` even if the printer is offline. Check
`connection_state`, `last_update_at` and `print` in the second response.
For an authentication failure, check the access code. For no reports, check
the serial number and LAN route. For TLS errors, verify the pin. If
`stale` persists, check the journal for database errors and compare the
report interval with `stale_seconds` (default 90). Test the
[physical printer](printer-protocol.md#hardware-test-procedure) before you
rely on the monitor.

## Give the phone private HTTPS access

The daemon serves plain HTTP. Keep it bound to loopback. Join the phone
and server to the same tailnet. Limit tailnet access to the intended devices.
Enable tailnet HTTPS. Check for an existing Serve configuration first.

```sh
sudo tailscale serve status
```

If the HTTPS root is free, run the following commands. Otherwise use a
separate private HTTPS endpoint for the monitor.

```sh
sudo tailscale serve --bg http://127.0.0.1:8080
sudo tailscale serve status
```

Use the complete HTTPS URL that [Tailscale Serve](https://tailscale.com/docs/reference/tailscale-cli/serve)
prints as the server URL in the app. Test `/healthz` from the phone with
Tailscale active. Do not enable Funnel or forward printer ports.

For an existing private reverse proxy, use a certificate the phone trusts.
Forward the Authorization header, `/api/v1/` and `/healthz`. Disable caching,
compression and response buffering for SSE and MJPEG. Allow long responses
and an idle timeout above 30 seconds. Keep authorization headers, request
bodies and device tokens out of proxy logs.

## Back up, restore and upgrade

The database contains print names, device tokens and pending alerts.
Protect backups like credentials. Run this command while the service is
running. Copy the resulting snapshot to protected backup storage.

```sh
sudo -u bambu-monitor sh -ec '
  umask 077
  cd /var/lib/bambu-monitor
  snapshot="backup-$(date -u +%Y%m%dT%H%M%SZ).sqlite"
  sqlite3 monitor.sqlite ".timeout 5000" ".backup $snapshot"
  sqlite3 "$snapshot" "PRAGMA quick_check"
'
```

Expect `ok`. The [SQLite backup command](https://www.sqlite.org/cli.html)
includes committed data from the write-ahead log. A copy of only the open
database file can omit data. Back up the configuration and keys separately.

To restore, stop the service. Move the existing database and its `-wal`
and `-shm` files, if present, to a separate recovery directory. Verify the
backup with `PRAGMA quick_check`. Install it as `monitor.sqlite` with owner
and group `bambu-monitor` and mode 0600. A backup can contain obsolete
registrations and pending alerts. Check them before you enable APNs again.
Start the service and check the journal, status and history.

For an upgrade, make a backup. Build the new release, stop the service,
install the executable and start the service. Keep the existing configuration
and credentials. Verify the API and history after the migrations run.
