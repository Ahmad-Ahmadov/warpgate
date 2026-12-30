<p align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/readme/brand-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="warpgate-web/public/assets/brand.svg">
  <img alt="Warpgate" src=".github/readme/brand-dark.svg">
</picture>
</p>

<p align="center">A privileged access gateway for SSH, HTTPS, Kubernetes, MySQL, PostgreSQL, RDP and VNC.</p>

This is a fork of [Warpgate](https://github.com/warp-tech/warpgate), based on version 0.32. Warpgate is a bastion host: people connect to it with their usual clients or in the browser, it signs them in, connects to the target itself and records the session. No client app or agent is needed.

This fork adds finer control over who may use which account, what they may run there, and what is recorded. It is not an official Warpgate release.

> **Status:** under active development and not independently audited. Try it in a test environment before you rely on it.

<p align="center">
<img alt="Diagram: a user connects to Warpgate, which signs them in, audits the session and passes it on to internal servers." src="https://github.com/user-attachments/assets/89be835b-ff96-46df-94c7-ae2d176615e3" />
</p>

## Features

### From Warpgate

* One gateway for all the protocols above, with SSH, RDP and VNC also available in the browser.
* Transparent to clients: not a jump host, and no SSH wrapper.
* Two-factor sign-in (TOTP) and single sign-on (OpenID Connect).
* Brute-force protection with IP blocking and user lockout.
* Session recording with live view and replay, and temporary access tickets.
* Written in Rust, shipped as a single binary.

### Added in this fork

**Access**

* Give a user access to a target **and to a particular account on it**, directly or through access groups.
* Depending on the protocol, an account uses a stored credential, a password typed when connecting, or the user's own directory (LDAP) password.
* Limit access by expiry date or weekly schedule, and require approval before a connection.
* On Windows targets over RDP, Warpgate controls which account a user signs in to and checks the logon the server reports.
* End all of a user's sessions with **Sign out everywhere**.

**Command and query control**

* SSH: allow or deny commands and command patterns, and make file transfer read-only or limit it to certain paths.
* **Restricted shell** for people who may not have a full one: Warpgate's own prompt, with history, Tab completion and `help`. It checks each line before running it, and `cd` moves only into listed directories.
* MySQL and PostgreSQL: read-only access, permitted statement types, permitted databases and denied tables.
* Try a policy in monitor mode before enforcing it, start from a template, and review what was refused.

**Auditing**

* A record of each HTTP session, one line per request: time, method, path, status, duration and size. Query strings, headers and bodies are not recorded. It needs session recording switched on.
* The mouse pointer is shown in remote desktop recordings.

**Connections and interface**

* A sharper remote desktop picture in the browser.
* Web applications that redirect to their own address are kept on the gateway.
* A redesigned web interface with dark and light themes.

### Limits of command control

* Rules apply to what Warpgate can read: single commands, the restricted shell, file transfers and database queries. Typing inside a full interactive shell is **not** filtered, so refuse the full shell to anyone you need to restrict.
* Rules that read commands need a target with a POSIX shell.
* They are a guardrail, not a sandbox. An allowed program can do whatever it is able to do, so give each account on a target only the rights it needs.
* Anyone who can reach a target directly goes around Warpgate. Let targets accept connections only from the gateway.

## Quick start

You need Docker with Compose.

```sh
git clone https://github.com/Ahmad-Ahmadov/warpgate.git
cd warpgate
cp .env.example .env    # set WARPGATE_ADMIN_PASSWORD in it (first run only)
docker compose up
```

This builds the image from the source, runs the first-time setup and starts the gateway.

| Service | Address |
|---|---|
| Admin interface | <https://localhost:8888/@warpgate/admin> |
| User portal | <https://localhost:8888/@warpgate> |
| SSH | `localhost:2222` |
| MySQL | `localhost:33306` |

The certificate is self-signed on the first run, so the browser warns once.

* **Password.** Setup refuses to run without `WARPGATE_ADMIN_PASSWORD`. After the first run you can remove it from `.env`.
* **Linux hosts.** The container runs as user 1000. Create the data folder first with `sudo mkdir -p data && sudo chown 1000:1000 data`.
* **HTTP targets.** Set `external_host` in `data/warpgate.yaml` to the exact host name your users type, then run `docker compose restart warpgate`. If it does not match, the browser drops the session cookie and sign-in loops.
* **Other protocols.** For native PostgreSQL, RDP, VNC or Kubernetes clients, enable those listeners in `data/warpgate.yaml` (see [config-schema.json](config-schema.json)) and publish their ports in [docker-compose.yml](docker-compose.yml).
* **Maintenance commands.** For example `docker compose run --rm --no-deps warpgate check` or `recover-access`.

## First steps

1. Sign in to the admin interface as `admin`.
2. Add a target, then add an account to it under **Accounts**.
3. Add a user, then open **Access control** and choose **Grant access**.
4. Optionally, add schedules and approval rules under **Access control → Policies**, and restrictions under **Access control → Command control**. SSH command rules need **POSIX shell** switched on for the target.

If a web application also uses other host names, list them on its target under **Other addresses of this application**.

## Build from source

The official Warpgate downloads do not include the changes in this fork.

You need Rust (the version in [rust-toolchain.toml](rust-toolchain.toml) is picked up automatically), Node.js 24, a Java runtime (used to generate the API clients) and [just](https://github.com/casey/just).

```sh
just npm ci
just openapi
just npm run build
cargo build --release --features mysql,postgres,rdp-openssl-tls
```

The binary is `target/release/warpgate`. Run `warpgate setup` to create a configuration.

To work on the web interface, [docker/docker-compose.dev.yml](docker/docker-compose.dev.yml) rebuilds the frontend without rebuilding the image. End-to-end tests are in [tests/](tests/).

The gateway is written in Rust (`poem`, `russh`, `sea-orm`), with SQLite as the default database. The web interface uses Svelte 5 and TypeScript.

## API

The user and admin APIs are described by OpenAPI schemas. After you change a request or response type, run `just openapi-all`.

| API | Playground | Schema |
|---|---|---|
| User | `/@warpgate/api/playground` | `/@warpgate/api/openapi.json` |
| Admin | `/@warpgate/admin/api/playground` | `/@warpgate/admin/api/openapi.json` |

## Documentation

The [Warpgate documentation](https://warpgate.null.page/) covers everything this fork takes from the original project, including [single sign-on](https://warpgate.null.page/sso/), [login protection](https://warpgate.null.page/login-protection/) and [tickets](https://warpgate.null.page/tickets/). It does not describe the features added here.

## Reporting security problems

* In Warpgate itself: use the [original project's security page](https://github.com/warp-tech/warpgate/security/policy).
* In the features added by this fork: contact the repository owner privately. Please do not publish the details.

## Credits and license

Warpgate is created by [Eugeny](https://github.com/Eugeny) and [its contributors](https://github.com/warp-tech/warpgate/graphs/contributors). Much of the code added in this fork was written with AI assistance, as its commit history shows.

Licensed under [Apache 2.0](LICENSE).
