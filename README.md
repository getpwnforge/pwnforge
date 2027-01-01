# PwnForge

**Forge your wins.**

PwnForge is a collaborative platform for CTF teams and offensive security professionals, built for teams that actually compete, not for organizers. It replaces the usual improvised stack of Notion, Discord, and Google Sheets with a single tool designed around how CTF teams actually work: challenges, writeups, notes, and real-time collaboration in one place.

Self-hostable, and built to scale from a solo player to a full team.

---

## Features

- **Workspaces**: one workspace per CTF or platform, solo or team, with granular permissions
- **Challenges & tags**: system and custom tags, status tracking, assignment, attachments, private notes
- **Writeups**: Markdown split-pane editor, draft or published, per-team visibility
- **Teams & invitations**: expirable invite links, role-based access, multi-workspace membership
- **Real-time collaboration**: WebSocket-backed updates across the team
- **Stats & activity feed**: track solves, progress, and team activity over time

## Tech stack

- **Backend**: Rust, Axum, SeaORM, PostgreSQL, Redis
- **Frontend**: React, TypeScript, Vite, Tailwind CSS, shadcn/ui
- **Infra**: Docker Compose, WebSockets

## Quick start (self-hosting)

The smallest server for the whole stack has **2 GB of memory, 2 processors and 40 GB of disk**, with nothing else running on it. The containers may take 1,152 MiB between them (PostgreSQL 384, Redis 128, the backend 512, the frontend 128). Garage has no limit of its own and adds about 100 MiB; the system and Docker need the rest. The disk counts the 20 GiB that [the files attached to challenges](#the-files-attached-to-challenges) may fill, and no backup.

```bash
git clone https://github.com/getpwnforge/pwnforge.git
cd pwnforge
cp .env.example .env

# Fill in .env before the first start; the comments in the file explain each
# value. At least:
#   - a value of its own, from `openssl rand -hex 32`, for each placeholder
#     secret: POSTGRES_PASSWORD, REDIS_PASSWORD, JWT_SECRET, PWNFORGE_FLAG_KEY
#     and PWNFORGE_S3_SECRET_ACCESS_KEY. The first two go into a URL as they
#     are: keep to letters and digits, as that command does;
#   - PUBLIC_URL and CORS_ORIGIN, both the address the instance is served on,
#     and BACKEND_ENV=production;
#   - EMAIL_BACKEND, EMAIL_FROM and the SMTP_* or RESEND_API_KEY values they
#     need. Without them the stack refuses to start.

# Prepare the host for the bundled object store (COMPOSE_PROFILES=garage, the
# default): docker-compose.yml bind-mounts these two directories, and Garage
# runs as uid 1001, so they must exist and belong to it before the first start.
sudo mkdir -p /data/pwnforge/garage/meta /data/pwnforge/garage/data
sudo chown 1001:1001 /data/pwnforge/garage/meta /data/pwnforge/garage/data

# Garage's own configuration, gitignored because it holds the cluster's admin
# credentials. Put one generated value in rpc_secret and another in
# admin_token:
cp ops/garage/garage.toml.example ops/garage/garage.toml
openssl rand -hex 32   # -> rpc_secret
openssl rand -hex 32   # -> admin_token

docker compose up -d
```

If you bring your own S3 instead, clear `COMPOSE_PROFILES` in `.env` and fill in the `PWNFORGE_S3_*` variables: neither the two directories nor `garage.toml` are needed then.

If you bring your own PostgreSQL (18 or later) instead of the bundled one, point `DATABASE_URL` at it in `docker-compose.override.yml`, and set `log_error_verbosity` to `terse` on it before the first start:

```sql
-- As a superuser, with the name of your database. Applies to new connections.
ALTER DATABASE pwnforge SET log_error_verbosity = 'terse';
```

By default, when PostgreSQL refuses a row, it quotes the row's values in the `DETAIL` line of its own log: `Key (email)=(someone@example.com) already exists.` Your users' addresses would then sit in a log that is often shipped elsewhere, kept longer and read by more people than the database. `terse` drops that line and keeps the message and the constraint's name. The bundled database is already set this way. PwnForge cannot do it for you: PostgreSQL refuses the setting from an ordinary role, the owner of the database included. On a managed service, look for `log_error_verbosity` in the parameters of the instance.

If that server also logs statements (`log_statement`, `log_min_duration_statement` and the like, all off by default and in the bundled database), set `log_parameter_max_length` to `0` the same way. Otherwise it writes the values of each statement it logs: what your users search, what they write in their notes, their addresses.

If you bring your own Redis, point `REDIS_URL` at it in `docker-compose.override.yml`, with its password. **Keep it on a network you trust**, such as the host itself or a private network: PwnForge does not support TLS to Redis, so the password and the data cross that network in clear. An address in `rediss://` is refused at startup. A Redis user of its own, if you give it one, must be allowed to run `PING`.

The account you create on the `/setup` page is the instance's administration account. Create a separate account for everyday use.

### Serve it over HTTPS

The stack serves plain HTTP on `HTTP_PORT`: it does not terminate TLS itself. Put a TLS-terminating reverse proxy in front of it (Caddy, Traefik, Nginx Proxy Manager, a Cloudflare Tunnel...), set `PUBLIC_URL` and `CORS_ORIGIN` to the `https://` address that proxy serves, and tell the stack where that proxy is, as described below.

Do it before opening `/setup`. That page sends the setup token and the administrator's password, and over plain HTTP they cross the network in clear, as every later password and session cookie would. Keep `COOKIE_SECURE=true`: browsers then refuse the session cookies over plain HTTP, so an instance reached without TLS keeps no one signed in rather than exposing their sessions. The backend logs a warning at startup when `PUBLIC_URL` is not an `https://` address.

#### Where the proxy runs

Rate limits, sessions and the audit log all rely on the client's address. The stack takes it from the `X-Forwarded-For` header, and only when the request comes from a proxy it was told about: a visitor who reaches the port directly cannot pass for someone else. Your proxy must set that header itself, which Caddy, Traefik and Nginx Proxy Manager do on their own.

**On the same machine, outside Docker.** Nothing to change: the port is published on `127.0.0.1` only, and what comes through it is believed. Point the proxy at `127.0.0.1:HTTP_PORT`, and pick another `HTTP_PORT` than 80 if the proxy needs that one.

**In Docker.** `127.0.0.1` is out of its reach, so put it on a network it shares with the frontend, with a fixed address, and trust that address:

```bash
docker network create --subnet 172.30.5.0/24 --ip-range 172.30.5.128/25 proxy
```

```bash
# .env
TRUSTED_PROXIES=172.30.5.10
```

```yaml
# docker-compose.override.yml, next to PwnForge's docker-compose.yml
services:
  frontend:
    ports: !reset []
    networks:
      proxy:
        aliases: [pwnforge]
networks:
  proxy:
    external: true
```

```yaml
# The proxy's own compose file
services:
  your-proxy:
    networks:
      proxy:
        ipv4_address: 172.30.5.10
networks:
  proxy:
    external: true
```

The proxy then reaches the site at `http://pwnforge:8080`. `--ip-range` keeps Docker from giving the proxy's address to another container while the proxy is stopped. Trust that address and not the whole network: any container in `TRUSTED_PROXIES` can choose the address it is counted under.

**On another machine.** Set `HTTP_BIND` to the address the proxy reaches this machine at, `TRUSTED_PROXIES` to the proxy's address, and let only the proxy through your firewall. Docker opens the ports it publishes ahead of `ufw`: filter them at your hosting provider or in the `DOCKER-USER` chain.

**Cloudflare, with no proxy of yours in between.** Never put Cloudflare's ranges in `TRUSTED_PROXIES`. All its customers share them, so a request from one of them can come from someone else's account, with an `X-Forwarded-For` of their choice. Use a [Cloudflare Tunnel](https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/) instead: `cloudflared` is then the proxy of one of the first two cases above, and no port is open to the Internet.

Publish the port through `HTTP_BIND` alone, not by rewriting `ports`: the frontend refuses to start when what it trusts is unsafe with the address it is published on, and it only knows about `HTTP_BIND`.

**Do not expose the instance without a proxy**, a trial on your own network aside (`HTTP_BIND=0.0.0.0`). It would serve plain HTTP, everyone who comes by IPv6 would count as a single client, since Docker relays them under one address, and nothing would absorb slow or unfinished requests: the frontend holds few connections, and counts on the proxy in front to pass it complete ones.

#### Nginx Proxy Manager behind Cloudflare

Out of the box, Nginx Proxy Manager takes the client's address from `X-Real-IP`, which a visitor can set, and believes it from Cloudflare and from any private address. Create `/data/nginx/custom/server_proxy.conf`, which it includes in every proxy host:

```nginx
include conf.d/include/ip_ranges.conf;
real_ip_header CF-Connecting-IP;
```

Keep both lines. The second reads the address Cloudflare gives for its visitor, alone in its header. The first trusts it from Cloudflare's and CloudFront's ranges only, which Nginx Proxy Manager keeps up to date: without it, anyone reaching the proxy from a private address, IPv6 visitors relayed by Docker included, can pick their own address. Remove `real_ip_header` from the Advanced tab of your hosts if it is there: nginx refuses it twice. Check that the list was downloaded, since an empty one brings the private addresses back: this must print a number well above zero.

```bash
docker exec your-npm-container grep -c set_real_ip_from /etc/nginx/conf.d/include/ip_ranges.conf
```

Then open ports 80 and 443 to [Cloudflare's ranges](https://www.cloudflare.com/ips/) only, keep the site's DNS record proxied, and do not make PwnForge the proxy's default host. This does not prove that a request went through your own Cloudflare account: [the ranges are shared](https://developers.cloudflare.com/fundamentals/reference/http-headers/), and another customer can set that header in some requests. For that proof, use a Cloudflare Tunnel, or [Authenticated Origin Pulls](https://developers.cloudflare.com/ssl/origin-configuration/authenticated-origin-pull/) with a certificate of your own, not the shared one.

#### Check the address it sees

Open the site from a phone on mobile data, then look at the frontend's log:

```bash
docker compose logs --tail 20 frontend
```

Each line starts with the client's address and ends with `peer=` and the address the connection came from. The first must be the phone's public address, and the second your proxy's. If the first is a private address, one of Cloudflare's or your proxy's, a proxy is missing from the chain: every visitor then shares one set of rate limits. At startup, the same log has a `trusted-proxies:` line with what is trusted.

### If the frontend or the backend does not start

An error naming `net.ipv4.tcp_rmem` or `tcp_wmem` means the host does not let a container set them: kernels before 4.15, or a container on the host's network. Both services set them. Add this to `docker-compose.override.yml`:

```yaml
services:
  frontend:
    sysctls: !reset {}
  backend:
    sysctls: !reset {}
```

The site works the same. What is lost is the bound on the kernel's buffers: many slow clients, or many files sent and downloaded at once, can then push a container past its memory limit and restart it.

If the backend says that Redis refuses the login, the password in `REDIS_URL` is missing or is not the one Redis has. The bundled Redis takes `REDIS_PASSWORD` from `.env` for both: `docker compose up -d` recreates the two containers with it.

In the frontend's log, a line starting with `trusted-proxies:` means `HTTP_BIND` and `TRUSTED_PROXIES` are refused as they are. It gives both values and what to change: see [Where the proxy runs](#where-the-proxy-runs).

### The passwords of an existing installation

**Keep the ones you have: a password that works has nothing to change**, whatever command it came from. `.env.example` once suggested `openssl rand -base64 36` for `REDIS_PASSWORD`. About half of the passwords it gives hold a `/`, which cuts the URL they are put in, and the backend then never started. The others work.

- **`REDIS_PASSWORD`**, if yours holds a `/`: replace it in `.env` with the output of `openssl rand -hex 32`, then run `docker compose up -d`. The bundled Redis reads it at each start and holds nothing to keep.
- **`POSTGRES_PASSWORD` is read once, when the database is created.** Changed in `.env` alone, it locks the backend out. To change it, change it in the database first:

  ```bash
  docker compose exec db sh -c 'psql -U "$POSTGRES_USER" -d "$POSTGRES_DB" -c "\password"'
  ```

  Then put the same one in `.env`, and run `docker compose up -d`.

### Enable Turnstile (optional)

[Cloudflare Turnstile](https://developers.cloudflare.com/turnstile/) adds a bot check to sign-in, registration, password reset requests and the contact form. It is off until you configure it.

1. In the Cloudflare dashboard, create a Turnstile widget for the domain your instance is served on. It gives you a site key and a secret key.
2. Set both in `.env`. They go together: the backend refuses to start with only one of them.

   ```bash
   TURNSTILE_SITE_KEY=your_site_key
   TURNSTILE_SECRET_KEY=your_secret_key
   ```

3. Apply the change with `docker compose up -d`, which recreates the backend with the new values. The frontend reads the site key from the backend, so the published images work as they are.

The backend must be able to reach `challenges.cloudflare.com` over HTTPS. Verification fails closed: if it cannot, every protected form is refused, so an instance without outbound Internet access must leave Turnstile off.

### The flag key

The flag recorded with a solved challenge is encrypted in the database, with a key that is not in it: `PWNFORGE_FLAG_KEY`. Draw it once, before the first start:

```bash
openssl rand -hex 32
```

**Keep a copy of it, away from the database backups.** A password manager will do. A backup and the key together give every flag; a backup alone gives none.

**If you lose it, the flags are lost with it.** Nobody can recover them, and nothing else is affected: challenges, notes, writeups and accounts are not encrypted with it.

The backend refuses to start when the key is not the one the flags in the database are encrypted with, and changes no flag. It names the key it expects by its id, two digits worked out from the key that reveal nothing about it. To see which keys the flags use, even while the backend does not start:

```bash
docker compose run --rm --entrypoint pwnforge-admin backend flags status
```

#### Change the key

No flag is unreadable at any point. Only the restarts interrupt the service, for a few seconds each.

1. In `.env`, move the key in use to `PWNFORGE_FLAG_KEY_PREVIOUS`, and put a new one, from `openssl rand -hex 32`, in `PWNFORGE_FLAG_KEY`. Save the new one where you keep the other.
2. Run `docker compose up -d`. The backend reads the flags with both keys, writes with the new one, and starts moving the old ones to it at once.
3. Wait for this line in `docker compose logs backend`. It comes back every hour, as a reminder:

   ```
   every flag now uses the key 18: PWNFORGE_FLAG_KEY_PREVIOUS can be removed
   ```

4. Empty `PWNFORGE_FLAG_KEY_PREVIOUS` in `.env`, and run `docker compose up -d` again.

Interrupted, the move goes on at the next start. If you remove the former key too early, the backend refuses to start and nothing is lost: put it back and wait for the line. If the logs name a flag that does not open instead, its row is damaged. The others have moved; remove the former key, then erase what is left as below.

**A backup made before the change needs the former key.** Keep it, away from the backups like the other, for as long as you keep one of them. To restore one, put the key of that time in `PWNFORGE_FLAG_KEY`, then change the key again. Conversely, once the former key is destroyed everywhere, no flag can be read from the backups made before the change.

#### If the key is lost

The backend does not start, and its message ends with the command that erases the flags nobody can read any more, here those of the key `b8`:

```bash
docker compose run --rm --entrypoint pwnforge-admin backend flags forget b8
```

It says how many flags and workspaces are concerned, and asks before it erases them, which is permanent. The challenges stay solved. It refuses a key that is configured and still opens its flags. Then run `docker compose up -d` again.

#### See who read a flag

Each time a member reveals a flag, the database keeps who, which challenge, from which address and when, for 90 days:

```bash
docker compose exec backend pwnforge-admin flags reveals --workspace <workspace id>
```

### The files attached to challenges

A member can attach files of up to 50 MiB to a challenge. They are kept as they are sent, in the object store, and every download checks that the member still has access.

**They may be malware.** Challenges often are. PwnForge does not look inside them, and only ever serves them as downloads. If an antivirus runs on the host, exclude Garage's data directory (`/data/pwnforge/garage/data`) from it: a file it moves or cleans is lost to PwnForge. What members download is for their own antivirus.

#### Disk space

Three limits in `.env` bound what the files take: how many on a challenge (50), and how many bytes for a workspace (5 GiB) and for the whole instance (20 GiB). Lowering one deletes nothing.

**Leave a margin on the disk.** In the default setup the files are on the same disk as PostgreSQL, which stops when it is full, and the site with it. Besides the 20 GiB, count the database, the avatars, the images and your backups. A deleted file also takes a while to leave the disk, as Garage reclaims the space later. If the disk is small, lower `PWNFORGE_ATTACHMENTS_INSTANCE_BYTES` before you open the instance.

A quota set on the Garage bucket itself is optional. Keep it above the instance's limit, with room to spare: reached first, it refuses files the instance still counts as fitting.

#### Slow uploads through your proxy

A slow connection can take minutes to send 50 MiB. PwnForge allows for it; your proxy may not. Traefik v3 gives a request 60 seconds, body included, which cuts a 50 MiB file sent at less than 7 Mbit/s. Raise the limit on its HTTPS entry point, here named `websecure`:

```yaml
entryPoints:
  websecure:
    transport:
      respondingTimeouts:
        readTimeout: 15m
```

#### Files and database out of step

The two agree by themselves, crashes included. They part when one is changed without the other: a backup restored on one side, rows deleted by hand, a file removed by an antivirus. To compare them:

```bash
docker compose exec backend pwnforge-admin storage orphans
```

It lists the objects no attachment names, and the attachments whose file is gone. It changes nothing. With `--delete`, it deletes the former for good, after asking, and never the latter. The audit log keeps how much was deleted.

**Do not use `--delete` after restoring an old database backup.** Every file sent since that backup looks like an orphan. Restore the matching files, or a more recent database, instead. Back up both one right after the other, and restore the pair: only what was sent or deleted in between is then out of step.

### Stop, update and restart

`docker compose stop`, `docker compose down` and the recreation `docker compose up -d` does after a `docker compose pull` all send the backend SIGTERM. It then stops accepting connections, answers the requests already under way, and waits for the work they left running: the verification and password reset mails sent after the answer, the files being sent or downloaded, and the cleanup pass if one is running, which finishes its current batch and starts no other. It gives all of it `SHUTDOWN_GRACE_SECS` (25 seconds by default, see `.env.example`), then exits anyway and logs how many tasks it abandoned. Docker waits 30 seconds (`stop_grace_period` in `docker-compose.yml`) before it kills the process, so keep `SHUTDOWN_GRACE_SECS` below that. The logs show each step: the signal received, the number of tasks waited for, and `shutdown complete`.

A stop with no notice is not covered: a crash, `docker kill`, the kernel's out-of-memory killer or a power loss end the process at once. The database stays consistent, as Postgres rolls back any transaction left open, but a mail under way is not sent: whoever was waiting for it asks for a new link. A file under way is to be sent again, and what had arrived of it is cleaned up within two hours.

> **Important**: `docker-compose.yml` is the **production** configuration. It pulls pre-built images from GHCR and does not reflect local source changes. If you're contributing code or want hot-reload, use `docker-compose.dev.yml` instead (see [CONTRIBUTING.md](CONTRIBUTING.md)).

## Self-hosted or cloud

This repository is complete and free to self-host, licensed under the AGPL v3, nothing held back behind a separate build. A managed cloud instance is also available at [pwnforge.app](https://pwnforge.app) if you'd rather not run the infrastructure yourself.

## Documentation

- [Contributing](CONTRIBUTING.md)
- [Security policy](SECURITY.md)

## Contributing

Contributions are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for setup instructions and our DCO-based contribution process (no CLA; pseudonyms accepted, valid email required).

## Contributors

Thanks to everyone who has contributed to PwnForge:

<a href="https://github.com/getpwnforge/pwnforge/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=getpwnforge/pwnforge" alt="Contributors" />
</a>

## Security

Found a vulnerability? Please see [SECURITY.md](SECURITY.md) for responsible disclosure instructions. Do not open a public issue.

## License

PwnForge is licensed under the [GNU AGPL v3](LICENSE).
