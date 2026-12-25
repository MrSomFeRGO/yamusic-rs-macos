#!/bin/bash
# Собирает .app, .dmg и .zip из уже собранного target/release/yamusic-rs.
# --build — сначала cargo build --release; --fast — сборка с профилем fast;
# --rev N — ревизия форка (иначе MACOS_REV или 1); --universal — сборка aarch64 и x86_64,
# склейка lipo и yamusic-rs-universal.dmg (с --no-build берутся готовые бинарники
# из target/<arch>-apple-darwin/<профиль>); --no-dmg — только .app.
# Значок рисуется из packaging/macos/AppIcon.svg (или icons/app.svg): rsvg-convert либо sips —
# qlmanage на macOS 15 отдаёт картинку половинного размера и теряет чёрный фон.
# Подпись: SIGN_IDENTITY (Developer ID с --timestamp или самоподписанный сертификат
# без него), без неё — ad-hoc, только для проверки.
# VERIFY_RELEASE=true требует Universal и проверяет подпись ZIP перед публикацией.
# Результат: target/macos/Яндекс Музыка RS.app, yamusic-rs-<arch>.dmg и yamusic-rs-macos-<arch>.zip.
set -euo pipefail
cd "$(dirname "$0")/.."

BUILD=0
UNIVERSAL=0
DMG=1
NO_BUILD=0
PROFILE=release
REV=${MACOS_REV-1}
while [ "$#" -gt 0 ]; do
  case "$1" in
    --build) BUILD=1 ;;
    --fast) PROFILE=fast; BUILD=1 ;;
    --no-build) NO_BUILD=1 ;;
    --universal) UNIVERSAL=1 ;;
    --no-dmg) DMG=0 ;;
    --rev)
      [ "$#" -ge 2 ] || { echo "Укажите ревизию после --rev" >&2; exit 1; }
      REV=$2
      shift
      ;;
    *) echo "Неизвестный флаг: $1 (--build, --fast, --no-build, --universal, --no-dmg, --rev N)" >&2; exit 1 ;;
  esac
  shift
done
if [ "${VERIFY_RELEASE:-}" = true ] && { [ -z "${SIGN_IDENTITY:-}" ] || [ "$UNIVERSAL" != 1 ] || [ "$DMG" != 1 ]; }; then
  echo "Для релиза нужны SIGN_IDENTITY, Universal и ZIP" >&2
  exit 1
fi
if [ "$NO_BUILD" = 1 ]; then
  BUILD=0
elif [ "$UNIVERSAL" = 1 ]; then
  BUILD=1
fi

VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
if [[ ! "$VERSION" =~ ^([1-9][0-9]?)\.(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)$ ]]; then
  echo "Неверная версия в Cargo.toml: $VERSION (X=1..99, Y,Z=0..99)" >&2
  exit 1
fi
X=${BASH_REMATCH[1]} Y=${BASH_REMATCH[2]} Z=${BASH_REMATCH[3]}
if [[ ! "$REV" =~ ^[1-9][0-9]?$ ]]; then
  echo "Неверная ревизия macOS: $REV (N=1..99)" >&2
  exit 1
fi
BUILD_VERSION="$((X * 100 + Y)).${Z}.${REV}"
export YAMUSIC_MACOS_VERSION="${VERSION}-${REV}"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-12.0}"
TARGET_DIR="${CARGO_TARGET_DIR:-target}"
OUT=target/macos
APP="$OUT/Яндекс Музыка RS.app"
mkdir -p "$OUT"

if [ "$UNIVERSAL" = 1 ]; then
  ARCH=universal
  if [ "$BUILD" = 1 ]; then
    cargo build --profile "$PROFILE" --target aarch64-apple-darwin
    cargo build --profile "$PROFILE" --target x86_64-apple-darwin
  fi
  ARM="$TARGET_DIR/aarch64-apple-darwin/$PROFILE/yamusic-rs"
  X86="$TARGET_DIR/x86_64-apple-darwin/$PROFILE/yamusic-rs"
  for bin in "$ARM" "$X86"; do
    [ -x "$bin" ] || { echo "Нет $bin: уберите --no-build" >&2; exit 1; }
  done
  BIN="$OUT/yamusic-rs-universal"
  lipo -create -output "$BIN" "$ARM" "$X86"
