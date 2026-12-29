#!/bin/sh
# Builds the Debian package inside the Linux build container. Use ./dev deb.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)
arch=$(dpkg --print-architecture)

cargo build --locked --release -p meshyd

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/root
install -Ds -m 755 -t "$root/usr/bin" "$CARGO_TARGET_DIR/release/meshyd" "$CARGO_TARGET_DIR/release/meshy"
install -D -m 644 -t "$root/usr/lib/systemd/system" packaging/meshyd.service
install -D -m 644 LICENSE "$root/usr/share/doc/meshyd/copyright"
install -d -m 755 "$root/etc/meshy" "$root/DEBIAN"

# Finds the libraries the binaries need, and their oldest version that will do. It insists on
# a source package's control file.
mkdir "$work/debian" && : > "$work/debian/control"
depends=$(cd "$work" && dpkg-shlibdeps -O root/usr/bin/* | sed -n 's/^shlibs:Depends=//p')

cat > "$root/DEBIAN/control" <<C
Package: meshyd
Version: $version
Architecture: $arch
Maintainer: little-meshy <https://github.com/Jauler/little-meshy>
Depends: $depends
Section: net
Priority: optional
Homepage: https://github.com/Jauler/little-meshy
Description: little-meshy, a peer-to-peer mesh VPN for personal use
 The daemon meshyd and the command line tool meshy.
C

# The service isn't enabled on installation, because it only waits until the machine joins a hub
cat > "$root/DEBIAN/postinst" <<'C'
#!/bin/sh
set -e
if [ "$1" = configure ] && [ -d /run/systemd/system ]; then
    systemctl daemon-reload
    # On an upgrade, if it was running
    systemctl try-restart meshyd.service
fi
C
cat > "$root/DEBIAN/prerm" <<'C'
#!/bin/sh
set -e
if [ "$1" = remove ] && [ -d /run/systemd/system ]; then
    systemctl disable --now meshyd.service
fi
C
# The key in /var/lib/meshy stays even on a purge: without it, the other machines don't
# recognize this one anymore
cat > "$root/DEBIAN/postrm" <<'C'
#!/bin/sh
set -e
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload
fi
C
chmod 755 "$root/DEBIAN/postinst" "$root/DEBIAN/prerm" "$root/DEBIAN/postrm"

mkdir -p dist
dpkg-deb --root-owner-group --build "$root" "dist/meshyd_${version}_$arch.deb"
