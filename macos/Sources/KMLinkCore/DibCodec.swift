import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// Parsed Windows DIB header structure (exact port of `clip.rs::dib_head`).
public struct DibInfo: Equatable, Sendable {
    public let width: Int32
    /// Negative means top-down.
    public let height: Int32
    public let bitCount: UInt16
    public let compression: UInt32
    public let paletteOffset: Int
    public let bitsOffset: Int
    public let bitsLen: Int
}

public enum DibCodec {
    public static func parseHeader(_ data: Data) -> DibInfo? {
        guard data.count >= 40 else { return nil }
        func u32(_ off: Int) -> UInt32 {
            data.withUnsafeBytes { ptr in
                var v: UInt32 = 0
                memcpy(&v, ptr.baseAddress!.advanced(by: off), 4)
                return UInt32(littleEndian: v)
            }
        }
        func u16(_ off: Int) -> UInt16 {
            data.withUnsafeBytes { ptr in
                var v: UInt16 = 0
                memcpy(&v, ptr.baseAddress!.advanced(by: off), 2)
                return UInt16(littleEndian: v)
            }
        }

        let hs = Int(u32(0))
        guard [40, 52, 56, 108, 124].contains(hs), data.count >= hs else { return nil }
        let width = Int32(bitPattern: u32(4))
        let height = Int32(bitPattern: u32(8))
        let planes = u16(12)
        let bitCount = u16(14)
        let compression = u32(16)
        let clrUsed = u32(32)

        guard planes == 1 else { return nil }
        guard [1, 4, 8, 16, 24, 32].contains(bitCount) else { return nil }
        guard width > 0, height != 0 else { return nil }

        let masks: UInt64
        switch compression {
        case 0: // BI_RGB
            masks = 0
        case 3, 6: // BI_BITFIELDS, BI_ALPHABITFIELDS
            guard bitCount == 16 || bitCount == 32 else { return nil }
            if hs == 40 {
                masks = compression == 3 ? 12 : 16
            } else {
                masks = 0
            }
        default:
            return nil
        }

        let colors: UInt64
        if clrUsed != 0 {
            colors = UInt64(clrUsed)
        } else if bitCount <= 8 {
            colors = 1 << UInt64(bitCount)
        } else {
            colors = 0
        }

        let absH = UInt64(height == Int32.min ? Int64(Int32.max) + 1 : abs(Int64(height)))
        let stride = ((UInt64(width) * UInt64(bitCount) + 31) / 32) * 4
        let (bitsLen, ov1) = stride.multipliedReportingOverflow(by: absH)
        if ov1 { return nil }
        let palette = UInt64(hs) + masks
        let (bits, ov2) = palette.addingReportingOverflow(colors * 4)
        if ov2 { return nil }
        let (need, ov3) = bits.addingReportingOverflow(bitsLen)
        if ov3 || need > UInt64(data.count) { return nil }

        return DibInfo(
            width: width,
            height: height,
            bitCount: bitCount,
            compression: compression,
            paletteOffset: Int(palette),
            bitsOffset: Int(bits),
            bitsLen: Int(bitsLen)
        )
    }

    /// Converts Windows CF_DIB / CF_DIBV5 bytes into PNG data for macOS NSPasteboard.
    public static func dibToPNG(_ dib: Data) -> Data? {
        guard let info = parseHeader(dib) else { return nil }
        if let cgImage = decodeDibFast(dib, info: info) ?? decodeDibViaBMP(dib, info: info) {
            return encodePNG(cgImage)
        }
        return nil
    }

    /// Converts Windows CF_DIB / CF_DIBV5 bytes into both PNG and LZW-compressed TIFF for broad macOS app paste compatibility.
    public static func dibToPasteboardImages(_ dib: Data) -> (png: Data, tiff: Data?)? {
        guard let info = parseHeader(dib) else { return nil }
        guard let cgImage = decodeDibFast(dib, info: info) ?? decodeDibViaBMP(dib, info: info) else {
            return nil
        }
        guard let png = encodePNG(cgImage) else { return nil }
        return (png, encodeTIFF(cgImage))
    }

    private struct ChannelMask {
        let mask: UInt32
        let shift: Int
        let bits: Int
        let maxVal: UInt32

        init?(_ mask: UInt32) {
            if mask == 0 {
                self.mask = 0
                self.shift = 0
                self.bits = 0
                self.maxVal = 0
                return
            }
            let shift = mask.trailingZeroBitCount
            let shifted = mask >> shift
            let bits = shifted.nonzeroBitCount
            let expected: UInt32 = bits >= 32 ? UInt32.max : ((UInt32(1) << bits) - 1)
            guard shifted == expected else { return nil }
            self.mask = mask
            self.shift = shift
            self.bits = bits
            self.maxVal = expected
        }

