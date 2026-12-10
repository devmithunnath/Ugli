// swift-tools-version: 6.0
// The bridge test script assembles this package with freshly generated artifacts.
import PackageDescription

let package = Package(
    name: "UgliCoreBridgeTests",
    platforms: [.macOS("26.0")],
    targets: [
        .binaryTarget(name: "UgliCoreFFI", path: "UgliCore.xcframework"),
        .target(
            name: "UgliCore",
            dependencies: ["UgliCoreFFI"],
            linkerSettings: [
                .linkedFramework("SystemConfiguration"), .linkedFramework("Accelerate"),
                .linkedFramework("Metal"), .linkedFramework("MetalKit"),
                .linkedFramework("VideoToolbox"), .linkedFramework("Vision"), .linkedLibrary("c++")
            ]
        ),
        .testTarget(name: "UgliCoreTests", dependencies: ["UgliCore"]),
    ]
)
