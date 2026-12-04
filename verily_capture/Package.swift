// swift-tools-version:6.0
import PackageDescription

let package = Package(
    name: "VerilyCapture",
    platforms: [.iOS(.v17)],
    products: [.library(name: "VerilyCapture", targets: ["VerilyCapture"])],
    dependencies: [.package(path: "../leptoskit_bridge_ffi")],
    targets: [
        .target(
            name: "VerilyCapture",
            dependencies: [.product(name: "LeptosKitBridge", package: "leptoskit_bridge_ffi")],
            path: "apple",
            linkerSettings: [
                .linkedFramework("AVFoundation"),
                .linkedFramework("CoreLocation"),
                .linkedFramework("CoreMotion")
            ]
        )
    ]
)
