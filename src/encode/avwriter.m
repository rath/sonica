// Video-only MP4 writer. Rust owns the opaque handles and serializes writer calls.
// The frame and its separately retained Metal texture may outlive the writer.
#import <AVFoundation/AVFoundation.h>
#import <CoreVideo/CoreVideo.h>
#import <Metal/Metal.h>
#import <VideoToolbox/VideoToolbox.h>
#include <stdbool.h>
#include <stdio.h>
#include <time.h>

@interface SonicaFrame : NSObject {
@public
    CVPixelBufferRef pixels;
    CVMetalTextureRef mapping;
}
@end

@implementation SonicaFrame
- (void)dealloc {
    if (mapping) CFRelease(mapping);
    if (pixels) CVPixelBufferRelease(pixels);
}
@end

@interface SonicaWriter : NSObject {
@public
    AVAssetWriter *asset;
    AVAssetWriterInputPixelBufferAdaptor *adaptor;
    CVMetalTextureCacheRef cache;
    CMVideoFormatDescriptionRef format;
    CMTimeScale rate;
    int64_t count;
}
@end

@implementation SonicaWriter
- (void)dealloc {
    if (asset.status == AVAssetWriterStatusWriting) [asset cancelWriting];
    if (format) CFRelease(format);
    if (cache) CFRelease(cache);
}
@end

static bool fail(char *error, size_t cap, NSString *message) {
    if (error && cap) snprintf(error, cap, "%s", message.UTF8String ?: "AVFoundation error");
    return false;
}

// AVFoundation can raise NSException for unsupported output settings. Never
// unwind into Rust. The per-call pool also bounds temporary objects on long jobs.
static bool checked(char *error, size_t cap, bool (^operation)(void)) {
    @autoreleasepool {
        @try {
            return operation();
        } @catch (NSException *exception) {
            return fail(error, cap, exception.reason ?: exception.name);
        }
    }
}

void *sonica_av_open(const char *path, void *metal_device, uint32_t width, uint32_t height,
                     uint32_t fps, bool hevc, uint64_t bitrate_bps, char *error, size_t cap) {
    __block void *result = NULL;
    checked(error, cap, ^bool{
        if (!metal_device || !width || !height || ((width | height) & 1) || !fps || fps > INT32_MAX)
            return fail(error, cap, @"Expected a Metal device, positive even dimensions and valid fps");

        SonicaWriter *s = [SonicaWriter new];
        s->rate = (CMTimeScale)fps;
        AVVideoCodecType codec;
        NSDictionary *usage;
        if (@available(macOS 10.13, *)) {
            codec = hevc ? AVVideoCodecTypeHEVC : AVVideoCodecTypeH264;
            usage = @{
                (__bridge NSString *)kCVMetalTextureUsage: @(MTLTextureUsageRenderTarget | MTLTextureUsagePixelFormatView)
            };
        } else {
            return fail(error, cap, @"Native video encoding requires macOS 10.13 or later");
        }
        CVReturn code = CVMetalTextureCacheCreate(NULL, NULL, (__bridge id<MTLDevice>)metal_device,
                                                 (__bridge CFDictionaryRef)usage, &s->cache);
        if (code != kCVReturnSuccess)
            return fail(error, cap, [NSString stringWithFormat:@"Metal texture cache creation failed (%d)", code]);

        NSURL *url = [NSURL fileURLWithFileSystemRepresentation:path isDirectory:NO relativeToURL:nil];
        NSError *reason = nil;
        s->asset = [[AVAssetWriter alloc] initWithURL:url fileType:AVFileTypeMPEG4 error:&reason];
        if (!s->asset) return fail(error, cap, reason.localizedDescription);
        s->asset.movieTimeScale = s->rate;
        NSMutableDictionary *compression = [@{
            AVVideoExpectedSourceFrameRateKey: @(fps),
            AVVideoAllowFrameReorderingKey: @NO,
        } mutableCopy];
        if (bitrate_bps) compression[AVVideoAverageBitRateKey] = @(bitrate_bps);
        NSDictionary *settings = @{
            AVVideoCodecKey: codec,
            AVVideoWidthKey: @(width),
            AVVideoHeightKey: @(height),
            AVVideoCompressionPropertiesKey: compression,
            AVVideoEncoderSpecificationKey: @{
                (__bridge NSString *)kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: @YES,
            },
            AVVideoColorPropertiesKey: @{
                AVVideoColorPrimariesKey: AVVideoColorPrimaries_ITU_R_709_2,
                AVVideoTransferFunctionKey: AVVideoTransferFunction_ITU_R_709_2,
                AVVideoYCbCrMatrixKey: AVVideoYCbCrMatrix_ITU_R_709_2,
            },
        };
        if (![s->asset canApplyOutputSettings:settings forMediaType:AVMediaTypeVideo])
            return fail(error, cap, @"Unsupported AVFoundation codec, dimensions or bitrate");

        AVAssetWriterInput *input = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo
                                                                      outputSettings:settings];
        input.mediaTimeScale = s->rate;
        input.expectsMediaDataInRealTime = NO;
        if (![s->asset canAddInput:input]) return fail(error, cap, @"Cannot add video track");
        [s->asset addInput:input];
        NSDictionary *attributes = @{
            (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_32BGRA),
            (__bridge NSString *)kCVPixelBufferWidthKey: @(width),
            (__bridge NSString *)kCVPixelBufferHeightKey: @(height),
            (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{},
            (__bridge NSString *)kCVPixelBufferMetalCompatibilityKey: @YES,
        };
        s->adaptor = [[AVAssetWriterInputPixelBufferAdaptor alloc]
            initWithAssetWriterInput:input sourcePixelBufferAttributes:attributes];
        if (![s->asset startWriting])
            return fail(error, cap, s->asset.error.localizedDescription ?: @"Cannot start video writer");
        [s->asset startSessionAtSourceTime:kCMTimeZero];
        if (!s->adaptor.pixelBufferPool) return fail(error, cap, @"No encoder pixel buffer pool");
        result = (__bridge_retained void *)s;
        return true;
    });
    return result;
}

