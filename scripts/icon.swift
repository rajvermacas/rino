// Draws Rino's icon: swift scripts/icon.swift <size in pixels> <output.png>
// scripts/icon.sh makes assets/Rino.icns with it.
import AppKit

let size = Int(CommandLine.arguments[1])!
let bitmap = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size, bitsPerSample: 8,
    samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
    bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
let context = NSGraphicsContext.current!.cgContext
// Everything below is on a 1024 grid with the origin at the top left.
let scale = CGFloat(size) / 1024
context.translateBy(x: 0, y: CGFloat(size))
context.scaleBy(x: scale, y: -scale)

func p(_ x: CGFloat, _ y: CGFloat) -> NSPoint { NSPoint(x: x, y: y) }
func colour(_ hex: Int) -> NSColor {
    NSColor(
        deviceRed: CGFloat(hex >> 16 & 255) / 255, green: CGFloat(hex >> 8 & 255) / 255,
        blue: CGFloat(hex & 255) / 255, alpha: 1)
}

let tile = NSBezierPath(
    roundedRect: NSRect(x: 100, y: 100, width: 824, height: 824), xRadius: 185, yRadius: 185)
NSGradient(starting: colour(0x3B3F8F), ending: colour(0x14163A))!.draw(in: tile, angle: 90)
tile.addClip()

// The head, facing left, with the neck running off the tile.
let head = NSBezierPath()
head.move(to: p(924, 400))
head.curve(to: p(690, 392), controlPoint1: p(850, 350), controlPoint2: p(760, 360))
head.curve(to: p(470, 520), controlPoint1: p(610, 410), controlPoint2: p(540, 490))
head.curve(to: p(330, 580), controlPoint1: p(420, 540), controlPoint2: p(370, 545))
head.curve(to: p(318, 720), controlPoint1: p(285, 620), controlPoint2: p(285, 690))
head.curve(to: p(500, 742), controlPoint1: p(360, 760), controlPoint2: p(440, 752))
head.curve(to: p(660, 800), controlPoint1: p(570, 735), controlPoint2: p(620, 750))
head.curve(to: p(700, 940), controlPoint1: p(690, 840), controlPoint2: p(700, 890))
head.line(to: p(940, 940))
head.close()
colour(0xC6CBF4).setFill()
head.fill()

// The ear.
let ear = NSBezierPath()
ear.move(to: p(700, 420))
ear.curve(to: p(712, 250), controlPoint1: p(660, 360), controlPoint2: p(670, 290))
ear.curve(to: p(800, 400), controlPoint1: p(780, 280), controlPoint2: p(810, 340))
ear.close()
ear.fill()

// The horns.
colour(0xFFB03A).setFill()
let horn = NSBezierPath()
horn.move(to: p(322, 592))
horn.curve(to: p(236, 330), controlPoint1: p(250, 530), controlPoint2: p(222, 430))
horn.curve(to: p(452, 528), controlPoint1: p(290, 430), controlPoint2: p(360, 490))
horn.curve(to: p(322, 592), controlPoint1: p(405, 545), controlPoint2: p(355, 560))
horn.close()
horn.fill()
let small = NSBezierPath()
small.move(to: p(492, 530))
small.curve(to: p(478, 392), controlPoint1: p(462, 470), controlPoint2: p(462, 430))
small.curve(to: p(590, 470), controlPoint1: p(505, 425), controlPoint2: p(540, 445))
small.close()
small.fill()

// The eye and the nostril.
colour(0x14163A).setFill()
NSBezierPath(ovalIn: NSRect(x: 588, y: 520, width: 48, height: 48)).fill()
NSBezierPath(ovalIn: NSRect(x: 344, y: 630, width: 34, height: 26)).fill()

// Sound, where the cheek is.
colour(0x4A50C4).setStroke()
for (x, half) in [(716, 34), (770, 78), (824, 52), (878, 24)] as [(CGFloat, CGFloat)] {
    let bar = NSBezierPath()
    bar.lineWidth = 28
    bar.lineCapStyle = .round
    bar.move(to: p(x, 610 - half))
    bar.line(to: p(x, 610 + half))
    bar.stroke()
}
try! bitmap.representation(using: .png, properties: [:])!
    .write(to: URL(fileURLWithPath: CommandLine.arguments[2]))
