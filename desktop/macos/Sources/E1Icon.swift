import AppKit
import CoreGraphics

enum E1Icon {
    private static let space = CGColorSpace(name: CGColorSpace.sRGB)!
    private static let artboard: CGFloat = 1024
    private static let warmRed = color(0xFB6022)
    private static let obsidian = [color(0x2B2F3A), color(0x191B22), color(0x0F1116)]
    private static let silver = [color(0xFFFFFF), color(0xE4E9F0), color(0xBAC3D0)]

    private struct Wave {
        let dotX, radius, centerY, width: CGFloat
        let bars: [(x: CGFloat, height: CGFloat)]
    }

    private static let appWave = Wave(dotX: 290, radius: 56, centerY: 512, width: 64,
                                      bars: [(426, 208), (534, 436), (642, 300), (750, 148)])
    private static let smallAppWave = Wave(dotX: 286, radius: 60, centerY: 512, width: 68,
                                           bars: [(426, 224), (534, 452), (642, 312), (750, 160)])
    private static let tinyAppWave = Wave(dotX: 274, radius: 68, centerY: 512, width: 76,
                                          bars: [(430, 248), (550, 484), (670, 332), (790, 176)])
    private static let panelWave = Wave(dotX: 278, radius: 64, centerY: 512, width: 70,
                                        bars: [(423, 232), (537, 472), (651, 328), (765, 168)])

    // All artwork uses a top-left origin. The icon generator and AppKit image
    // drawing handler flip their contexts to match SwiftUI's Canvas.
    static func drawApp(in context: CGContext, size: CGFloat) {
        let scale = size / artboard
        context.saveGState()
        context.scaleBy(x: scale, y: scale)
        let tiny = size <= 16
        let small = size <= 32
        let inset: CGFloat = tiny ? 80 : 100
        let tile = CGRect(x: inset, y: inset, width: artboard - 2 * inset, height: artboard - 2 * inset)
        drawTile(tile, radius: tiny ? 200 : 188, colors: obsidian, shadow: small ? 0 : scale,
                 highlight: small ? 0 : 4, in: context)
        drawWave(tiny ? tinyAppWave : small ? smallAppWave : appWave, in: context,
                 dot: warmRed, bars: silver, shadeDot: !small, glow: !small)
        context.restoreGState()
    }

    static func drawPanel(in context: CGContext, size: CGFloat, live: Bool) {
        let scale = size / artboard
        context.saveGState()
        context.scaleBy(x: scale, y: scale)
        let tile = CGRect(x: 24, y: 24, width: 976, height: 976)
        let colors = live ? [color(0x248EFF), color(0x0874EA), color(0x0052C2)] : obsidian
        drawTile(tile, radius: 229, colors: colors, shadow: 0, highlight: 14, in: context)
        drawWave(panelWave, in: context, dot: warmRed, bars: live ? [color(0xFFFFFF)] : silver, shadeDot: !live)
        context.restoreGState()
    }

    fileprivate static func drawStatus(in context: CGContext, state: E1StatusIcon.State,
                                       dot: CGColor, ink: CGColor, badge: CGColor?) {
        let wave: Wave
        switch state {
        case .syncing:
            // Leave the fourth bar clear of the arrow without dropping it.
            wave = Wave(dotX: 2.4, radius: 1.35, centerY: 8.3, width: 1.50,
                        bars: [(5.25, 6), (7.75, 11.7), (10.25, 8.3), (12.75, 5.1)])
        case .live:
            // Two peaks distinguish active input even when the icon is monochrome.
            wave = Wave(dotX: 3, radius: 1.5, centerY: 9, width: 1.65,
                        bars: [(6.4, 6.65), (9.4, 12.85), (12.4, 5.25), (15.3, 12)])
        case .idle, .attention:
            wave = Wave(dotX: 3, radius: 1.5, centerY: 9, width: 1.65,
                        bars: [(6.4, 6.65), (9.4, 12.85), (12.4, 9.25), (15.3, 5.25)])
        }
        drawWave(wave, in: context, dot: dot, bars: [ink])
        if state == .syncing {
            context.setStrokeColor(ink)
            context.setLineWidth(1.25)
            context.setLineCap(.round)
            context.setLineJoin(.round)
            context.move(to: CGPoint(x: 15.2, y: 10.5))
            context.addLine(to: CGPoint(x: 15.2, y: 15.55))
            context.move(to: CGPoint(x: 13.55, y: 13.9))
            context.addLine(to: CGPoint(x: 15.2, y: 15.55))
            context.addLine(to: CGPoint(x: 16.85, y: 13.9))
            context.strokePath()
        }
        if let badge {
            fill(ellipse(x: 15.2, y: 3.15, radius: 1.85), with: badge, in: context)
        }
    }

    fileprivate static func color(_ rgb: UInt32, alpha: CGFloat = 1) -> CGColor {
        let values = [CGFloat((rgb >> 16) & 255) / 255, CGFloat((rgb >> 8) & 255) / 255,
                      CGFloat(rgb & 255) / 255, alpha]
        return CGColor(colorSpace: space, components: values)!
    }