        @inline(__always)
        func extract(_ pixel: UInt32) -> UInt8 {
            if mask == 0 || bits == 0 { return 0 }
            let raw = (pixel & mask) >> shift
            if bits == 8 { return UInt8(raw & 0xFF) }
            if bits > 8 { return UInt8((raw >> (bits - 8)) & 0xFF) }
            return UInt8((raw * 255 + maxVal / 2) / maxVal)
        }
    }

    /// Fast direct decoder for 16/24/32-bit BI_RGB, BI_BITFIELDS (3), and BI_ALPHABITFIELDS (6) DIB/DIBV5 payloads.
    private static func decodeDibFast(_ dib: Data, info: DibInfo) -> CGImage? {
        guard (info.compression == 0 && (info.bitCount == 16 || info.bitCount == 24 || info.bitCount == 32))
            || ((info.compression == 3 || info.compression == 6) && (info.bitCount == 16 || info.bitCount == 32)) else {
            return nil
        }

        func readU32(_ off: Int) -> UInt32 {
            dib.withUnsafeBytes { ptr in
                var v: UInt32 = 0
                memcpy(&v, ptr.baseAddress!.advanced(by: off), 4)
                return UInt32(littleEndian: v)
            }
        }

        let headerSize = Int(readU32(0))
        let rMaskVal: UInt32
        let gMaskVal: UInt32
        let bMaskVal: UInt32
        let aMaskVal: UInt32
        let isStandardBGRA32: Bool

        if info.compression == 0 {
            if info.bitCount == 16 {
                // Windows BI_RGB 16-bit is standard X1R5G5B5
                rMaskVal = 0x7C00
                gMaskVal = 0x03E0
                bMaskVal = 0x001F
                aMaskVal = 0
                isStandardBGRA32 = false
            } else {
                rMaskVal = 0x00FF0000
                gMaskVal = 0x0000FF00
                bMaskVal = 0x000000FF
                aMaskVal = info.bitCount == 32 ? 0xFF000000 : 0
                isStandardBGRA32 = (info.bitCount == 32)
            }
        } else {
            guard dib.count >= 52 else { return nil }
            rMaskVal = readU32(40)
            gMaskVal = readU32(44)
            bMaskVal = readU32(48)
            let hasAlphaMask = (headerSize >= 56) || (headerSize == 40 && info.compression == 6)
            if hasAlphaMask {
                guard dib.count >= 56 else { return nil }
                aMaskVal = readU32(52)
            } else {
                aMaskVal = 0
            }
            isStandardBGRA32 = (info.bitCount == 32
                && rMaskVal == 0x00FF0000
                && gMaskVal == 0x0000FF00
                && bMaskVal == 0x000000FF
                && (aMaskVal == 0xFF000000 || aMaskVal == 0))
        }

        guard let rCh = ChannelMask(rMaskVal),
              let gCh = ChannelMask(gMaskVal),
              let bCh = ChannelMask(bMaskVal),
              let aCh = ChannelMask(aMaskVal) else {
            return nil
        }

        let w = Int(info.width)
        let h = abs(Int(info.height))
        let topDown = info.height < 0
        let srcStride = ((w * Int(info.bitCount) + 31) / 32) * 4
        let dstStride = w * 4
        var rgba = Data(count: dstStride * h)

        var anyNonZeroAlpha = false
        let checkAllZeroAlpha = (aMaskVal != 0)
        dib.withUnsafeBytes { srcRaw in
            rgba.withUnsafeMutableBytes { dstRaw in
                let srcBase = srcRaw.bindMemory(to: UInt8.self).baseAddress!.advanced(by: info.bitsOffset)
                let dstBase = dstRaw.bindMemory(to: UInt8.self).baseAddress!
                for y in 0..<h {
                    let srcY = topDown ? y : (h - 1 - y)
                    let sRow = srcBase.advanced(by: srcY * srcStride)
                    let dRow = dstBase.advanced(by: y * dstStride)
                    if isStandardBGRA32 {
                        if aMaskVal != 0 {
                            for x in 0..<w {
                                let s = x * 4
                                let d = x * 4
                                let a = sRow[s + 3]
                                if a != 0 { anyNonZeroAlpha = true }
                                dRow[d] = sRow[s + 2]     // R
                                dRow[d + 1] = sRow[s + 1] // G
                                dRow[d + 2] = sRow[s]     // B
                                dRow[d + 3] = a           // A
                            }
                        } else {
                            for x in 0..<w {
                                let s = x * 4
                                let d = x * 4
                                dRow[d] = sRow[s + 2]     // R
                                dRow[d + 1] = sRow[s + 1] // G
                                dRow[d + 2] = sRow[s]     // B
                                dRow[d + 3] = 255         // A (opaque)
                            }
                        }
                    } else if info.bitCount == 24 {
                        for x in 0..<w {
                            let s = x * 3
                            let d = x * 4
                            dRow[d] = sRow[s + 2]     // R
                            dRow[d + 1] = sRow[s + 1] // G
                            dRow[d + 2] = sRow[s]     // B
                            dRow[d + 3] = 255         // A
                        }
                    } else if info.bitCount == 32 {
                        for x in 0..<w {
                            let s = x * 4
                            let d = x * 4
                            let px = UInt32(sRow[s])
                                | (UInt32(sRow[s + 1]) << 8)
                                | (UInt32(sRow[s + 2]) << 16)
                                | (UInt32(sRow[s + 3]) << 24)
                            let a: UInt8 = aMaskVal != 0 ? aCh.extract(px) : 255
                            if aMaskVal != 0 && a != 0 { anyNonZeroAlpha = true }
                            dRow[d] = rCh.extract(px)
                            dRow[d + 1] = gCh.extract(px)
                            dRow[d + 2] = bCh.extract(px)
                            dRow[d + 3] = a
                        }
                    } else { // 16-bit
                        for x in 0..<w {
                            let s = x * 2
                            let d = x * 4
                            let px = UInt32(sRow[s]) | (UInt32(sRow[s + 1]) << 8)
                            let a: UInt8 = aMaskVal != 0 ? aCh.extract(px) : 255
                            if aMaskVal != 0 && a != 0 { anyNonZeroAlpha = true }
                            dRow[d] = rCh.extract(px)
                            dRow[d + 1] = gCh.extract(px)
                            dRow[d + 2] = bCh.extract(px)
                            dRow[d + 3] = a
                        }
                    }
                }
                if checkAllZeroAlpha && !anyNonZeroAlpha {
                    // Many Windows apps (e.g. GDI screenshots / CF_DIBV5) leave the alpha channel as all 0s (XRGB).
                    for i in stride(from: 3, to: dstStride * h, by: 4) {
                        dstBase[i] = 255
                    }
                }
            }
        }

        let colorSpace = CGColorSpaceCreateDeviceRGB()
        let bitmapInfo = CGBitmapInfo(rawValue: CGImageAlphaInfo.last.rawValue)
        guard let provider = CGDataProvider(data: rgba as CFData) else { return nil }
        return CGImage(
            width: w,
            height: h,
            bitsPerComponent: 8,
            bitsPerPixel: 32,
            bytesPerRow: dstStride,
            space: colorSpace,
            bitmapInfo: bitmapInfo,
            provider: provider,
            decode: nil,
            shouldInterpolate: false,
            intent: .defaultIntent
        )
    }

