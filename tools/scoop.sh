#!/bin/sh
# Point bucket/cryopod.json at a release: new version, download URL and the Windows zip's sha256.
# usage: tools/scoop.sh <version>   (e.g. tools/scoop.sh 0.7.2; needs gh and python3)
set -e
if [ $# -ne 1 ]; then
    echo "usage: tools/scoop.sh <version>" >&2
    exit 2
fi
version=$1
cd "$(dirname "$0")/.."
zip="cryopod_${version}_windows_amd64.zip"
hash=$(gh release download "v$version" -R lncch/cryopod -p checksums.txt -O - |
    awk -v f="$zip" '$2 == f { print $1 }')
if [ -z "$hash" ]; then
    echo "no sha256 for $zip in release v$version" >&2
    exit 1
fi
python3 - "$version" "$hash" bucket/cryopod.json <<'PY'
import json
import sys

version, digest, path = sys.argv[1], sys.argv[2], sys.argv[3]
with open(path) as f:
    manifest = json.load(f)
manifest["version"] = version
arch = manifest["architecture"]["64bit"]
arch["url"] = f"https://github.com/lncch/cryopod/releases/download/v{version}/cryopod_{version}_windows_amd64.zip"
arch["hash"] = digest
with open(path, "w") as f:
    json.dump(manifest, f, indent=4)
    f.write("\n")
PY
echo "version $version"
echo "hash    $hash"
