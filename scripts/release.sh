#!/bin/bash
# Build a distributable xcam.app.
#
#   scripts/release.sh appstore           signed .pkg for the Mac App Store, in target/dist/appstore
#   scripts/release.sh appstore --upload  same, then upload it to App Store Connect
#   scripts/release.sh direct             Developer ID app, notarized, as target/dist/xcam-<version>.dmg
#
# Needs, in Xcode → Settings → Accounts, the Apple ID of team BL737F43DS:
# automatic signing creates the distribution certificates and profiles.
# "appstore --upload" also needs the app created in App Store Connect with
# bundle ID dev.prix.xcam. "direct" needs a notarytool keychain profile:
#   xcrun notarytool store-credentials xcam-notary --apple-id … --team-id BL737F43DS
#
# On CI (no Xcode account) set an App Store Connect API key instead; it is used
# for cloud signing, notarization and upload:
#   ASC_KEY_PATH=AuthKey_XXXX.p8 ASC_KEY_ID=XXXX ASC_ISSUER_ID=uuid
# API keys cannot use cloud signing for Developer ID, so "direct" on CI also needs
# the app's Developer ID provisioning profile and the Developer ID Application
# certificate in the keychain: DEVID_PROFILE=path/to.provisionprofile
# VERSION=1.2.3 overrides the marketing version (CFBundleShortVersionString).
set -euo pipefail
cd "$(dirname "$0")/.."

MODE="${1:-}"
case "$MODE" in
  appstore) METHOD=app-store-connect ;;
  direct) METHOD=developer-id ;;
  *) sed -n '2,13p' "$0"; exit 1 ;;
esac
DESTINATION="export"
[ "${2:-}" = "--upload" ] && DESTINATION=upload

export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
TEAM=BL737F43DS
OUT="$PWD/target/dist"
WORK="$PWD/target/release-build"
# Every upload needs a new build number.
BUILD_NUMBER=$(date +%Y%m%d%H%M)
rm -rf "$WORK"
mkdir -p "$WORK" "$OUT"

AUTH=()
NOTARY=(--keychain-profile xcam-notary)
if [ -n "${ASC_KEY_PATH:-}" ]; then
  AUTH=(-authenticationKeyPath "$ASC_KEY_PATH" -authenticationKeyID "$ASC_KEY_ID" -authenticationKeyIssuerID "$ASC_ISSUER_ID")
  NOTARY=(--key "$ASC_KEY_PATH" --key-id "$ASC_KEY_ID" --issuer "$ASC_ISSUER_ID")
fi
VERSION_SETTING=()
[ -n "${VERSION:-}" ] && VERSION_SETTING=(MARKETING_VERSION="$VERSION")

echo "==> universal engine (Apple silicon + Intel)"
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  cargo build --release --target "$t"
done
lipo -create -output "$WORK/xcam" \
  target/aarch64-apple-darwin/release/xcam target/x86_64-apple-darwin/release/xcam

echo "==> xcodegen"
(cd macos && xcodegen generate --quiet)

echo "==> archive (build $BUILD_NUMBER)"
xcodebuild -project macos/xcam.xcodeproj -scheme xcam -configuration Release \
  -destination 'generic/platform=macOS' -archivePath "$WORK/xcam.xcarchive" \
  -allowProvisioningUpdates ${AUTH[@]+"${AUTH[@]}"} -quiet \
  CURRENT_PROJECT_VERSION="$BUILD_NUMBER" ${VERSION_SETTING[@]+"${VERSION_SETTING[@]}"} XCAM_ENGINE="$WORK/xcam" archive

SIGNING="<key>signingStyle</key><string>automatic</string>"
if [ "$MODE" = direct ] && [ -n "${DEVID_PROFILE:-}" ]; then
  # Install the (Xcode-managed) profile where Xcode looks, so automatic signing
  # uses it with the keychain's Developer ID certificate instead of cloud signing.
  security cms -D -i "$DEVID_PROFILE" > "$WORK/profile.plist"
  UUID=$(/usr/libexec/PlistBuddy -c 'Print UUID' "$WORK/profile.plist")
  for d in "$HOME/Library/MobileDevice/Provisioning Profiles" "$HOME/Library/Developer/Xcode/UserData/Provisioning Profiles"; do
    mkdir -p "$d" && cp "$DEVID_PROFILE" "$d/$UUID.provisionprofile"
  done
fi

cat > "$WORK/ExportOptions.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>method</key><string>$METHOD</string>
  <key>destination</key><string>$DESTINATION</string>
  <key>teamID</key><string>$TEAM</string>
  $SIGNING
</dict>
</plist>
PLIST

echo "==> export ($METHOD, $DESTINATION)"
xcodebuild -exportArchive -archivePath "$WORK/xcam.xcarchive" \
  -exportOptionsPlist "$WORK/ExportOptions.plist" -exportPath "$WORK/export" \
  -allowProvisioningUpdates ${AUTH[@]+"${AUTH[@]}"} -quiet

if [ "$MODE" = appstore ]; then
  if [ "$DESTINATION" = upload ]; then
    # An upload exports nothing locally (no export folder is left behind).
    echo "==> uploaded build $BUILD_NUMBER to App Store Connect"
  else
    rm -rf "$OUT/appstore"
    mv "$WORK/export" "$OUT/appstore"
    echo "==> $(ls "$OUT"/appstore/*.pkg)"
    echo "    upload with: scripts/release.sh appstore --upload  (or the Transporter app)"
  fi
  exit 0
fi

APP="$WORK/export/xcam.app"
VERSION=$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' "$APP/Contents/Info.plist")
DMG="$OUT/xcam-$VERSION.dmg"
echo "==> notarize"
ditto -c -k --keepParent "$APP" "$WORK/xcam.zip"
xcrun notarytool submit "$WORK/xcam.zip" "${NOTARY[@]}" --wait
xcrun stapler staple "$APP"
echo "==> dmg"
rm -f "$DMG"
mkdir -p "$WORK/dmg"
cp -R "$APP" "$WORK/dmg/"
ln -s /Applications "$WORK/dmg/Applications"
hdiutil create -volname xcam -srcfolder "$WORK/dmg" -format UDZO -quiet "$DMG"
codesign --sign "Developer ID Application: Prince Anuragi ($TEAM)" --timestamp "$DMG"
xcrun notarytool submit "$DMG" "${NOTARY[@]}" --wait
xcrun stapler staple "$DMG"
echo "==> $DMG"
