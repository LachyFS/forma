#!/usr/bin/env swift
// The canonical, deterministic vector definition of the Meshmallow app icon.
// Run from any directory: swift /path/to/meshmallow/scripts/generate-icon.swift [output-directory]
// Only small raster sizes receive optical stroke adjustment. The SVG is the vector master.
import Foundation
import CoreGraphics
import ImageIO
import UniformTypeIdentifiers

struct IconError: Error, CustomStringConvertible {
    let description: String
    init(_ description: String) { self.description = description }
}

let fileManager = FileManager.default
let source = URL(fileURLWithPath: CommandLine.arguments[0]).standardizedFileURL
let output = CommandLine.arguments.count == 2
    ? URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true).standardizedFileURL
    : source.deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("assets", isDirectory: true)

// A soft marshmallow (a short, slightly pillowy cylinder) wrapped in a quad
// mesh: the "mesh" and the "mallow" of the name. Charcoal tile, near-white body,
// the editor's teal for the mesh lines.
let tile = "1B1E21"
let tileEdge = "39413F"
let line = "2F8270"
let topFill = "FCFAFA"
let sideFill = "E9DEE2"
let cx: CGFloat = 512, rx: CGFloat = 244, ry: CGFloat = 100
let yTop: CGFloat = 372, yBottom: CGFloat = 652, bulge: CGFloat = 34
let verticals: [CGFloat] = [38, 64, 90, 116, 142].map { $0 * .pi / 180 }
let rings: [CGFloat] = [0.5]

func color(_ hex: String) -> CGColor {
    let bits = UInt32(hex, radix: 16)!
    return CGColor(srgbRed: CGFloat((bits >> 16) & 255) / 255,
                   green: CGFloat((bits >> 8) & 255) / 255,
                   blue: CGFloat(bits & 255) / 255, alpha: 1)
}

func ellipseTransform(_ y: CGFloat, scale: CGFloat = 1) -> CGAffineTransform {
    CGAffineTransform(translationX: cx, y: y).scaledBy(x: rx * scale, y: ry * scale)
}

/// The visible side: between the top ellipse's front half and the bottom's.
func sidePath() -> CGPath {
    let path = CGMutablePath()
    path.move(to: CGPoint(x: cx - rx, y: yTop))
    path.addQuadCurve(to: CGPoint(x: cx - rx, y: yBottom),
                      control: CGPoint(x: cx - rx - bulge, y: (yTop + yBottom) / 2))
    path.addRelativeArc(center: .zero, radius: 1, startAngle: .pi, delta: -.pi,
                        transform: ellipseTransform(yBottom))
    path.addQuadCurve(to: CGPoint(x: cx + rx, y: yTop),
                      control: CGPoint(x: cx + rx + bulge, y: (yTop + yBottom) / 2))
    path.addRelativeArc(center: .zero, radius: 1, startAngle: 0, delta: .pi,
                        transform: ellipseTransform(yTop))
    path.closeSubpath()
    return path
}

func topPath(scale: CGFloat = 1) -> CGPath {
    let path = CGMutablePath()
    path.addEllipse(in: CGRect(x: -1, y: -1, width: 2, height: 2), transform: ellipseTransform(yTop, scale: scale))
    return path
}

/// Mesh lines: verticals down the side, a ring around it, a ring on the top.
func meshPath() -> CGPath {
    let path = CGMutablePath()
    for angle in verticals {
        let x = cx + rx * cos(angle)
        let lift = ry * sin(angle)
        path.move(to: CGPoint(x: x, y: yTop + lift))
        path.addLine(to: CGPoint(x: x, y: yBottom + lift))
    }
    for t in rings {
        let y = yTop + (yBottom - yTop) * t
        let widen = 1 + bulge * 2 * t * (1 - t) / rx
        path.move(to: CGPoint(x: cx + rx * widen, y: y))
        path.addRelativeArc(center: .zero, radius: 1, startAngle: 0, delta: .pi,
                            transform: CGAffineTransform(translationX: cx, y: y).scaledBy(x: rx * widen, y: ry))
    }
    // The cap reads like a cylinder's mesh: an inner ring and spokes that
    // continue the side's vertical edges.
    path.addEllipse(in: CGRect(x: -1, y: -1, width: 2, height: 2), transform: ellipseTransform(yTop, scale: 0.46))
    for angle in verticals + verticals.map({ $0 + .pi }) {
        path.move(to: CGPoint(x: cx + rx * 0.46 * cos(angle), y: yTop + ry * 0.46 * sin(angle)))
        path.addLine(to: CGPoint(x: cx + rx * cos(angle), y: yTop + ry * sin(angle)))
    }
    return path
}

