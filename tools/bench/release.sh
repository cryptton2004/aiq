#!/usr/bin/env bash
# A dry run of the Release workflow (.github/workflows/release.yml): on a
# copy of the repository it bumps the version the way the workflow does
# (BUMP = patch, minor, major or none), builds with --locked and packages
# the zip with the same layout and sha256 file. It pushes nothing, tags
# nothing and publishes nothing. The real release builds aiq.exe on
# Windows; this one builds the Linux binary, so it proves the steps, not
# the file users download. Output: tmp/bench/release/.
set -euo pipefail
bump="${BUMP:-patch}"
out=/work/tmp/bench/release
rm -rf /tmp/rel && mkdir -p /tmp/rel "$out"
# -m: files dated now, so the kept target folder never reuses an older build.
git -C /work archive HEAD | tar -xm -C /tmp/rel
cd /tmp/rel
old="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)"
IFS=. read -r major minor patch <<< "$old"
case "$bump" in
  major) new="$((major + 1)).0.0" ;;
  minor) new="$major.$((minor + 1)).0" ;;
  patch) new="$major.$minor.$((patch + 1))" ;;
  none) new="$old" ;;
  *) echo "Unknown bump: $bump" >&2; exit 1 ;;
esac
echo "== bump $old -> $new"
cp Cargo.toml Cargo.toml.was && cp Cargo.lock Cargo.lock.was
sed -i "0,/^version = \"$old\"/s//version = \"$new\"/" Cargo.toml
sed -i "/^name = \"aiq\"$/{n;s/^version = \"$old\"$/version = \"$new\"/}" Cargo.lock
changed=0
cmp -s Cargo.toml Cargo.toml.was || changed=$((changed + 1))
cmp -s Cargo.lock Cargo.lock.was || changed=$((changed + 1))
if [ "$bump" != none ] && [ "$changed" -ne 2 ]; then
  echo "Expected Cargo.toml and Cargo.lock to change" >&2; exit 1
fi
rm Cargo.toml.was Cargo.lock.was
echo "== build --release --locked"
CARGO_TARGET_DIR=/target/release-dry cargo build --release --locked
echo "== package"
name="aiq-v$new-linux-x64-dryrun"
mkdir -p "dist/$name/docs/screenshots"
cp /target/release-dry/release/aiq default.cfg README.md INSTALL.md LICENSE "dist/$name/"
cp docs/COMMANDS.md docs/API.md "dist/$name/docs/"
cp docs/screenshots/*.png "dist/$name/docs/screenshots/"
(cd dist && zip -qr "$name.zip" "$name" && sha256sum "$name.zip" > "$name.zip.sha256")
rm -f "$out"/*.zip "$out"/*.sha256
cp "dist/$name.zip" "dist/$name.zip.sha256" "$out/"
"dist/$name/aiq" version --json
ls -la "$out"
echo "== dry run done: nothing pushed, tagged or published"
