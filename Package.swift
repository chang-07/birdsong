// swift-tools-version: 6.0
import PackageDescription

// No third-party dependencies: SwiftUI for the interface, Network.framework for
// IMAP and SMTP, URLSession for the Matrix client-server API, system SQLite.
let package = Package(
    name: "Omnibox",
    platforms: [.macOS(.v14)],
    targets: [
        .target(name: "OmniboxKit"),
        .executableTarget(
            name: "Omnibox",
            dependencies: ["OmniboxKit"],
            linkerSettings: [.unsafeFlags(["-Xlinker", "-sectcreate", "-Xlinker", "__TEXT",
                                           "-Xlinker", "__info_plist", "-Xlinker", "Resources/Info.plist"])]
        ),
        .testTarget(name: "OmniboxKitTests", dependencies: ["OmniboxKit"]),
    ]
)
