// swift-tools-version: 5.9
import PackageDescription

// Packaging only. No dependency is linked into the menu-bar app.
let package = Package(
    name: "E1Installer",
    platforms: [.macOS(.v14)],
    dependencies: [
        .package(url: "https://github.com/chocoford/DSStoreKit.git",
                 revision: "a04cbdaf9c7294e045dc437e92d03bb709a5c335")
    ],
    targets: [
        .target(name: "FinderAlias", linkerSettings: [.linkedFramework("CoreServices")]),
        .executableTarget(name: "Layout", dependencies: ["DSStoreKit", "FinderAlias"])
    ]
)
