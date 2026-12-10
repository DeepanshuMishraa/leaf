#!/bin/bash
set -euo pipefail

build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
target="$(uname -m)-apple-macos13.0"
sources=(src/{pane,rex-layout,simulator,simagent,pane-output,sim-surface}.swift)
if [[ -f src/scrcpy.swift ]]; then
    sources+=(src/scrcpy.swift)
fi

xcrun swiftc -swift-version 5 -target "$target" \
    -parse-as-library -enable-testing -emit-library -emit-module -module-name LeafSim \
    "${sources[@]}" -o "$build/libLeafSim.dylib" -emit-module-path "$build/LeafSim.swiftmodule"
xcrun swiftc -swift-version 5 -target "$target" \
    -I "$build" -L "$build" -lLeafSim -Xlinker -rpath -Xlinker "$build" \
    tests/simulator_flat/main.swift -o "$build/test"
LEAF_SIM_FLAT=1 "$build/test" --flat
LEAF_SIM_FLAT=0 "$build/test"
