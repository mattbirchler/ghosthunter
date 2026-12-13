#!/bin/bash
# Builds, signs, notarizes, and packages the ghosthunter CLI for distribution.
#
#   ./Scripts/release.sh <version>        e.g. ./Scripts/release.sh 1.1.0
#
# GhostHunter is a Rust binary (the crate lives in rust/). This produces one
# universal binary for Apple silicon and Intel, the same way chapterize does.
#
# Requirements:
#   - rustup with both macOS targets (the script adds them if missing).
#   - A "Developer ID Application" certificate in the login keychain.
#   - Notarization credentials: the App Store Connect API key env vars from
#     ChapterPod's fastlane/.env (ASC_KEY_ID, ASC_ISSUER_ID, ASC_KEY_PATH)
#     are used automatically when that file exists; otherwise a keychain
#     profile named by NOTARY_PROFILE (default "ghosthunter-notary").
#
# Output: build/ghosthunter-<version>.zip, notarized and ready to attach to a
# GitHub release. Prints the sha256 for the Homebrew formula.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION="${1:?Usage: ./Scripts/release.sh <version>}"
NOTARY_PROFILE="${NOTARY_PROFILE:-ghosthunter-notary}"
ENV_FILE="${ENV_FILE:-$HOME/Apps/ChapterPod/fastlane/.env}"
ZIP_PATH="build/ghosthunter-${VERSION}.zip"
STAGE="build/stage"

# Homebrew's rustup is keg-only, so cargo is not on PATH by default.
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"

if [[ -f "$ENV_FILE" ]]; then
  set -a
  source "$ENV_FILE"
  set +a
fi

CRATE_VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' rust/Cargo.toml | head -1)
if [[ "$CRATE_VERSION" != "$VERSION" ]]; then
  echo "rust/Cargo.toml says $CRATE_VERSION but you asked for $VERSION. Bump it first." >&2
  exit 1
fi

echo "Running tests..."
(cd rust && cargo test --quiet)

echo "Building ghosthunter ${VERSION} (release, universal)..."
rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null
for target in aarch64-apple-darwin x86_64-apple-darwin; do
  (cd rust && cargo build --release --locked --target "$target")
done

rm -rf "$STAGE"
mkdir -p "$STAGE"
BIN="$STAGE/ghosthunter"
lipo -create -output "$BIN" \
  rust/target/aarch64-apple-darwin/release/ghosthunter \
  rust/target/x86_64-apple-darwin/release/ghosthunter
lipo -info "$BIN"

BUILT_VERSION=$("$BIN" --version)
if [[ "$BUILT_VERSION" != "$VERSION" ]]; then
  echo "Built binary reports ${BUILT_VERSION}, expected ${VERSION}." >&2
  exit 1
fi

echo "Signing with Developer ID..."
codesign --force --options runtime --timestamp \
  --sign "Developer ID Application" \
  "$BIN"
codesign --verify --strict "$BIN"

echo "Zipping..."
rm -f "$ZIP_PATH"
cp README.md LICENSE "$STAGE/"
(cd "$STAGE" && ditto -c -k . "../ghosthunter-${VERSION}.zip")

echo "Submitting to the Apple notary service (this can take a few minutes)..."
if [[ -n "${ASC_KEY_PATH:-}" ]]; then
  xcrun notarytool submit "$ZIP_PATH" \
    --key "$ASC_KEY_PATH" \
    --key-id "$ASC_KEY_ID" \
    --issuer "$ASC_ISSUER_ID" \
    --wait
else
  xcrun notarytool submit "$ZIP_PATH" \
    --keychain-profile "$NOTARY_PROFILE" \
    --wait
fi

# Command-line tools cannot be stapled (no bundle). Gatekeeper checks the
# ticket online, and Homebrew installs skip quarantine anyway.

SHA256=$(shasum -a 256 "$ZIP_PATH" | awk '{print $1}')
echo ""
echo "Done: $ZIP_PATH"
echo "  sha256: $SHA256"
echo ""
echo "Next steps:"
echo "  1. Create a GitHub release with human-readable notes and attach the zip."
echo "  2. Update Formula/ghosthunter.rb in homebrew-tap with the URL and sha256."
