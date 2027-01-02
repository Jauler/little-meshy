# CI and releases

Status: all jobs work, and `v0.1.0` was the first release. `e2e-android` still fails now and
then, see `bugs.txt`. The workflow is `.github/workflows/ci.yml`.

It runs for every pushed branch and version tag, and by hand. Not for pull requests: work
here doesn't go through them, and every push would run twice. Every job only calls `./dev`,
so a failure can be repeated on a development machine.

| Job | Does |
|---|---|
| `version` | Only on a tag: fails when it isn't `v` and the version in `Cargo.toml` |
| `check` | Formatting and clippy |
| `build` | The Debian packages of `meshyd` and the hub for amd64, arm64 and armhf, the debug APK and the unsigned release APK, side by side |
| `unit-tests` | All crates, including the Linux layer, and coverage of core |
| `e2e-linux` | Four nodes and a relay |
| `e2e-android` | The same plus an emulated phone, with the debug APK from `build` |
| `release` | Only on a tag, after all others: signs the APK and creates the GitHub release |

## Decisions

- **`ubuntu-24.04`, not `ubuntu-latest`.** Containers use the runner's kernel, and its
  package has the `wireguard` module (tested). Containers can't load it themselves, so
  the `network` action does. That action also lifts Ubuntu's limit on what `unshare` may do.
  Its steps have time limits, because it once hung for 48 minutes, probably in `apt`.
- **The build cache is a folder behind the volume `meshy-build-cache`**, because GitHub's
  cache can only save folders. Only `main` saves it: other branches can read those caches,
  but not each other's, and all share one size limit.
- **`e2e-android` gets the APK from `build`**, because the Android build image and the
  emulator together may not fit on a runner's disk.
- **Both E2E jobs keep their logs for two weeks** as `logs-e2e-linux-1` and
  `logs-e2e-android-1`, at the bottom of the run's page. The number is the attempt, so
  running a failed job again keeps the first logs. They're kept for good runs too, to compare
  with. What is in them: [testing.md](testing.md#e2e).
- **Actions are pinned to commits.** A tag could be moved to other code.

## Versions

The version is in `Cargo.toml` only. The package and the app read it from there, and the
app's version code is calculated from it. To release, change it, commit, and push the tag:

    git tag v0.2.0 && git push origin v0.2.0

## Signing the app

Android only updates an app when the new one is signed with the same key. Losing the release
key means uninstalling the app on every phone, which also deletes the node's key.

- **Debug** uses `android/debug.keystore`, which is in the repository on purpose. Builds from
  any machine can then update each other. It protects nothing.
- **Release** is signed in the `release` job only. The key is in the GitHub environment
  `release`, which the other jobs can't read. Limit that environment to tags `v*`.

To set it up once, create the key in `signing/`, which git ignores:

    mkdir -m 700 signing
    keytool -genkeypair -keystore signing/meshy-release.p12 -storetype PKCS12 -alias meshy \
        -keyalg RSA -keysize 4096 -validity 20000 -dname CN=little-meshy
    base64 -w0 signing/meshy-release.p12

Keep a backup somewhere else: `git clean -fdx` or deleting the checkout deletes the key.

The environment needs the secrets `ANDROID_KEYSTORE` (the output of `base64`) and
`ANDROID_KEYSTORE_PASSWORD`.

## Two apps

The debug build is `lt.meshy.app.debug`, with its own name and icon, so it can be tried on a
phone without touching the release. They are separate apps with separate keys, so each needs
its own invite. Android runs one VPN at a time: turning one on turns the
other off.

## The Debian packages

`packaging/deb.sh` calls `dpkg-deb` directly, because the packages are only a few files each.

- `meshyd` has the daemon and `meshy`. `meshy-hub` has the hub with its web page, for a server
  without Docker, see [hub.md](hub.md#from-the-debian-package).
- `meshyd` needs `systemd-resolved` for the [names of devices](dns.md). Installing that changes how
  the whole machine looks up names, and removes `resolvconf` (read in its package).
- **Services aren't enabled on installation**, as both need to be set up first. An upgrade
  restarts them if they were running.
- **Removing a package, even with purge, keeps its folder in `/var/lib`.** Without the key in it
  a machine has to join again, and without the hub's, all of them.
- One job per architecture builds both, so the hub can't be missing in a release.
- **arm64 and armhf are cross-compiled** in the stage `arm` of `docker/build.Dockerfile`, which has
  the libraries of both, so that `dpkg-shlibdeps` finds the dependencies. Rejected: compiling
  under emulation, which is many times slower.
- **armhf means ARMv7**, as in Debian: a Raspberry Pi 2 or newer. Raspberry Pi OS also calls its
  packages for ARMv6 armhf, so on a Pi 1 or the first Zero ours install but don't run. Many
  newer Pis have a 32-bit system on a 64-bit kernel: `dpkg --print-architecture` tells which
  package fits, `uname -m` doesn't.
- **How the ARM packages were tested:** in a virtual machine with Debian's arm64 image, armhf
  programs next to arm64 ones, kernel WireGuard and neptun, and the armhf hub. All reached each
  other directly. GitHub only builds them. Running single programs with `qemu-user`, as
  Docker does for other architectures, isn't enough: it lacks the netlink that WireGuard needs.
