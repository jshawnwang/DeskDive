# RHEL 8 binary (static musl) — this fork

The upstream Linux release binary is built on ubuntu-24.04 and needs
GLIBC 2.39. RHEL 8 ships glibc 2.28, so that binary cannot start there.

This fork instead builds a **static `x86_64-unknown-linux-musl`** binary:
no glibc floor at all, so it runs on RHEL 8 and other older x86_64 Linux
systems. The build is defined in `.github/workflows/rhel8.yml`; pushes to
`main` publish a rolling `dev-rhel8` prerelease, pull requests upload the
same tarball as a workflow artifact.

## Own vs upstream

| Feature | Upstream | This fork (RHEL 8 build) |
| --- | --- | --- |
| Linux target | `x86_64-unknown-linux-gnu`, GLIBC 2.39 floor | `x86_64-unknown-linux-musl`, static, no glibc floor |
| Runs on RHEL 8 (glibc 2.28) | No | Yes (by construction; real desktop UNVERIFIED, see below) |
| Wayland | Built with `--features wayland` (portal/PipeWire/GStreamer at runtime) | **Not built** — no Wayland feature; labelled difference |
| X11 | Pure-Rust `x11rb` (randr/render/shape/xfixes/xinput/xtest/xkb/composite/shm/image) | Same `x11rb` path, statically linked |
| Tray / AT-SPI | `zbus` (default `tray` feature) | Same default `tray` feature |
| Audio | Shells out to `arecord` / `aplay` (alsa-utils) | Same; `alsa-utils` needed at runtime for voice |
| TLS | rustls + ring | Same, statically linked |
| Version stamp | Crate version | `--version` shows CI stamp `<version>-pr<PR>-MMDDHHMM` (Asia/Taipei; `pr0` on main builds) when `DESKDIVE_BUILD_STAMP` is set at build time, crate version otherwise |
| Packaging | Release tar.gz per target | `deskdive-<stamp>-x86_64-musl.tar.gz` + `.sha256`, rolling `dev-rhel8` prerelease |

## Install / run

```sh
tar -xzf deskdive-<stamp>-x86_64-musl.tar.gz
sha256sum -c deskdive-<stamp>-x86_64-musl.tar.gz.sha256
./deskdive --version   # deskdive <stamp>
./deskdive doctor --json
```

Runtime needs on RHEL 8:

- An X11 session for capture/input/HUD (Wayland is not built in).
- `alsa-utils` (`arecord`/`aplay`) for microphone/speaker voice paths.
- A D-Bus session for tray/AT-SPI features.
- Model provider configuration/credentials as upstream documents.

No glibc or libX11 packages are needed for the binary itself: it is
statically linked (CI asserts no `INTERP` segment and no `DT_NEEDED`).

## Known risks / UNVERIFIED

- **musl DNS/NSS**: static musl uses its own resolver, not glibc NSS.
  Internal hostname resolution (for example names only resolvable through
  site-specific NSS modules) is UNVERIFIED.
- **LDAP/SSSD accounts**: an account absent from `/etc/passwd` cannot be
  resolved through NSS by a static musl binary (`getpwuid_r` fails). The
  binary falls back to `$HOME` when it is absolute, exists, is a
  directory, and is owned by the effective user; that home is treated
  as environment-derived (redirected trust), never as account-database
  verified. If `$HOME` is missing or invalid, startup fails with an
  error naming both the account lookup and the fallback rejection.
- Real RHEL 8 desktop behaviour is UNVERIFIED: screen capture, input
  injection, HUD overlay, tray, and AT-SPI on an actual RHEL 8 X11
  session have not been tested yet.
- ibus/CJK typing through the X11 input path is UNVERIFIED.
- Microphone/speaker via `arecord`/`aplay` on RHEL 8 is UNVERIFIED.
- Model API routing from a RHEL 8 host (proxy/TLS/DNS) is UNVERIFIED.
- CI `doctor --json` runs headless: display/audio checks are expected to
  report failures there. CI asserts the binary runs and emits parseable
  JSON; it does not claim those checks pass.

This page is English only; no zh parity is claimed for fork docs.