func f(_ v: CGFloat) -> String { String(format: "%.1f", Double(v)) }

func vectorMaster() -> String {
    let mid = (yTop + yBottom) / 2
    let side = "M\(f(cx - rx)) \(f(yTop)) Q\(f(cx - rx - bulge)) \(f(mid)) \(f(cx - rx)) \(f(yBottom)) "
        + "A\(f(rx)) \(f(ry)) 0 0 0 \(f(cx + rx)) \(f(yBottom)) "
        + "Q\(f(cx + rx + bulge)) \(f(mid)) \(f(cx + rx)) \(f(yTop)) "
        + "A\(f(rx)) \(f(ry)) 0 0 1 \(f(cx - rx)) \(f(yTop)) Z"
    var mesh = verticals.map { angle -> String in
        let x = cx + rx * cos(angle), lift = ry * sin(angle)
        return "M\(f(x)) \(f(yTop + lift)) L\(f(x)) \(f(yBottom + lift))"
    }
    for t in rings {
        let y = yTop + (yBottom - yTop) * t
        let r = rx * (1 + bulge * 2 * t * (1 - t) / rx)
        mesh.append("M\(f(cx + r)) \(f(y)) A\(f(r)) \(f(ry)) 0 0 1 \(f(cx - r)) \(f(y))")
    }
    for angle in verticals + verticals.map({ $0 + .pi }) {
        mesh.append("M\(f(cx + rx * 0.46 * cos(angle))) \(f(yTop + ry * 0.46 * sin(angle))) L\(f(cx + rx * cos(angle))) \(f(yTop + ry * sin(angle)))")
    }
    return """
    <svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024" role="img" aria-labelledby="title description">
      <title id="title">Meshmallow</title>
      <desc id="description">A soft marshmallow wrapped in a teal quad mesh on a rounded charcoal tile.</desc>
      <!-- Generated by scripts/generate-icon.swift; the script is the canonical source. -->
      <rect x="64" y="64" width="896" height="896" rx="200" fill="#\(tile)" stroke="#\(tileEdge)" stroke-width="2"/>
      <path d="\(side)" fill="#\(sideFill)"/>
      <ellipse cx="\(f(cx))" cy="\(f(yTop))" rx="\(f(rx))" ry="\(f(ry))" fill="#\(topFill)"/>
      <g fill="none" stroke="#\(line)" stroke-width="18" stroke-linejoin="round" stroke-linecap="round">
        <path d="\(mesh.joined(separator: " "))"/>
        <ellipse cx="\(f(cx))" cy="\(f(yTop))" rx="\(f(rx * 0.46))" ry="\(f(ry * 0.46))"/>
        <path d="\(side)"/>
        <ellipse cx="\(f(cx))" cy="\(f(yTop))" rx="\(f(rx))" ry="\(f(ry))"/>
      </g>
    </svg>

    """
}

