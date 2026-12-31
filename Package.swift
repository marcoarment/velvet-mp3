// swift-tools-version:5.9
import PackageDescription

// The encoder comes as a compiled framework from the release, so nobody needs Rust to use this package.
// To work on the encoder itself, run swift/build.sh and set VELVET_LOCAL=1.
// The release workflow writes the address and the checksum (tools/stamp.sh).
let encoder: Target = Context.environment["VELVET_LOCAL"] != nil
    ? .binaryTarget(name: "CVelvetMP3", path: "swift/CVelvetMP3.xcframework")
    : .binaryTarget(
        name: "CVelvetMP3",
        url: "https://github.com/marcoarment/velvet-mp3/releases/download/v0.1.0/CVelvetMP3.xcframework.zip",
        checksum: "5d1a1f7a73601c981d3cdcbe183a72d142d92a0a8acbf571fd13ea7646559bc1"
    )

let package = Package(
    name: "VelvetMP3",
    platforms: [.iOS(.v15), .macOS(.v12)],
    products: [.library(name: "VelvetMP3", targets: ["VelvetMP3"])],
    targets: [
        encoder,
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
