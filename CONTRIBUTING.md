# Contributing

This project follows the [umpty handbook](https://github.com/umpty/handbook). Read `process.md` there before the first change.

```sh
make check
```

runs the lint, tests and audit of CI for the core, the window and the interface in `ui/`. `make fmt` formats, in the root and in `ui/`. A change is ready when `make check` passes.

`make bundle` puts the packages of your system into `dist`.

## Requirements

- Rust through [rustup](https://rustup.rs); the toolchain is pinned in `rust-toolchain.toml`
- Node, the version in `ui/.node-version` or newer
- make, jq, and on Linux the packages in `.github/packages`
- `make setup`, here and in `ui/`, installs the remaining tools
- Docker for the tests with servers

## Tests with servers

```sh
make servers test-servers SERVERS="mysql:8.4 mariadb:11.8 postgres:18"
tools/servers stop
```

starts the images in containers and runs every test of the core, with the ones that need a server. CI does it for four generations of each.

## The interface in a browser

The tests in `ui/test/e2e` use the built interface in Chromium and WebKit with the real core behind it. `crates/rownook-core/examples/serve.rs` puts that core behind an ordinary address. It is never part of a package.

## Live tests

`live/run` installs a package and uses it with a real window. It takes over the screen, so it only runs on a worker of GitHub, on each system. Its pictures and measurements are artifacts of the run.

## Deviations

- `project.mk` names files in `UNCOVERED`. The windows in `crates/rownook` need a screen, and the live tests use them. The protocols and catalogues of the servers and SSH need a server: `make test-servers` counts them and holds the same floor of 90 percent.
- In `ui/`, unit tests count the coverage of the modules without a page. The others are covered by the browser tests, which run the real core and do not count.
- Firefox is not tested. The program runs in the web view of the system, which is WebKit on macOS and Linux and Chromium on Windows.
- `biome.json` does not look for unused classes, because it does not see those that TypeScript sets. A unit test does.
- The size of the interface may be 300 kB. More than half of it is the field for SQL.
- `ci.yml`, `release.yml` and `dependabot.yml` belong to the project, because it has two stacks, tests with servers, and live tests.
