# Building and releasing

## From source

Needs [Rust](https://rustup.rs).

```sh
cargo build --release              # target/release/strata-mod-host
cargo test                         # offline; Steam, Discord, GitHub and mail are replaced by local stand-ins
cargo clippy --all-targets
docker build -t strata-mod-host .  # the Docker image
```

## Releases

[.github/workflows/release.yml](../.github/workflows/release.yml) builds each release and publishes it to GitHub:

| File | What it is |
| --- | --- |
| `strata-mod-host-<version>-windows-x64-setup.exe` | the Windows installer ([packaging/windows/strata-mod-host.iss](../packaging/windows/strata-mod-host.iss)): installs for the current user into `%LOCALAPPDATA%\Programs\Strata Mod Host`, with Start menu entries for the server and its folder |
| `strata-mod-host-<version>-windows-x64.zip` | the Windows exe and example config, to run without installing |
| `strata-mod-host_<version>_amd64.deb` | the Debian and Ubuntu package: `/usr/bin/strata-mod-host`, and the example config in `/usr/share/doc/strata-mod-host/` (set in `Cargo.toml` under `package.metadata.deb`) |
| `strata-mod-host-<version>-linux-x64.tar.gz` | a static Linux binary and example config, for any distribution |
| `sha256sums.txt` | checksums of the files above |
| `ghcr.io/midnightsfx/strata-mod-host` | the Docker image, tagged `latest`, `<version>` and `<major>.<minor>` |

To publish a release:

1. Add the version's entry at the top of [CHANGELOG.md](../CHANGELOG.md): a `**1.2.3**` line, then a `- ` bullet per
   change.
2. Set `version` in `Cargo.toml` to the same version and run `cargo build`, so `Cargo.lock` follows.
3. Commit and push to `master`.

Every push to `master` checks whether the version in `Cargo.toml` has a `v<version>` tag. If not, the workflow runs
the tests, builds everything, and then publishes the image and the GitHub release, which creates the tag and takes the
version's changelog entry as its notes. A version that already has a tag publishes nothing, so don't tag by hand. The
workflow stops if `CHANGELOG.md` has no entry for the version. A version with a suffix, such as `1.2.3-rc.1`, becomes
a pre-release, and its image gets only its own tag, not `latest`.

If a release fails, re-run it from the run's page, or push the fix: the version is still untagged, so that push
publishes it.

To try the pipeline without publishing, run **Release** by hand from the repository's Actions tab, on any branch. It
builds everything, keeps the files on the run's page, and shows the release notes in the run's summary.

After the first release, check the image's visibility: open it from the repository's **Packages** list, and under
**Package settings** make it public so anyone can pull it without signing in.

The installer is not code-signed, so Windows SmartScreen warns before running it.
