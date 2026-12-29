#!/bin/bash
# Runs the unit tests on the Mac itself (no simulator, no window). It copies the files
# that use only Foundation and Observation (service, view models, formatting) and the
# tests into a temporary Swift package and runs `swift test`.
# The full suite with the app host still needs `xcodebuild test` on a simulator.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
pkg="$(mktemp -d)"
trap 'rm -rf "$pkg"' EXIT
mkdir -p "$pkg/Sources/Birdsong" "$pkg/Tests/BirdsongTests"
cp "$here"/Birdsong/Service/*.swift "$here"/Birdsong/Design/Formatting.swift "$here"/Birdsong/App/AppModel.swift \
   "$here"/Birdsong/Features/*/*ViewModel.swift "$pkg/Sources/Birdsong/"
cp "$here"/BirdsongTests/*.swift "$pkg/Tests/BirdsongTests/"
cat > "$pkg/Package.swift" <<'SPM'
// swift-tools-version:6.0
import PackageDescription
let package = Package(name: "Birdsong", platforms: [.macOS(.v14)],
  targets: [.target(name: "Birdsong"), .testTarget(name: "BirdsongTests", dependencies: ["Birdsong"])])
SPM
cd "$pkg" && swift test "$@"
