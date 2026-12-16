#!/usr/bin/env bash
# Build the inline-image plugin helper and stage an installable plugin directory:
#   target/plugins/inline-image/{plugin.toml,guide.md,README.md,bin/agstew-inline-image}
# Then: agstew plugin install target/plugins/inline-image --enable
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
profile="${PROFILE:-release}"
target_dir="${CARGO_TARGET_DIR:-$root/target}"
out="$target_dir/plugins/inline-image"

cargo build --manifest-path "$root/Cargo.toml" -p agstew-inline-image --profile "$profile"

bin_dir="$profile"
if [ "$profile" = "dev" ]; then
  bin_dir="debug"
fi

rm -rf "$out"
mkdir -p "$out/bin"
cp "$here/plugin.toml" "$here/guide.md" "$here/README.md" "$out/"
cp "$target_dir/$bin_dir/agstew-inline-image" "$out/bin/"
echo "staged $out"
