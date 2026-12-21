#!/usr/bin/env bash
# Builds Ratspeak Core for an iPhone: the `release` configuration (the one
# every memory measurement uses), signed automatically with the project's team,
# with the RatspeakCoreTunnel packet tunnel embedded, then prints the .app.
# Builds for any iPhone, so none needs to be connected; Xcode registers what
# signing needs (-allowProvisioningUpdates).
#   build-device.sh [--debug] [--bundle-id ID] [--team ID] [--no-multicast]
#                   [--derived-data DIR] [--no-memory-log]
# --bundle-id replaces the project's RATSPEAK_BUNDLE_ID, the one setting every
# identifier comes from (src-tauri/gen/apple/project.yml). --team signs with
# another paid team. --no-multicast drops the tunnel's multicast entitlement,
# which Apple grants per team on request: without it AutoInterface and Local
# Network discovery do not work. CARGO_TARGET_DIR is
# passed to cargo. These are test builds: the tunnel keeps its memory log
# (RATSPEAK_MEMORY_LOG=YES) unless --no-memory-log builds it as a release would.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(dirname "$here")

configuration=release
memory_log=YES
multicast=YES
settings=()
derived=${RATSPEAK_IOS_DERIVED_DATA:-$repo/target/ios-derived-data}
while [[ $# -gt 0 ]]; do
    case "$1" in
        --debug) configuration=debug; shift ;;
        --bundle-id) settings+=("RATSPEAK_BUNDLE_ID=$2"); shift 2 ;;
        --team) settings+=("DEVELOPMENT_TEAM=$2"); shift 2 ;;
        --no-multicast) multicast=NO; shift ;;
        --derived-data) derived=$2; shift 2 ;;
        --no-memory-log) memory_log=NO; shift ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
done
case "$derived" in /*) ;; *) derived="$PWD/$derived" ;; esac
settings+=("RATSPEAK_MEMORY_LOG=$memory_log")
if [[ "$multicast" == NO ]]; then
    # A command-line setting reaches every target, so each finds its copy by name.
    entitlements="$derived/entitlements"
    mkdir -p "$entitlements"
    for target in ratspeak-core_iOS RatspeakCoreTunnel; do
        cp "$repo/src-tauri/gen/apple/$target/$target.entitlements" "$entitlements/"
    done
    /usr/libexec/PlistBuddy -c 'Delete :com.apple.developer.networking.multicast' \
        "$entitlements/RatspeakCoreTunnel.entitlements"
    settings+=("CODE_SIGN_ENTITLEMENTS=$entitlements/\$(TARGET_NAME).entitlements")
fi

project="$repo/src-tauri/gen/apple/ratspeak-core.xcodeproj"
xcodebuild -project "$project" -scheme ratspeak-core_iOS -configuration "$configuration" \
    -destination 'generic/platform=iOS' -derivedDataPath "$derived" -allowProvisioningUpdates \
    ${settings[@]+"${settings[@]}"} build

app="$derived/Build/Products/$configuration-iphoneos/Ratspeak Core.app"
tunnel="$app/PlugIns/RatspeakCoreTunnel.appex"
[[ -d "$tunnel" ]] || { echo "the tunnel is not embedded: $tunnel" >&2; exit 1; }
for bundle in "$app" "$tunnel"; do
    codesign --verify --strict "$bundle"
    codesign -d --entitlements - --xml "$bundle" 2>/dev/null | plutil -p - |
        grep -q packet-tunnel-provider || { echo "no packet tunnel entitlement: $bundle" >&2; exit 1; }
done
du -sh "$app" "$tunnel" | awk '{print "  " $0}'
echo "$app"
