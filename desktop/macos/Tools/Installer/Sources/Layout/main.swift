import AppKit
import DSStoreKit
import FinderAlias

// Geometry is in Finder points, with the origin at the top left.
// Leave room for the Finder title and path bars even if global preferences
// keep them visible on read-only volumes.
let window = CGRect(x: 180, y: 130, width: 640, height: 480)
let items: [(String, CGPoint)] = [
    ("E1 Local.app", CGPoint(x: 151, y: 174)),
    ("Applications", CGPoint(x: 489, y: 174)),
    ("使用指南.txt", CGPoint(x: 320, y: 332)),
    // In "show hidden files" mode, keep internal assets below the guide.
    (".background", CGPoint(x: 151, y: window.height + 90)),
    (".VolumeIcon.icns", CGPoint(x: 489, y: window.height + 90))
]
let background = ".background/dmg-background.tiff"
let rootRecord = Data([0, 0, 0, 1, 0, 0x2e]) // one UTF-16 character, "."
let iconView = rootRecord + Data("icvltypeicnv".utf8)

struct LayoutError: LocalizedError {
    let errorDescription: String?
    init(_ text: String) { errorDescription = text }
}

func drawBackground(at url: URL) throws {
    let size = window.size
    guard let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size.width * 2), pixelsHigh: Int(size.height * 2),
                                        bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true,
                                        isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0),
          let graphics = NSGraphicsContext(bitmapImageRep: bitmap) else { throw LayoutError("Cannot prepare background") }
    bitmap.size = size
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = graphics
    graphics.cgContext.scaleBy(x: 2, y: 2)
    func color(_ rgb: Int) -> NSColor {
        NSColor(srgbRed: CGFloat((rgb >> 16) & 255) / 255, green: CGFloat((rgb >> 8) & 255) / 255,
                blue: CGFloat(rgb & 255) / 255, alpha: 1)
    }
    func text(_ title: String, at top: CGFloat, font: NSFont, ink: NSColor) {
        let attributes: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: ink]
        let bounds = title.size(withAttributes: attributes)
        title.draw(at: CGPoint(x: round((size.width - bounds.width) / 2), y: size.height - bounds.height - top),
                   withAttributes: attributes)
    }

    let canvas = NSRect(origin: .zero, size: size)
    color(0xf2f4f8).setFill()
    canvas.fill()
    text("安装 E1 Local", at: 25, font: .systemFont(ofSize: 25, weight: .semibold), ink: color(0x1a202b))
    text("将左侧的应用拖到右侧的「应用程序」文件夹", at: 63,
         font: .systemFont(ofSize: 14), ink: color(0x535d6e))
    let panel = NSBezierPath(roundedRect: NSRect(x: 30, y: size.height - 267, width: 580, height: 163), xRadius: 23, yRadius: 23)
    color(0xffffff).setFill()
    panel.fill()
    let arrow = NSBezierPath()
    arrow.lineWidth = 5
    arrow.lineCapStyle = .round
    arrow.lineJoinStyle = .round
    let y = size.height - items[0].1.y
    arrow.move(to: CGPoint(x: 286, y: y))
    arrow.line(to: CGPoint(x: 355, y: y))
    arrow.move(to: CGPoint(x: 340, y: y + 15))
    arrow.line(to: CGPoint(x: 355, y: y))
    arrow.line(to: CGPoint(x: 340, y: y - 15))
    color(0xe65434).setStroke()
    arrow.stroke()
    NSGraphicsContext.restoreGraphicsState()
    guard let data = bitmap.representation(using: .tiff, properties: [.compressionMethod: NSBitmapImageRep.TIFFCompression.lzw.rawValue])
    else { throw LayoutError("Cannot encode installer artwork") }
    try data.write(to: url, options: .withoutOverwriting)
}

// The system's v2 alias may also contain a nested alias for the writable
// disk image (tag 20). It exposes the build path and must never be mounted
// by Finder. Keep only names, dates and paths on the mounted volume (14–19).
// Format reference: https://github.com/al45tair/mac_alias/blob/master/src/mac_alias/alias.py
func volumeAlias(_ raw: Data) throws -> Data {
    let invalid = LayoutError("Unsupported Finder background alias")
    func word(_ offset: Int) -> Int { Int(raw[offset]) << 8 | Int(raw[offset + 1]) }
    let header = 150
    guard raw.count >= header, word(4) == raw.count, word(6) == 2 else { throw invalid }
    var result = Data(raw.prefix(header))
    var cursor = header
    while cursor + 4 <= raw.count {
        let tag = word(cursor), length = word(cursor + 2)
        let next = cursor + 4 + length + length % 2
        guard next <= raw.count else { throw invalid }
        if tag == 0xffff {
            guard length == 0 else { throw invalid }
            result.append(contentsOf: [0xff, 0xff, 0, 0])
            result[4] = UInt8(result.count >> 8)
            result[5] = UInt8(result.count & 255)
            return result
        }
        if (14...19).contains(tag) { result.append(raw[cursor..<next]) }
        cursor = next
    }
    throw invalid
}

