// swift-tools-version:6.0
import PackageDescription

let package = Package(
    name: "VerilyAttest",
    platforms: [.iOS(.v17)],
    products: [.library(name: "VerilyAttest", targets: ["VerilyAttest"])],
    dependencies: [.package(path: "../leptoskit_bridge_ffi")],
    targets: [
        .target(
            name: "VerilyAttest",
            dependencies: [.product(name: "LeptosKitBridge", package: "leptoskit_bridge_ffi")],
            path: "apple",
            linkerSettings: [
                .linkedFramework("DeviceCheck"),
                .linkedFramework("Security")
            ]
        )
    ]
)
