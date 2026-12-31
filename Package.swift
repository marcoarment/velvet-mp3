// swift-tools-version:5.9
import PackageDescription

// Run swift/build.sh first: it builds swift/CVelvetMP3.xcframework.
let package = Package(
    name: "VelvetMP3",
    platforms: [.iOS(.v15), .macOS(.v12)],
    products: [.library(name: "VelvetMP3", targets: ["VelvetMP3"])],
    targets: [
        .binaryTarget(name: "CVelvetMP3", path: "swift/CVelvetMP3.xcframework"),
        .target(
            name: "VelvetMP3",
            dependencies: ["CVelvetMP3"],
            path: "swift/Sources/VelvetMP3",
            linkerSettings: [
                .linkedFramework("Foundation"),
            ]
        ),
        .testTarget(name: "VelvetMP3Tests", dependencies: ["VelvetMP3"], path: "swift/Tests/VelvetMP3Tests"),
    ]
)
