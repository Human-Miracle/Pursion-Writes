// Renders the Pursion Writes app icon master (1024 x 1024 PNG).
//
//   swift scripts/make-icon.swift <out.png>
//
// Original artwork: an off-white rounded square with a dark grey "P" and a
// thin blue caret line beside it. Uses only AppKit and the system font.
import AppKit

let canvas: CGFloat = 1024
// Apple's icon grid: the artwork sits in an 824 pt square with a margin.
let inset: CGFloat = 100
let shape = NSRect(x: inset, y: inset, width: canvas - 2 * inset, height: canvas - 2 * inset)
let corner: CGFloat = 186

let outPath = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "AppIcon-1024.png"

guard let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil,
    pixelsWide: Int(canvas),
    pixelsHigh: Int(canvas),
    bitsPerSample: 8,
    samplesPerPixel: 4,
    hasAlpha: true,
    isPlanar: false,
    colorSpaceName: .deviceRGB,
    bytesPerRow: 0,
    bitsPerPixel: 0
) else {
    fatalError("could not create bitmap")
}
rep.size = NSSize(width: canvas, height: canvas)

guard let context = NSGraphicsContext(bitmapImageRep: rep) else {
    fatalError("could not create graphics context")
}
NSGraphicsContext.current = context
let cg = context.cgContext

// Background: the app's off-white (#F7F7F5), with a faint vertical fade.
let squircle = NSBezierPath(roundedRect: shape, xRadius: corner, yRadius: corner)
squircle.addClip()
let top = NSColor(srgbRed: 0xFB / 255, green: 0xFB / 255, blue: 0xFA / 255, alpha: 1)
let bottom = NSColor(srgbRed: 0xEE / 255, green: 0xEE / 255, blue: 0xEA / 255, alpha: 1)
NSGradient(starting: top, ending: bottom)?.draw(in: shape, angle: -90)

// The "P": dark grey (#2A2A2A) system font, optically centred with the caret.
let letterColor = NSColor(srgbRed: 0x2A / 255, green: 0x2A / 255, blue: 0x2A / 255, alpha: 1)
let font = NSFont.systemFont(ofSize: 560, weight: .semibold)
let attributes: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: letterColor]
let letter = NSAttributedString(string: "P", attributes: attributes)
let letterSize = letter.size()

// Lay out "P" + gap + caret as one group, centred on the canvas.
let caretWidth: CGFloat = 30
let gap: CGFloat = 46
let capHeight = font.capHeight
let groupWidth = letterSize.width + gap + caretWidth
let groupLeft = (canvas - groupWidth) / 2
// Baseline: the line box bottom sits `descender` below the baseline.
let lineBoxHeight = font.ascender - font.descender
let baselineY = (canvas - lineBoxHeight) / 2 - font.descender
let letterOrigin = NSPoint(x: groupLeft, y: baselineY + font.descender)
letter.draw(at: letterOrigin)

// The caret: a thin blue bar as tall as the capitals, sitting on the baseline.
let blue = NSColor(srgbRed: 0x16 / 255, green: 0xA0 / 255, blue: 0xF5 / 255, alpha: 1)
blue.setFill()
let caretX = groupLeft + letterSize.width + gap
let caretRect = NSRect(x: caretX, y: baselineY, width: caretWidth, height: capHeight)
NSBezierPath(roundedRect: caretRect, xRadius: caretWidth / 2, yRadius: caretWidth / 2).fill()

cg.flush()
NSGraphicsContext.current = nil

guard let png = rep.representation(using: .png, properties: [:]) else {
    fatalError("could not encode PNG")
}
try png.write(to: URL(fileURLWithPath: outPath))
print("wrote \(outPath)")
