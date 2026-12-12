#!/bin/bash
# Build, sign and install /Applications/xcam.app (SwiftUI app + Rust engine + camera extension).
# Usage: ./build.sh            build and copy to /Applications
#        ./build.sh --no-install
set -euo pipefail
cd "$(dirname "$0")"

export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
BUILD_DIR="$PWD/target/xcode"

echo "==> cargo build --release"
cargo build --release

echo "==> xcodegen"
(cd macos && xcodegen generate --quiet)

# The build number is the time the camera extension's code last changed. The
# app replaces the installed extension only when this differs, because macOS
# can drop a camera extension that is replaced while running until a restart.
newest=$(find macos/CameraExtension -type f -exec stat -f %m {} + | sort -n | tail -1)
BUILD_NUMBER=$(date -r "$newest" +%Y%m%d%H%M)

echo "==> xcodebuild (Release, automatic signing, build $BUILD_NUMBER)"
xcodebuild -project macos/xcam.xcodeproj -scheme xcam -configuration Release \
  -derivedDataPath "$BUILD_DIR" -allowProvisioningUpdates -allowProvisioningDeviceRegistration -quiet \
  CURRENT_PROJECT_VERSION="$BUILD_NUMBER" build

APP="$BUILD_DIR/Build/Products/Release/xcam.app"
codesign --verify --deep --strict "$APP"
echo "==> built $APP"

if [ "${1:-}" != "--no-install" ]; then
  # Quit a running copy (it stops its engine cleanly), then replace it.
  osascript -e 'tell application id "dev.prix.xcam" to quit' 2>/dev/null || true
  for _ in $(seq 50); do pgrep -qx xcam || break; sleep 0.1; done
  rm -rf /Applications/xcam.app
  cp -R "$APP" /Applications/
  echo "==> installed /Applications/xcam.app"
  open /Applications/xcam.app
  echo "==> launched; xcam is in the menu bar"
fi