    /// Fallback decoder prepending 14-byte BITMAPFILEHEADER and using ImageIO.
    private static func decodeDibViaBMP(_ dib: Data, info: DibInfo) -> CGImage? {
        let fileSize = UInt32(clamping: 14 + dib.count)
        let pixelOff = UInt32(clamping: 14 + info.bitsOffset)
        var bmp = Data(capacity: 14 + dib.count)
        bmp.append(contentsOf: [0x42, 0x4D]) // "BM"
        appendLE(&bmp, fileSize)
        appendLE(&bmp, 0)
        appendLE(&bmp, pixelOff)
        bmp.append(dib)

        guard let source = CGImageSourceCreateWithData(bmp as CFData, nil) else { return nil }
        return CGImageSourceCreateImageAtIndex(source, 0, nil)
    }

    public static func encodePNG(_ image: CGImage) -> Data? {
        let out = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(out as CFMutableData, UTType.png.identifier as CFString, 1, nil) else {
            return nil
        }
        CGImageDestinationAddImage(dest, image, nil)
        guard CGImageDestinationFinalize(dest) else { return nil }
        return out as Data
    }

    public static func encodeTIFF(_ image: CGImage) -> Data? {
        let out = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(out as CFMutableData, UTType.tiff.identifier as CFString, 1, nil) else {
            return nil
        }
        let tiffOpts: [CFString: Any] = [kCGImagePropertyTIFFCompression: 5] // LZW
        let props: [CFString: Any] = [kCGImagePropertyTIFFDictionary: tiffOpts]
        CGImageDestinationAddImage(dest, image, props as CFDictionary)
        guard CGImageDestinationFinalize(dest) else { return nil }
        return out as Data
    }

