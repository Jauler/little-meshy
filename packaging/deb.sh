#!/bin/sh
# Builds the Debian packages inside the build container: deb.sh <architecture> [Rust target].
# Use ./dev deb, which also builds the hub with its web page.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)
arch=$1 target=${2:-}
built=$CARGO_TARGET_DIR/$target/release
strip=$(dpkg-architecture -a "$arch" -q DEB_HOST_GNU_TYPE 2>/dev/null)-strip

cargo build --locked --release ${target:+--target "$target"} -p meshyd

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p dist

# package <name> <other packages it needs>, with its files in $work/<name> already, and commands
# for the installation in $setup. The description comes from stdin.
package() {
    name=$1 root=$work/$1
    install -D -m 644 LICENSE "$root/usr/share/doc/$name/copyright"
    install -D -m 644 -t "$root/usr/lib/systemd/system" "$root.service"
    install -d -m 755 "$root/DEBIAN"

    # Finds the libraries the binaries need, and their oldest version that will do. It insists on
    # a source package's control file.
    mkdir -p "$work/debian" && : > "$work/debian/control"
    depends=$(cd "$work" && DEB_HOST_ARCH=$arch dpkg-shlibdeps -O "$name"/usr/bin/* | sed -n 's/^shlibs:Depends=//p')

    cat > "$root/DEBIAN/control" <<C
Package: $name
Version: $version
Architecture: $arch
Maintainer: little-meshy <https://github.com/Jauler/little-meshy>
Depends: $depends${2:+, $2}
Section: net
Priority: optional
Homepage: https://github.com/Jauler/little-meshy
$(cat)
C
    # The service isn't enabled on installation, because both need to be set up first
    cat > "$root/DEBIAN/postinst" <<C
#!/bin/sh
set -e
$setup
if [ "\$1" = configure ] && [ -d /run/systemd/system ]; then
    systemctl daemon-reload
    # On an upgrade, if it was running
    systemctl try-restart $name.service
fi
C
    cat > "$root/DEBIAN/prerm" <<C
#!/bin/sh
set -e
if [ "\$1" = remove ] && [ -d /run/systemd/system ]; then
    systemctl disable --now $name.service
fi
C
    # The state in /var/lib stays even on a purge. Without its key, the others don't recognize a
    # machine anymore, and without the hub's key and members, every device has to join again.
    cat > "$root/DEBIAN/postrm" <<'C'
#!/bin/sh
set -e
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload
fi
C
    chmod 755 "$root/DEBIAN/postinst" "$root/DEBIAN/prerm" "$root/DEBIAN/postrm"
    dpkg-deb --root-owner-group --build "$root" "dist/${name}_${version}_$arch.deb"
}

root=$work/meshyd
install -Ds --strip-program="$strip" -m 755 -t "$root/usr/bin" "$built/meshyd" "$built/meshy"
install -d -m 755 "$root/etc/meshy"
install -D -m 644 -t "$root/usr/share/file-manager/actions" packaging/meshy-send.desktop
cp packaging/meshyd.service "$work"
# Who is in it may use meshy without root. What only a desktop needs is suggested and not
# recommended, or a server would get its libraries.
setup='getent group meshy > /dev/null || groupadd --system meshy'
# Names of devices need systemd-resolved, which was a part of systemd before
package meshyd "systemd-resolved | systemd (<< 251.3-2~)" <<'C'
Recommends: nftables
Suggests: libnotify-bin, zenity
Description: little-meshy, a peer-to-peer mesh VPN for personal use
 The daemon meshyd and the command line tool meshy.
C

setup=
root=$work/meshy-hub
install -Ds --strip-program="$strip" -m 755 -t "$root/usr/bin" "$built/meshy-hub"
install -D -m 644 packaging/hub/hub-deb.toml "$root/etc/meshy-hub/hub.toml"
install -D -m 644 -t "$root/usr/share/meshy-hub" packaging/hub/firewall.nft
install -D -m 644 -t "$root/usr/share/doc/meshy-hub/examples" packaging/hub/nginx.conf
cp packaging/hub/meshy-hub.service "$work"
# Upgrades keep changes to it
install -d "$root/DEBIAN" && echo /etc/meshy-hub/hub.toml > "$root/DEBIAN/conffiles"
package meshy-hub "iproute2, nftables" <<'C'
Recommends: nginx
Description: hub of little-meshy, a peer-to-peer mesh VPN for personal use
 Keeps the members of the network and relays between them. For one public server, behind
 nginx. See /usr/share/doc/meshy-hub/examples and doc/hub.md in the sources.
C
