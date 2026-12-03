# Building and releasing

## From source

Needs [Rust](https://rustup.rs).

```sh
cargo build --release          # target/release/modhost
cargo test                     # offline; Steam, Discord, GitHub and mail are replaced by local stand-ins
cargo clippy --all-targets
docker build -t modhost .      # the Docker image
```

## Releases

[.github/workflows/release.yml](../.github/workflows/release.yml) builds each release and publishes it to GitHub:

| File | What it is |
| --- | --- |
| `modhost-<version>-windows-x64-setup.exe` | the Windows installer ([packaging/windows/modhost.iss](../packaging/windows/modhost.iss)): installs for the current user into `%LOCALAPPDATA%\Programs\ModHost`, with Start menu entries for the server and its folder |
| `modhost-<version>-windows-x64.zip` | the Windows exe and example config, to run without installing |
| `modhost_<version>_amd64.deb` | the Debian and Ubuntu package: `/usr/bin/modhost`, and the example config in `/usr/share/doc/modhost/` (set in `Cargo.toml` under `package.metadata.deb`) |
| `modhost-<version>-linux-x64.tar.gz` | a static Linux binary and example config, for any distribution |
| `sha256sums.txt` | checksums of the files above |
| `ghcr.io/midnightsfx/privatemodhost` | the Docker image, tagged `latest`, `<version>` and `<major>.<minor>` |

To publish a release:

1. Set `version` in `Cargo.toml` and run `cargo build`, so `Cargo.lock` follows.
2. Commit, then tag the commit with the same version and push the tag:

   ```sh
   git tag v1.2.3
   git push origin v1.2.3
   ```

The workflow runs the tests, builds everything, and then publishes the GitHub release and the image. It stops if the
tag and `Cargo.toml` disagree. A version with a suffix, such as `1.2.3-rc.1`, becomes a pre-release, and its image
gets only its own tag, not `latest`.

To try the pipeline without publishing, run **Release** by hand from the repository's Actions tab. It builds
everything and keeps the files on the run's page.

After the first release, check the image's visibility: open it from the repository's **Packages** list, and under
**Package settings** make it public so anyone can pull it without signing in.

The installer is not code-signed, so Windows SmartScreen warns before running it.