func render(size: Int) throws -> CGImage {
    guard let context = CGContext(data: nil, width: size, height: size,
        bitsPerComponent: 8, bytesPerRow: size * 4,
        space: CGColorSpace(name: CGColorSpace.sRGB)!,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
    else { throw IconError("Could not allocate the \(size) px icon canvas") }
    let scale = CGFloat(size) / 1024
    context.translateBy(x: 0, y: CGFloat(size))
    context.scaleBy(x: scale, y: -scale)
    context.setShouldAntialias(true)
    context.setAllowsAntialiasing(true)
    let tilePath = CGPath(roundedRect: CGRect(x: 64, y: 64, width: 896, height: 896),
                          cornerWidth: 200, cornerHeight: 200, transform: nil)
    context.addPath(tilePath)
    context.setFillColor(color(tile))
    context.fillPath()
    // The tile's fine edge helps its outline remain visible on dark desktops.
    context.addPath(tilePath)
    context.setStrokeColor(color(tileEdge))
    context.setLineWidth(max(2, 0.4 / scale))
    context.strokePath()
    context.addPath(sidePath())
    context.setFillColor(color(sideFill))
    context.fillPath()
    context.addPath(topPath())
    context.setFillColor(color(topFill))
    context.fillPath()
    context.setStrokeColor(color(line))
    context.setLineJoin(.round)
    context.setLineCap(.round)
    // Small sizes drop the inner mesh and keep a heavier outline, so the
    // marshmallow still reads at 16 and 32 pixels.
    if size >= 64 {
        context.setLineWidth(max(18, 0.9 / scale))
        context.addPath(meshPath())
        context.strokePath()
    } else {
        context.setLineWidth(max(18, 1.1 / scale))
        context.move(to: CGPoint(x: cx, y: yTop + ry))
        context.addLine(to: CGPoint(x: cx, y: yBottom + ry))
        context.strokePath()
    }
    context.setLineWidth(max(18, 1.1 / scale))
    context.addPath(sidePath())
    context.addPath(topPath())
    context.strokePath()
    guard let image = context.makeImage() else { throw IconError("Could not finalize icon image") }
    return image
}

func writePNG(_ image: CGImage, to url: URL) throws {
    guard let destination = CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil)
    else { throw IconError("Could not create \(url.path)") }
    CGImageDestinationAddImage(destination, image, nil)
    guard CGImageDestinationFinalize(destination) else { throw IconError("Could not encode \(url.path)") }
}

func generate() throws {
    guard CommandLine.arguments.count <= 2 else { throw IconError("Usage: generate-icon.swift [output-directory]") }
    try fileManager.createDirectory(at: output, withIntermediateDirectories: true)
    let temporary = fileManager.temporaryDirectory.appendingPathComponent("meshmallow-icon-\(UUID().uuidString)", isDirectory: true)
    let iconset = temporary.appendingPathComponent("Meshmallow.iconset", isDirectory: true)
    try fileManager.createDirectory(at: iconset, withIntermediateDirectories: true)
    defer { try? fileManager.removeItem(at: temporary) }
    let sizes: [(String, Int)] = [
        ("icon_16x16.png", 16), ("icon_16x16@2x.png", 32),
        ("icon_32x32.png", 32), ("icon_32x32@2x.png", 64),
        ("icon_128x128.png", 128), ("icon_128x128@2x.png", 256),
        ("icon_256x256.png", 256), ("icon_256x256@2x.png", 512),
        ("icon_512x512.png", 512), ("icon_512x512@2x.png", 1024),
    ]
    var renders: [Int: CGImage] = [:]
    for (name, size) in sizes {
        let image: CGImage
        if let cached = renders[size] { image = cached }
        else { image = try render(size: size); renders[size] = image }
        try writePNG(image, to: iconset.appendingPathComponent(name))
    }
    let icns = temporary.appendingPathComponent("Meshmallow.icns")
    let iconutil = Process()
    iconutil.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
    iconutil.arguments = ["--convert", "icns", "--output", icns.path, iconset.path]
    try iconutil.run()
    iconutil.waitUntilExit()
    guard iconutil.terminationStatus == 0 else { throw IconError("iconutil exited with \(iconutil.terminationStatus)") }
    try Data(contentsOf: icns).write(to: output.appendingPathComponent("Meshmallow.icns"), options: .atomic)
    try Data(contentsOf: iconset.appendingPathComponent("icon_512x512@2x.png"))
        .write(to: output.appendingPathComponent("Meshmallow.png"), options: .atomic)
    try vectorMaster().write(to: output.appendingPathComponent("Meshmallow.svg"), atomically: true, encoding: .utf8)
    // A small native-size reference makes optical adjustments straightforward to inspect.
    try Data(contentsOf: iconset.appendingPathComponent("icon_32x32@2x.png"))
        .write(to: output.appendingPathComponent("Meshmallow-64.png"), options: .atomic)
    print("Generated Meshmallow.svg, Meshmallow.png, Meshmallow-64.png and Meshmallow.icns in \(output.path)")
}

do { try generate() }
catch { fputs("Meshmallow icon: \(error)\n", stderr); exit(1) }
