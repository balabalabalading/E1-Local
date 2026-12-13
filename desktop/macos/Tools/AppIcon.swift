import Foundation
import CoreGraphics
import ImageIO
import UniformTypeIdentifiers

@main
enum AppIconGenerator {
    static func main() {
        let root = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
        let space = CGColorSpace(name: CGColorSpace.sRGB)!
        for side in [16, 32, 128, 256, 512] {
            for retina in [false, true] {
                let size = side * (retina ? 2 : 1)
                let path = root.appendingPathComponent("icon_\(side)x\(side)" + (retina ? "@2x" : "") + ".png")
                let context = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
                                        space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
                context.translateBy(x: 0, y: CGFloat(size))
                context.scaleBy(x: 1, y: -1)
                E1Icon.drawApp(in: context, size: CGFloat(size))
                let destination = CGImageDestinationCreateWithURL(path as CFURL, UTType.png.identifier as CFString, 1, nil)!
                CGImageDestinationAddImage(destination, context.makeImage()!, nil)
                precondition(CGImageDestinationFinalize(destination))
            }
        }
    }
}
