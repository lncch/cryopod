#!/bin/sh
# Write the winget manifests for a release into packaging/winget/<version>/.
# usage: tools/winget.sh <version>   (needs gh; the release must have the Windows zip).
# Submit: copy the folder to manifests/l/lncch/cryopod/<version>/ in a fork of
# microsoft/winget-pkgs and open a pull request (or `wingetcreate submit <folder>` on Windows).
set -e
if [ $# -ne 1 ]; then
    echo "usage: tools/winget.sh <version>" >&2
    exit 2
fi
version=$1
cd "$(dirname "$0")/.."
zip="cryopod_${version}_windows_amd64.zip"
hash=$(gh release download "v$version" -R lncch/cryopod -p checksums.txt -O - |
    awk -v f="$zip" '$2 == f { print toupper($1) }')
if [ -z "$hash" ]; then
    echo "no sha256 for $zip in release v$version" >&2
    exit 1
fi
dir=packaging/winget/$version
mkdir -p "$dir"
id=lncch.cryopod
schema=1.9.0
cat > "$dir/$id.yaml" <<Y
# yaml-language-server: \$schema=https://aka.ms/winget-manifest.version.$schema.schema.json
PackageIdentifier: $id
PackageVersion: $version
DefaultLocale: en-US
ManifestType: version
ManifestVersion: $schema
Y
cat > "$dir/$id.installer.yaml" <<Y
# yaml-language-server: \$schema=https://aka.ms/winget-manifest.installer.$schema.schema.json
PackageIdentifier: $id
PackageVersion: $version
InstallerType: zip
NestedInstallerType: portable
NestedInstallerFiles:
- RelativeFilePath: cryopod.exe
  PortableCommandAlias: cryopod
Installers:
- Architecture: x64
  InstallerUrl: https://github.com/lncch/cryopod/releases/download/v$version/$zip
  InstallerSha256: $hash
ManifestType: installer
ManifestVersion: $schema
Y
cat > "$dir/$id.locale.en-US.yaml" <<Y
# yaml-language-server: \$schema=https://aka.ms/winget-manifest.defaultLocale.$schema.schema.json
PackageIdentifier: $id
PackageVersion: $version
PackageLocale: en-US
Publisher: lncch
PublisherUrl: https://github.com/lncch
PackageName: cryopod
PackageUrl: https://github.com/lncch/cryopod
License: MIT
LicenseUrl: https://github.com/lncch/cryopod/blob/main/LICENSE
ShortDescription: Freeze idle AI coding agent sessions to free memory, thaw them later with the same chat
Moniker: cryopod
Tags:
- ai
- claude-code
- cli
- memory
ReleaseNotesUrl: https://github.com/lncch/cryopod/releases/tag/v$version
ManifestType: defaultLocale
ManifestVersion: $schema
Y
echo "$dir: $version $hash"