// The Rust caller takes +1 ownership of the texture for wgpu and must ALSO
// keep the frame (both CoreVideo refs) alive through GPU completion.
void *sonica_av_acquire(void *writer, void **out_texture, char *error, size_t cap) {
    __block void *result = NULL;
    *out_texture = NULL;
    checked(error, cap, ^bool{
        SonicaWriter *s = (__bridge SonicaWriter *)writer;
        if (s->asset.status != AVAssetWriterStatusWriting)
            return fail(error, cap, s->asset.error.localizedDescription ?: @"Video writer stopped");

        SonicaFrame *f = [SonicaFrame new];
        CVPixelBufferPoolRef pool = s->adaptor.pixelBufferPool;
        if (!pool) return fail(error, cap, @"Video pixel buffer pool unavailable");
        CVReturn code = CVPixelBufferPoolCreatePixelBuffer(NULL, pool, &f->pixels);
        if (code != kCVReturnSuccess)
            return fail(error, cap, [NSString stringWithFormat:@"Pixel buffer allocation failed (%d)", code]);
        code = CVMetalTextureCacheCreateTextureFromImage(
            NULL, s->cache, f->pixels, NULL, MTLPixelFormatBGRA8Unorm,
            CVPixelBufferGetWidth(f->pixels), CVPixelBufferGetHeight(f->pixels), 0, &f->mapping);
        if (code != kCVReturnSuccess)
            return fail(error, cap, [NSString stringWithFormat:@"IOSurface texture mapping failed (%d)", code]);
        id<MTLTexture> texture = CVMetalTextureGetTexture(f->mapping);
        if (!texture) return fail(error, cap, @"CoreVideo returned an empty Metal texture");
        *out_texture = (__bridge_retained void *)texture;
        result = (__bridge_retained void *)f;
        return true;
    });
    return result;
}

bool sonica_av_append(void *writer, void *frame, uint64_t index, char *error, size_t cap) {
    return checked(error, cap, ^bool{
        SonicaWriter *s = (__bridge SonicaWriter *)writer;
        SonicaFrame *f = (__bridge SonicaFrame *)frame;
        if (index != (uint64_t)s->count || index >= INT64_MAX)
            return fail(error, cap, @"Out-of-order video frame");

        // Backpressure must not discard offline frames or wait forever when the encoder fails.
        uint64_t started = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        while (!s->adaptor.assetWriterInput.readyForMoreMediaData) {
            if (s->asset.status != AVAssetWriterStatusWriting)
                return fail(error, cap, s->asset.error.localizedDescription ?: @"Video writer stopped");
            if (clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - started > 30 * NSEC_PER_SEC)
                return fail(error, cap, @"Timed out waiting for video writer input");
            [NSThread sleepForTimeInterval:0.001];
        }

        // AVAssetWriter's pixel buffer adaptor guesses a duration for the first
        // frame. Pass explicit timing so even single-frame clips remux correctly.
        if (!s->format && CMVideoFormatDescriptionCreateForImageBuffer(NULL, f->pixels, &s->format))
            return fail(error, cap, @"Cannot describe encoder pixel buffer");
        CMSampleTimingInfo timing = {
            .duration = CMTimeMake(1, s->rate),
            .presentationTimeStamp = CMTimeMake(s->count, s->rate),
            .decodeTimeStamp = kCMTimeInvalid,
        };
        CMSampleBufferRef sample = NULL;
        OSStatus code = CMSampleBufferCreateReadyWithImageBuffer(NULL, f->pixels, s->format, &timing, &sample);
        if (code)
            return fail(error, cap, [NSString stringWithFormat:@"Video sample creation failed (%d)", code]);
        @try {
            if (![s->adaptor.assetWriterInput appendSampleBuffer:sample])
                return fail(error, cap, s->asset.error.localizedDescription ?: @"Video frame rejected");
        } @finally {
            CFRelease(sample);
        }
        s->count++;
        return true;
    });
}

bool sonica_av_finish(void *writer, char *error, size_t cap) {
    return checked(error, cap, ^bool{
        SonicaWriter *s = (__bridge SonicaWriter *)writer;
        if (!s->count) return fail(error, cap, @"Cannot finish a video without frames");
        [s->asset endSessionAtSourceTime:CMTimeMake(s->count, s->rate)];
        [s->adaptor.assetWriterInput markAsFinished];
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        [s->asset finishWritingWithCompletionHandler:^{ dispatch_semaphore_signal(done); }];
        if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 60 * NSEC_PER_SEC)))
            return fail(error, cap, @"Timed out finishing video");
        if (s->asset.status != AVAssetWriterStatusCompleted)
            return fail(error, cap, s->asset.error.localizedDescription ?: @"Cannot finish video");
        return true;
    });
}

void sonica_av_release(void *frame) {
    @autoreleasepool { (void)CFBridgingRelease(frame); }
}

void sonica_av_destroy(void *writer) {
    @autoreleasepool { (void)CFBridgingRelease(writer); }
}
