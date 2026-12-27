#!/bin/sh
set -eu

# Run from any directory. Uses the latest release unless VERSION=x.y.z is set.
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
destination="$script_dir/bootstrap-icons"
work_dir=$(mktemp -d)
trap 'rm -rf "$work_dir"' EXIT HUP INT TERM

if ! command -v safe-chain >/dev/null 2>&1; then
    echo "Install and activate Aikido Safe Chain before running this updater." >&2
    exit 1
fi
safe-chain --version >/dev/null
safe-chain setup-ci
PATH="$(safe-chain get-install-dir)/shims:$PATH"
export PATH

ca_root="/Library/Application Support/AikidoSecurity/EndpointProtection/run"
for certificate in openssl pip node; do
    certificate_path="$ca_root/endpoint-protection-$certificate-combined-ca.pem"
    if [ -r "$certificate_path" ]; then
        case "$certificate" in
            openssl)
                SSL_CERT_FILE=$certificate_path
                CURL_CA_BUNDLE=$certificate_path
                export SSL_CERT_FILE CURL_CA_BUNDLE
                ;;
            pip)
                REQUESTS_CA_BUNDLE=$certificate_path
                export REQUESTS_CA_BUNDLE
                ;;
            node)
                NODE_EXTRA_CA_CERTS=$certificate_path
                export NODE_EXTRA_CA_CERTS
                ;;
        esac
    fi
done
npm safe-chain-verify

version=${VERSION:-$(npm view bootstrap-icons version)}
case "$version" in
    '' | *[!0-9.]*)
        echo "Expected a numeric bootstrap-icons version, got: $version" >&2
        exit 1
        ;;
esac

archive="$work_dir/bootstrap-icons-$version.tgz"
npm pack "bootstrap-icons@$version" --pack-destination "$work_dir"
test -f "$archive"
tar -xzf "$archive" -C "$work_dir"
package="$work_dir/package"
test -f "$package/LICENSE"
test -f "$package/package.json"
test -d "$package/icons"
test -f "$package/font/bootstrap-icons.json"
node -e '
const fs = require("node:fs");
const manifest = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
const license = fs.readFileSync(process.argv[2], "utf8");
if (manifest.name !== "bootstrap-icons" || manifest.version !== process.argv[3]) {
    throw new Error("Unexpected bootstrap-icons package manifest");
}
if (manifest.license !== "MIT" || !license.startsWith("The MIT License (MIT)")) {
    throw new Error("Upstream license changed; review it before vendoring");
}
' "$package/package.json" "$package/LICENSE" "$version"

svg_count=$(find "$package/icons" -maxdepth 1 -type f -name '*.svg' | wc -l | tr -d ' ')
test "$svg_count" -gt 0
node -e '
const fs = require("node:fs");
const icons = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
const values = Object.values(icons);
if (Object.keys(icons).length !== Number(process.argv[2])) {
    throw new Error("Font map and SVG inventory differ");
}
if (!values.every(value => Number.isInteger(value) && value >= 0xf000 && value <= 0x10ffff)) {
    throw new Error("Unexpected Bootstrap font codepoint");
}
' "$package/font/bootstrap-icons.json" "$svg_count"

replacement="$work_dir/bootstrap-icons"
mkdir -p "$replacement/font"
cp "$package/LICENSE" "$replacement/"
cp -R "$package/icons" "$replacement/"
cp "$package/font/bootstrap-icons.json" "$replacement/font/"
node -e '
const fs = require("node:fs");
const manifest = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
const minimal = {};
for (const key of ["name", "version", "description", "author", "license", "homepage", "repository", "bugs", "funding", "keywords", "style", "sass", "types", "files"]) {
  if (Object.hasOwn(manifest, key)) minimal[key] = manifest[key];
}
fs.writeFileSync(process.argv[2], `${JSON.stringify(minimal, null, 2)}\n`);
' "$package/package.json" "$replacement/package.json"
cp "$package/font/fonts/bootstrap-icons.woff" "$package/font/fonts/bootstrap-icons.woff2" "$replacement/font/"
rm -rf "$destination"
mv "$replacement" "$destination"
echo "Vendored $svg_count official bootstrap-icons $version SVGs and font codepoints (MIT)."