else
  ARCH=$(uname -m)
  if [ "$BUILD" = 1 ]; then
    cargo build --profile "$PROFILE"
  fi
  BIN="$TARGET_DIR/$PROFILE/yamusic-rs"
  [ -x "$BIN" ] || { echo "Нет $BIN: запустите с --build или --fast без --no-build" >&2; exit 1; }
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
install -m755 "$BIN" "$APP/Contents/MacOS/yamusic-rs"
sed -e "s/__VERSION__/$VERSION/g" -e "s/__BUILD_VERSION__/$BUILD_VERSION/g" packaging/macos/Info.plist > "$APP/Contents/Info.plist"
plutil -insert CFBundleURLTypes -json '[{"CFBundleURLName":"io.github.spolzermod.yamusic-rs","CFBundleTypeRole":"Viewer","CFBundleURLSchemes":["yandexmusic"]}]' "$APP/Contents/Info.plist"
install -m644 LICENSE "$APP/Contents/Resources/LICENSE"

ICONSET="$OUT/AppIcon.iconset"
BASE="$OUT/icon-1024.png"
ICON=packaging/macos/AppIcon.svg
[ -f "$ICON" ] || ICON=icons/app.svg
rm -rf "$ICONSET"
mkdir -p "$ICONSET"
if command -v rsvg-convert >/dev/null; then
  rsvg-convert -w 1024 -h 1024 "$ICON" -o "$BASE"
elif ! sips -s format png -z 1024 1024 "$ICON" --out "$BASE" >/dev/null 2>&1; then
  sips -z 1024 1024 packaging/icons/256.png --out "$BASE" >/dev/null
fi
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$BASE" --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
  sips -z "$((size * 2))" "$((size * 2))" "$BASE" --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$ICONSET" "$BASE"

if [ -n "${SIGN_IDENTITY:-}" ]; then
  case "$SIGN_IDENTITY" in
    "Developer ID Application:"*)
      codesign --force --deep --options runtime --timestamp --sign "$SIGN_IDENTITY" "$APP"
      ;;
    *)
      # Самоподписанный сертификат: timestamp-сервер Apple принимает только Developer ID.
      codesign --force --deep --sign "$SIGN_IDENTITY" "$APP"
      ;;
  esac
else
  codesign --force --deep --sign - "$APP"
fi

verify_release_zip() (
  local dir app arch archs fingerprint pin
  dir=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/yamusic-verify.XXXXXXXX")
  trap 'rm -rf "$dir"' EXIT
  ditto -x -k "$1" "$dir/unpacked"
  app="$dir/unpacked/$(basename "$APP")"
  codesign --verify --deep --strict --all-architectures "$app"
  lipo "$app/Contents/MacOS/yamusic-rs" -verify_arch arm64 x86_64
  archs=$(lipo -archs "$app/Contents/MacOS/yamusic-rs")
  [ -n "$archs" ] || exit 1
  pin=$(sed -nE 's/^const SIGN_CERT_SHA256: &str = "([a-f0-9]{64})";$/\1/p' src/platform/update.rs)
  [[ $pin =~ ^[a-f0-9]{64}$ ]] || { echo "Не найден SHA-256 сертификата обновления" >&2; exit 1; }
  for arch in $archs; do
    codesign --display --arch "$arch" --extract-certificates="$dir/$arch-" "$app"
    fingerprint=$(shasum -a 256 "$dir/$arch-0" | cut -d' ' -f1)
    if [ "$fingerprint" != "$pin" ]; then
      echo "SHA-256 сертификата $arch не совпадает с src/platform/update.rs" >&2
      exit 1
    fi
  done
)

if [ "$DMG" = 1 ]; then
  ZIP="$OUT/yamusic-rs-macos-${ARCH}.zip"
  rm -f "$ZIP"
  ditto -c -k --sequesterRsrc --keepParent "$APP" "$ZIP"
  if [ "${VERIFY_RELEASE:-}" = true ]; then
    verify_release_zip "$ZIP"
  fi
  STAGE="$OUT/dmg"
  DMG="$OUT/yamusic-rs-${ARCH}.dmg"
  rm -rf "$STAGE"
  mkdir -p "$STAGE"
  ditto "$APP" "$STAGE/$(basename "$APP")"
  ln -s /Applications "$STAGE/Applications"
  hdiutil create -quiet -volname "Яндекс Музыка RS" -srcfolder "$STAGE" -ov -format UDZO "$DMG"
  rm -rf "$STAGE"
  ls -l "$APP" "$DMG" "$ZIP"
else
  ls -l "$APP"
fi