func makeLayout(_ root: URL) throws {
    let image = root.appendingPathComponent(background)
    try FileManager.default.createDirectory(at: image.deletingLastPathComponent(), withIntermediateDirectories: false)
    try drawBackground(at: image)
    guard let alias = E1CreateBackgroundAlias(image.path) else { throw LayoutError("Cannot create background alias") }
    var store = DSStore.create()
    try store.insertRecord(.bwsp(.createNew(value: .init(
        containerShowSidebar: false, showPathbar: false, showSidebar: false, showStatusBar: false,
        showTabView: false, showToolbar: false, windowBounds: window))))
    try store.insertRecord(.icvp(.createNew(value: .init(
        backgroundImageAlias: volumeAlias(alias as Data), backgroundType: 2, iconSize: 82, textSize: 13))))
    // icvp configures icon view, but Finder also needs icvl to select it.
    // DSStoreKit has no icvl enum. Reserve an equal-sized, equally sorted
    // entry between bwsp and icvp, then change only its four-character key.
    var view = Record.vSrnRecord.general()
    view.type = .icvo
    view.dataType = .type
    view.value = 0x69636e76 // icnv
    store.insertRecord(.vSrn(view))
    store.insertRecord(.vSrn(.general()))
    for (name, point) in items {
        try store.insertRecord(.Iloc(.createNew(name: name, iconPos: point)))
    }
    let url = root.appendingPathComponent(".DS_Store")
    try store.save(to: url)
    var bytes = try Data(contentsOf: url)
    let reserved = rootRecord + Data("icvotypeicnv".utf8)
    guard let slot = bytes.range(of: reserved),
          slot == bytes.range(of: reserved, options: .backwards) else {
        throw LayoutError("Missing or ambiguous Finder view record")
    }
    bytes.replaceSubrange(slot, with: iconView)
    try bytes.write(to: url)
}

// Check the bytes on the mounted, converted image. This also catches a stale
// alias that happened to work while the writable volume was still present.
func verifyLayout(_ root: URL) throws {
    let data = try Data(contentsOf: root.appendingPathComponent(".DS_Store"))
    guard data.range(of: iconView) != nil else { throw LayoutError("Finder must open in icon view") }
    func blob(_ name: String, _ key: String) throws -> Data {
        let tag = name.data(using: .utf16BigEndian)! + Data((key + "blob").utf8)
        guard let start = data.range(of: tag)?.upperBound, start + 4 <= data.count else {
            throw LayoutError("Missing Finder record \(key) for \(name)")
        }
        let length = data[start..<(start + 4)].reduce(0) { $0 * 256 + Int($1) }
        guard length > 0, start + 4 + length <= data.count else { throw LayoutError("Invalid Finder record length") }
        return data.subdata(in: (start + 4)..<(start + 4 + length))
    }
    for (name, point) in items {
        let record = try blob(name, "Iloc")
        let expected = [UInt32(point.x).bigEndian, UInt32(point.y).bigEndian].withUnsafeBytes { Data($0) }
        guard record.count == 16, record.starts(with: expected) else { throw LayoutError("Incorrect icon location: \(name)") }
    }
    let decoder = PropertyListDecoder()
    let browser = try decoder.decode(Record.bwspRecord.Value.self, from: blob(".", "bwsp"))
    let icons = try decoder.decode(Record.icvpRecord.Value.self, from: blob(".", "icvp"))
    let image = root.appendingPathComponent(background)
    // Finder aliases include the path at creation time. Reject user-specific
    // paths, including temporary mount points beneath an output directory.
    for path in [NSHomeDirectory(), "/Users/", "/private/", "/.layout."] {
        for encoding in [String.Encoding.utf8, .utf16BigEndian, .utf16LittleEndian] {
            if let bytes = path.data(using: encoding), data.range(of: bytes) != nil {
                throw LayoutError("Finder metadata contains a local build path")
            }
        }
    }
    guard browser.windowBounds.equalTo(window), !browser.showSidebar, !browser.showToolbar,
          icons.arrangeBy == "none", icons.iconSize == 82, icons.backgroundType == 2,
          let alias = icons.backgroundImageAlias, try volumeAlias(alias) == alias,
          E1AliasMatches(alias as CFData, image.path),
          NSImage(contentsOf: image)?.size == window.size
    else { throw LayoutError("Installer background, alias or window verification failed") }
    print("Finder layout, positions and mounted background verified")
}

do {
    guard CommandLine.arguments.count == 3 else { throw LayoutError("Usage: Layout create|verify MOUNT_POINT") }
    let volume = URL(fileURLWithPath: CommandLine.arguments[2], isDirectory: true)
    switch CommandLine.arguments[1] {
    case "create": try makeLayout(volume)
    case "verify": try verifyLayout(volume)
    default: throw LayoutError("Unknown layout command")
    }
} catch {
    fputs("Layout: \(error.localizedDescription)\n", stderr)
    exit(1)
}