    private static func drawTile(_ rect: CGRect, radius: CGFloat, colors: [CGColor],
                                 shadow: CGFloat, highlight: CGFloat, in context: CGContext) {
        let path = rounded(rect, radius: radius)
        if shadow > 0 {
            context.saveGState()
            context.setShadow(offset: CGSize(width: 0, height: -18 * shadow), blur: 24 * shadow,
                              color: color(0x000000, alpha: 0.32))
            fill(path, with: colors[2], in: context)
            context.restoreGState()
        }
        let top = CGPoint(x: rect.midX, y: rect.minY + rect.height * 0.18)
        radial(path, colors: colors, stops: [0, 0.55, 1], start: top, end: top,
               radius: rect.height * 0.85, in: context)
        if highlight > 0 {
            context.saveGState()
            context.addPath(rounded(rect.insetBy(dx: highlight / 2, dy: highlight / 2), radius: radius - highlight / 2))
            context.setLineWidth(highlight)
            context.replacePathWithStrokedPath()
            context.clip()
            linear([color(0xFFFFFF, alpha: 0.18), color(0xFFFFFF, alpha: 0.02)], stops: [0, 1],
                   in: context, rect: rect)
            context.restoreGState()
        }
    }

    private static func drawWave(_ wave: Wave, in context: CGContext, dot: CGColor, bars: [CGColor],
                                 shadeDot: Bool = false, glow: Bool = false) {
        let center = CGPoint(x: wave.dotX, y: wave.centerY)
        if glow {
            let radius: CGFloat = 118
            radial(ellipse(x: center.x, y: center.y, radius: radius),
                   colors: [color(0xFF453A, alpha: 0.37), color(0xFF453A, alpha: 0)], stops: [0, 1],
                   start: center, end: center, radius: radius, in: context)
        }
        let dotPath = ellipse(x: center.x, y: center.y, radius: wave.radius)
        if shadeDot {
            let highlight = CGPoint(x: center.x - wave.radius * 0.24, y: center.y - wave.radius * 0.36)
            radial(dotPath, colors: [color(0xFF7A59), warmRed, color(0xFF453A), color(0xC9241B)],
                   stops: [0, 0.42, 0.7, 1], start: highlight, end: highlight,
                   radius: wave.radius * 1.36, in: context)
        } else {
            fill(dotPath, with: dot, in: context)
        }
        for (x, height) in wave.bars {
            let rect = CGRect(x: x - wave.width / 2, y: wave.centerY - height / 2,
                              width: wave.width, height: height)
            let bar = rounded(rect, radius: wave.width / 2)
            if bars.count == 1 {
                fill(bar, with: bars[0], in: context)
            } else {
                context.saveGState()
                context.addPath(bar)
                context.clip()
                linear(bars, stops: [0, 0.65, 1], in: context, rect: rect)
                context.restoreGState()
            }
        }
    }

    private static func fill(_ path: CGPath, with paint: CGColor, in context: CGContext) {
        context.addPath(path)
        context.setFillColor(paint)
        context.fillPath()
    }

    private static func linear(_ colors: [CGColor], stops: [CGFloat], in context: CGContext, rect: CGRect) {
        let gradient = CGGradient(colorsSpace: space, colors: colors as CFArray, locations: stops)!
        context.drawLinearGradient(gradient, start: CGPoint(x: rect.midX, y: rect.minY),
                                   end: CGPoint(x: rect.midX, y: rect.maxY), options: [])
    }

    private static func radial(_ path: CGPath, colors: [CGColor], stops: [CGFloat],
                               start: CGPoint, end: CGPoint, radius: CGFloat, in context: CGContext) {
        context.saveGState()
        context.addPath(path)
        context.clip()
        let gradient = CGGradient(colorsSpace: space, colors: colors as CFArray, locations: stops)!
        context.drawRadialGradient(gradient, startCenter: start, startRadius: 0,
                                   endCenter: end, endRadius: radius, options: [.drawsAfterEndLocation])
        context.restoreGState()
    }

    private static func rounded(_ rect: CGRect, radius: CGFloat) -> CGPath {
        CGPath(roundedRect: rect, cornerWidth: radius, cornerHeight: radius, transform: nil)
    }

    private static func ellipse(x: CGFloat, y: CGFloat, radius: CGFloat) -> CGPath {
        CGPath(ellipseIn: CGRect(x: x - radius, y: y - radius, width: radius * 2, height: radius * 2), transform: nil)
    }
}

struct E1StatusIcon: Hashable {
    enum State: Hashable { case idle, live, syncing, attention }
    let state: State
    let dark: Bool

    init(state: State, dark: Bool) {
        self.state = state
        self.dark = (state == .live || state == .attention) && dark
    }

    @MainActor func makeImage() -> NSImage {
        let template = state == .idle || state == .syncing
        var ink = E1Icon.color(template ? 0x000000 : dark ? 0xF5F5F7 : 0x1D1D1F)
        if state == .live {
            NSAppearance(named: dark ? .darkAqua : .aqua)?.performAsCurrentDrawingAppearance {
                ink = NSColor.systemBlue.cgColor
            }
        }
        let waveInk = ink
        let dot = state == .live ? E1Icon.color(dark ? 0xFF453A : 0xFB6022) : waveInk
        let badge = state == .attention ? E1Icon.color(dark ? 0xFF9F0A : 0xD97706) : nil
        let image = NSImage(size: NSSize(width: 18, height: 18), flipped: true) { rect in
            guard let context = NSGraphicsContext.current?.cgContext else { return false }
            context.saveGState()
            context.translateBy(x: rect.minX, y: rect.minY)
            context.scaleBy(x: rect.width / 18, y: rect.height / 18)
            E1Icon.drawStatus(in: context, state: state, dot: dot, ink: waveInk, badge: badge)
            context.restoreGState()
            return true
        }
        image.isTemplate = template
        image.accessibilityDescription = "E1 Local"
        return image
    }
}
