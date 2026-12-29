# CI and releases

Status: all jobs pass on GitHub, except `release`, which hasn't run yet. Its signing step was
tried locally with a throwaway key. See `.github/workflows/ci.yml`.

It runs for every pushed branch and version tag, and by hand. Not for pull requests: work
here doesn't go through them, and every push would run twice. Every job only calls `./dev`,
so a failure can be repeated on a development machine.

| Job | Does |
|---|---|
| `version` | Only on a tag: fails when it isn't `v` and the version in `Cargo.toml` |
| `check` | Formatting and clippy |
| `build` | The Debian package, the debug APK and the unsigned release APK, side by side |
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
its own entry in the network file. Android runs one VPN at a time: turning one on turns the
other off.

## The Debian package

`packaging/deb.sh` calls `dpkg-deb` directly, because the package is only two binaries and a
unit. The service isn't enabled on installation, since the machine needs a key and a network
file first. An upgrade restarts it if it was running. Removing the package, even with purge,
keeps `/var/lib/meshy/key`: a new key would be a new node to all others.
