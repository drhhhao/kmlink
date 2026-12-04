// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "KMLinkMac",
    platforms: [
        .macOS(.v13),
    ],
    products: [
        .library(name: "KMLinkCore", targets: ["KMLinkCore"]),
        .executable(name: "KMLink", targets: ["KMLinkApp"]),
        .executable(name: "KMLinkSelfTest", targets: ["KMLinkSelfTest"]),
    ],
    targets: [
        .target(
            name: "KMLinkCore",
            linkerSettings: [
                .linkedLibrary("z"),
            ]
        ),
        .executableTarget(
            name: "KMLinkApp",
            dependencies: ["KMLinkCore"],
            linkerSettings: [
                .linkedFramework("AppKit"),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("ApplicationServices"),
                .linkedFramework("Carbon"),
                .linkedFramework("WebKit"),
                .linkedFramework("CoreAudio"),
                .linkedFramework("AudioToolbox"),
            ]
        ),
        .executableTarget(
            name: "KMLinkSelfTest",
            dependencies: ["KMLinkCore"]
        ),
    ]
)
