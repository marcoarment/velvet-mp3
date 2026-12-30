// swift-tools-version:5.9
import PackageDescription

// Run swift/build.sh first: it builds swift/CFMP3.xcframework.
let package = Package(
    name: "FMP3",
    platforms: [.iOS(.v15), .macOS(.v12)],
    products: [.library(name: "FMP3", targets: ["FMP3"])],
    targets: [
        .binaryTarget(name: "CFMP3", path: "swift/CFMP3.xcframework"),
        .target(
            name: "FMP3",
            dependencies: ["CFMP3"],
            path: "swift/Sources/FMP3",
            linkerSettings: [
                .linkedFramework("Foundation"),
            ]
        ),
        .testTarget(name: "FMP3Tests", dependencies: ["FMP3"], path: "swift/Tests/FMP3Tests"),
    ]
)
