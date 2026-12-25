# Shiyi Compatibility Migrations

Shiyi keeps its core binaries (`shiyi`, `shiyid`) and installers (`scripts/install.sh`, `scripts/install.ps1`) free of backward-compatibility branches. All breaking upgrade transitions live in this directory.

## How Upgrades Work

`manifest.txt` defines two ordered entry types (oldest to newest):

- **`stop <epoch_start_version> <prev_epoch_last_tag>`**: A required upgrade stop. When upgrading from `<from>` to `<to>` where `<from> < <prev_epoch_last_tag>` and `<to> >= <epoch_start_version>`, the installer first relays to `<prev_epoch_last_tag>`'s own install script (which installs that stop tag and runs its bundled migration), then resumes the current upgrade in a fresh step. Migrations never nest across multiple epochs.
- **`migrate <version>`**: Runs `migrations/<version>/migrate.sh` (macOS/Linux) or `migrations/<version>/migrate.ps1` (Windows) when `<from> < <version> <= <to>`.

Once a newer breaking epoch is added with a `stop` pointing to the previous epoch's last compatible release tag, older `migrations/<old>/` directories can be removed from `main` without breaking multi-epoch upgrades.

## Notes

- SQLite schema migrations skip local `shiyi.db` files on remote-only client installations (`client.json` has `url` without `db_path`), guard against pre-0.3 schemas lacking `key`, and degrade safely when the host's system `sqlite3` library lacks FTS5 support.
