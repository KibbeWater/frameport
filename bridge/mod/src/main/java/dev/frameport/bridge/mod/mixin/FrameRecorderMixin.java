package dev.frameport.bridge.mod.mixin;

import com.moulberry.flashback.exporting.FlashbackFFmpegFrameRecorder;
import dev.frameport.bridge.core.ExportObserver.EncoderStart;
import dev.frameport.bridge.mod.ActiveExport;
import org.bytedeco.ffmpeg.avcodec.AVCodec;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

/** FFmpeg falls back to another encoder when it does not know a name, so ask which one it opened. */
@Mixin(value = FlashbackFFmpegFrameRecorder.class, remap = false)
abstract class FrameRecorderMixin {
	@Shadow
	private AVCodec video_codec;
	@Shadow
	private int imageWidth;
	@Shadow
	private int imageHeight;
	@Shadow
	private int videoBitrate;

	@Inject(method = "start", at = @At("RETURN"))
	private void frameport$started(CallbackInfo ci) {
		ActiveExport export = ActiveExport.running();
		if (export != null && video_codec != null) {
			export.observer().onEncoderStarted(
					new EncoderStart(video_codec.name().getString(), imageWidth, imageHeight, videoBitrate));
		}
	}
}
