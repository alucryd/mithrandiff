# Mithrandiff on Arch Linux

This package builds the committed `main` branch for x86-64. It installs
`/usr/bin/mithrandiff`, `mithrandiff.service` and a `mithrandiff` system account. The
service listens on `127.0.0.1:8800` and stays stopped until you start it. It
shares no files, account or port with the Python `mira-reviewer` package, so
both can be installed together. They share review history only if you give both
the same `DATABASE_URL`.

## Build and install

Run as a regular user from the root of your fork.

```bash
sudo pacman -S --needed base-devel git nodejs npm rust
cd packaging/arch
makepkg -C
sudo pacman -U "$(makepkg --packagelist)"
```

The recipe uses the surrounding checkout when available, including unpushed
commits. Uncommitted changes are left out. A standalone copy fetches the branch
from GitHub. `MITHRANDIFF_REPO_URL` and `MITHRANDIFF_BRANCH` select another source.

## Upgrade from `mira-rust`

The package was called `mira-rust-git` before. The new one replaces it, but **does not take
over your configuration by itself**. The database stays the same, and [settings with their
old names](../../docs/guide.md#names-from-before) still work.

1. Build the new package as above, without installing it. Wait until no review is running,
   then stop the old service and back up the database, here called `mira`.

   ```bash
   sudo systemctl disable --now mira-rust.service
   sudo -u postgres pg_dump -Fc mira > "mira-$(date +%F).dump"
   ```

2. Install it, and agree to remove `mira-rust-git`. Pacman keeps the files you edited in
   `/etc/mira-rust`, with `.pacsave` added to their names.

   ```bash
   sudo pacman -U "$(makepkg --packagelist)"
   ```

3. Copy the configuration and the App's key. Skip the key if you use a token.

   ```bash
   sudo install -m 0600 /etc/mira-rust/mira.env.pacsave /etc/mithrandiff/mithrandiff.env
   sudo install -m 0600 /etc/mira-rust/mira.yaml.pacsave /etc/mithrandiff/mithrandiff.yaml
   sudo sed -i 's#/etc/mira-rust/#/etc/mithrandiff/#g' /etc/mithrandiff/mithrandiff.env
   sudo install -g mithrandiff -m 0640 /etc/mira-rust/github.pem /etc/mithrandiff/github.pem
   ```

4. Start it, and check the port you set in `PORT`.

   ```bash
   sudo systemctl enable --now mithrandiff.service
   curl -fsS http://127.0.0.1:8800/health
   ```

Once it works, you can delete `/etc/mira-rust` and the `mira-rust` account.

## Configure

Keep both files owned by root with mode 0600. Pacman preserves local edits.

- `/etc/mithrandiff/mithrandiff.yaml` starts as the
  [example deployment](../../serve.example.yaml). Set `llm.base_url` and
  `llm.model`. The [server guide](../../docs/guide.md#run-a-read-only-server)
  explains the settings.
- `/etc/mithrandiff/mithrandiff.env` holds the webhook secret, GitHub credentials,
  first admin password, optional model key and optional [database URL](../../docs/guide.md#set-up-the-database). For a GitHub App, install the PEM where the service
  account can read it, then set
  `MITHRANDIFF_GITHUB_PRIVATE_KEY=@/etc/mithrandiff/github.pem`.

```bash
sudo install -o root -g mithrandiff -m 0640 github.pem /etc/mithrandiff/github.pem
```

The binary serves the dashboard on the same port. Set `ADMIN_PASSWORD` for the
first start. The service uses SQLite in `/var/lib/mithrandiff/_app.db` by default.
Set `DATABASE_URL` for PostgreSQL. Give people access through your HTTPS reverse proxy.
[What the dashboard can do](../../docs/guide.md#try-the-dashboard) also depends on
`--publish`.

The service is read-only on GitHub by default. Set `MITHRANDIFF_ARGS=--publish` to post
reviews and checks. HTTPS uses the system's certificates, so a model endpoint
signed by a private CA works once that CA is trusted on the machine.

## Start and verify

```bash
sudo systemctl enable --now mithrandiff.service
curl -fsS http://127.0.0.1:8800/health
sudo journalctl -u mithrandiff.service -o cat -f
```

Each finished review is one JSON line in the journal. Startup and check errors
are plain text.

To try it beside your Python server on one repository, and then switch, follow the
[checklist](TRIAL.md).

## Stop and roll back

Pause webhook delivery and wait for active reviews to reach the journal if you
want them to finish. Stopping cancels them, closes their checks as cancelled
and discards the queue.

```bash
sudo systemctl disable --now mithrandiff.service
```

Point the webhook route back at Python. Redeliver anything GitHub lists as
failed, and reopen or push to pull requests that were still queued.