    /// Converts PNG / TIFF / image data from macOS NSPasteboard into standard 32-bit bottom-up Windows CF_DIB (40-byte BITMAPINFOHEADER).
    public static func imageDataToDIB(_ imageData: Data) -> Data? {
        guard let source = CGImageSourceCreateWithData(imageData as CFData, nil),
              let cgImage = CGImageSourceCreateImageAtIndex(source, 0, nil) else {
            return nil
        }
        return cgImageToDIB(cgImage)
    }

    public static func cgImageToDIB(_ image: CGImage) -> Data? {
        let w = image.width
        let h = image.height
        guard w > 0, h > 0 else { return nil }

        let bytesPerRow = w * 4
        var topDownBGRA = Data(count: bytesPerRow * h)
        let colorSpace = CGColorSpaceCreateDeviceRGB()
        // BGRA little-endian premultipliedFirst (B, G, R, A in memory on LE)
        let bitmapInfo = CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue

        let drawn = topDownBGRA.withUnsafeMutableBytes { ptr -> Bool in
            guard let ctx = CGContext(
                data: ptr.baseAddress,
                width: w,
                height: h,
                bitsPerComponent: 8,
                bytesPerRow: bytesPerRow,
                space: colorSpace,
                bitmapInfo: bitmapInfo
            ) else { return false }
            // Windows 40-byte BI_RGB CF_DIB treats the 4th byte as opaque padding (BGRX).
            // Composite transparent PNGs and macOS window screenshots onto opaque white so
            // transparent areas and drop shadows never render pitch black on Windows.
            ctx.setFillColor(red: 1.0, green: 1.0, blue: 1.0, alpha: 1.0)
            ctx.fill(CGRect(x: 0, y: 0, width: w, height: h))
            ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
            return true
        }
        guard drawn else { return nil }

        // Build 40-byte BITMAPINFOHEADER + bottom-up pixel rows
        let imgSize = bytesPerRow * h
        var dib = Data(capacity: 40 + imgSize)
        appendLE(&dib, 40)                      // biSize
        appendLE(&dib, UInt32(bitPattern: Int32(w))) // biWidth
        appendLE(&dib, UInt32(bitPattern: Int32(h))) // biHeight (>0 = bottom-up)
        appendLE16(&dib, 1)                     // biPlanes
        appendLE16(&dib, 32)                    // biBitCount
        appendLE(&dib, 0)                       // biCompression = BI_RGB
        appendLE(&dib, UInt32(imgSize))         // biSizeImage
        appendLE(&dib, 0)                       // biXPelsPerMeter
        appendLE(&dib, 0)                       // biYPelsPerMeter
        appendLE(&dib, 0)                       // biClrUsed
        appendLE(&dib, 0)                       // biClrImportant

        // CGContext with default macOS bottom-left coordinate system already wrote row 0 at the visual top
        // when drawing into CGBitmapContext (row 0 = top of image), so flip rows to bottom-up for Windows DIB.
        topDownBGRA.withUnsafeBytes { srcRaw in
            let srcBase = srcRaw.bindMemory(to: UInt8.self).baseAddress!
            for y in stride(from: h - 1, through: 0, by: -1) {
                dib.append(srcBase.advanced(by: y * bytesPerRow), count: bytesPerRow)
            }
        }
        return dib
    }

    public static func encodeUTF16LE(_ text: String) -> Data {
        var out = Data(capacity: text.utf16.count * 2)
        for u in text.utf16 {
            appendLE16(&out, u)
        }
        return out
    }

    public static func decodeUTF16LEUntilNul(_ data: Data) -> String {
        let count = data.count / 2
        var units: [UInt16] = []
        units.reserveCapacity(count)
        data.withUnsafeBytes { ptr in
            let base = ptr.bindMemory(to: UInt8.self).baseAddress!
            for i in 0..<count {
                let u = UInt16(base[i * 2]) | (UInt16(base[i * 2 + 1]) << 8)
                if u == 0 { break }
                units.append(u)
            }
        }
        return String(decoding: units, as: UTF16.self)
    }

    @inline(__always)
    private static func appendLE16(_ data: inout Data, _ value: UInt16) {
        var le = value.littleEndian
        withUnsafeBytes(of: &le) { data.append(contentsOf: $0) }
    }
}
