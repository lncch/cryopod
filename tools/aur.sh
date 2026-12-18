#!/bin/sh
# Write packaging/aur/PKGBUILD for the cryopod-bin AUR package, pointing at a release.
# usage: tools/aur.sh <version>   (needs gh). Then refresh .SRCINFO with
# `makepkg --printsrcinfo > .SRCINFO` on Arch (or in an archlinux container) and push to the AUR.
set -e
if [ $# -ne 1 ]; then
    echo "usage: tools/aur.sh <version>" >&2
    exit 2
fi
version=$1
cd "$(dirname "$0")/.."
sums=$(gh release download "v$version" -R lncch/cryopod -p checksums.txt -O -)
sum() { echo "$sums" | awk -v f="cryopod_${version}_linux_$1.tar.gz" '$2 == f { print $1 }'; }
x86=$(sum amd64)
arm=$(sum arm64)
if [ -z "$x86" ] || [ -z "$arm" ]; then
    echo "no Linux sha256 in release v$version" >&2
    exit 1
fi
cat > packaging/aur/PKGBUILD <<PKG
# Maintainer: lncch <https://github.com/lncch>
pkgname=cryopod-bin
pkgver=$version
pkgrel=1
pkgdesc='Freeze idle AI coding agent sessions to free memory, thaw them later with the same chat'
arch=('x86_64' 'aarch64')
url='https://github.com/lncch/cryopod'
license=('MIT')
provides=('cryopod')
conflicts=('cryopod')
source_x86_64=("https://github.com/lncch/cryopod/releases/download/v\${pkgver}/cryopod_\${pkgver}_linux_amd64.tar.gz")
source_aarch64=("https://github.com/lncch/cryopod/releases/download/v\${pkgver}/cryopod_\${pkgver}_linux_arm64.tar.gz")
sha256sums_x86_64=('$x86')
sha256sums_aarch64=('$arm')

package() {
    install -Dm755 cryopod "\$pkgdir/usr/bin/cryopod"
    install -Dm644 LICENSE "\$pkgdir/usr/share/licenses/\$pkgname/LICENSE"
    install -Dm644 README.md "\$pkgdir/usr/share/doc/\$pkgname/README.md"
}
PKG
echo "packaging/aur/PKGBUILD -> $version"
