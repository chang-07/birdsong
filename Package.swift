// swift-tools-version: 6.0
import PackageDescription

// No third-party dependencies: SwiftUI for the interface, Network.framework for
// IMAP, URLSession for the Matrix client-server API, and the system SQLite.
let package = Package(
    name: "Omnibox",
    platforms: [.macOS(.v14)],
    targets: [
        // Matrix end-to-end encryption, built by scripts/build-crypto.sh.
        // Olm and Megolm are not things to hand-roll; this is the same crypto
        // Element ships, built for macOS because their prebuilt package is iOS
        // only. Omnibox keeps its own sync loop and hands off just encryption.
        .target(name: "MatrixSDKCryptoFFI"),
        .target(
            name: "MatrixSDKCrypto",
            dependencies: ["MatrixSDKCryptoFFI"],
            swiftSettings: [.swiftLanguageMode(.v5)],
            linkerSettings: [
                .unsafeFlags(["-L", "Vendor", "-lmatrix_sdk_crypto_ffi"]),
                .linkedLibrary("resolv"),
                .linkedFramework("SystemConfiguration"),
            ]
        ),
        .target(name: "OmniboxKit", dependencies: ["MatrixSDKCrypto"]),
        .executableTarget(
            name: "Omnibox",
            dependencies: ["OmniboxKit"],
            linkerSettings: [.unsafeFlags(["-Xlinker", "-sectcreate", "-Xlinker", "__TEXT",
                                           "-Xlinker", "__info_plist", "-Xlinker", "Resources/Info.plist"])]
        ),
        // Headless CLI: the agent's read/draft interface and the human's
        // approval surface, sharing the app's store.
        .executableTarget(name: "OmniboxCLI", dependencies: ["OmniboxKit"]),
        .testTarget(name: "OmniboxKitTests", dependencies: ["OmniboxKit", "MatrixSDKCrypto"]),
    ]
)
