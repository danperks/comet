import CoreMedia
import VideoToolbox
import XCTest
@testable import Zeron

final class ScreenSnapshotTests: XCTestCase {
    func testDecodesStandaloneStillToImage() throws {
        let snapshot = try Self.encodeStill(width: 128, height: 96)
        let image = try Self.decodeOffMain(snapshot).get()
        XCTAssertEqual(image.width, 128)
        XCTAssertEqual(image.height, 96)
    }

    func testRejectsStillWithoutParameterSets() throws {
        var snapshot = try Self.encodeStill(width: 64, height: 64)
        snapshot.parameterSets = []
        XCTAssertThrowsError(try Self.decodeOffMain(snapshot).get())
    }

    /// `decodeStill` blocks on VideoToolbox and refuses the main queue.
    private static func decodeOffMain(_ snapshot: ScreenSnapshot) -> Result<CGImage, Error> {
        let done = DispatchSemaphore(value: 0)
        let box = DecodedBox()
        DispatchQueue.global().async {
            box.result = Result { try H264VideoRenderer.decodeStill(snapshot) }
            done.signal()
        }
        done.wait()
        return box.result!
    }

    func testDecodesCaptureScreenFrameReply() throws {
        let json = """
        {"codec":"hevc","width":1280,"height":720,"ptsMicros":0,"keyframe":true,
         "data":"AAAAAQ==","parameterSets":["QAE=","QgE=","RAE="]}
        """
        let snapshot = try JSONDecoder().decode(ScreenSnapshot.self, from: Data(json.utf8))
        XCTAssertEqual(snapshot.codec, "hevc")
        XCTAssertEqual(snapshot.width, 1280)
        XCTAssertEqual(snapshot.parameterSets.count, 3)
    }

    /// One H.264 IDR in the host's `CaptureScreenFrame` shape: Annex-B access
    /// unit plus SPS/PPS, all base64.
    private static func encodeStill(width: Int32, height: Int32) throws -> ScreenSnapshot {
        var session: VTCompressionSession?
        var status = VTCompressionSessionCreate(
            allocator: nil,
            width: width,
            height: height,
            codecType: kCMVideoCodecType_H264,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &session
        )
        let encoder = try XCTUnwrap(session, "encoder status \(status)")
        defer { VTCompressionSessionInvalidate(encoder) }

        var pixels: CVPixelBuffer?
        CVPixelBufferCreate(
            nil, Int(width), Int(height), kCVPixelFormatType_32BGRA,
            [kCVPixelBufferIOSurfacePropertiesKey: [:]] as CFDictionary, &pixels
        )
        let frame = try XCTUnwrap(pixels)
        CVPixelBufferLockBaseAddress(frame, [])
        memset(CVPixelBufferGetBaseAddress(frame), 0x80, CVPixelBufferGetDataSize(frame))
        CVPixelBufferUnlockBaseAddress(frame, [])

        let output = EncodedOutput()
        status = VTCompressionSessionEncodeFrame(
            encoder,
            imageBuffer: frame,
            presentationTimeStamp: .zero,
            duration: .invalid,
            frameProperties: [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary,
            infoFlagsOut: nil
        ) { _, _, sample in
            output.sample = sample
        }
        XCTAssertEqual(status, noErr)
        VTCompressionSessionCompleteFrames(encoder, untilPresentationTimeStamp: .invalid)
        let sample = try XCTUnwrap(output.sample, "encoder produced no sample")

        let format = try XCTUnwrap(CMSampleBufferGetFormatDescription(sample))
        var setCount = 0
        CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            format, parameterSetIndex: 0, parameterSetPointerOut: nil,
            parameterSetSizeOut: nil, parameterSetCountOut: &setCount, nalUnitHeaderLengthOut: nil
        )
        let parameterSets = try (0..<setCount).map { index -> String in
            var pointer: UnsafePointer<UInt8>?
            var size = 0
            CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                format, parameterSetIndex: index, parameterSetPointerOut: &pointer,
                parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
            )
            return Data(bytes: try XCTUnwrap(pointer), count: size).base64EncodedString()
        }

        let block = try XCTUnwrap(CMSampleBufferGetDataBuffer(sample))
        var avcc = Data(count: CMBlockBufferGetDataLength(block))
        avcc.withUnsafeMutableBytes {
            _ = CMBlockBufferCopyDataBytes(
                block, atOffset: 0, dataLength: $0.count, destination: $0.baseAddress!
            )
        }
        var annexB = Data()
        var offset = 0
        while offset + 4 <= avcc.count {
            let length = avcc[offset..<offset + 4].reduce(0) { $0 << 8 | Int($1) }
            annexB.append(contentsOf: [0, 0, 0, 1])
            annexB.append(avcc[offset + 4..<offset + 4 + length])
            offset += 4 + length
        }

        return ScreenSnapshot(
            codec: "h264",
            width: UInt32(width),
            height: UInt32(height),
            data: annexB.base64EncodedString(),
            parameterSets: parameterSets
        )
    }
}

private final class DecodedBox: @unchecked Sendable {
    var result: Result<CGImage, Error>?
}

private final class EncodedOutput: @unchecked Sendable {
    var sample: CMSampleBuffer?
}
