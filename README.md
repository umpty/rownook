<img src=".github/logo.svg" width="72" height="72" alt="">

# rownook

Browses, edits and queries MySQL, MariaDB, SQLite and PostgreSQL databases.

Not released yet.

## Install and update

Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/umpty/install/main/install.sh | sh -s -- rownook
```

Windows:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/umpty/install/main/install.ps1))) -Name rownook
```

Run the same command again to update. With Homebrew: `brew install umpty/tap/rownook` and `brew upgrade`.

## Usage

```sh
rownook
```

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)
