package dev.frameport.bridge.mod;

import com.moulberry.flashback.exporting.ImageFrame;
import org.lwjgl.system.MemoryUtil;

/**
 * Turns Flashback's depth into a distance that is useful for an edit.
 *
 * <p>Flashback divides the distance by that of the far plane, often 1024 blocks or more, and counts backwards if the
 * game stores depth in reverse. Everything within 50 blocks would then look the same in a video.
 */
public final class DepthPicture {
	private final double range;
	/** Of the last frame. Near is larger than far if the game stores depth in reverse. */
	private float near;
	private float far;

	DepthPicture(double range) {
		this.range = range;
	}

	public void planes(float near, float far) {
		this.near = near;
		this.far = far;
	}

	/** Black is at the camera. White is at the range and beyond. */
	public void convert(ImageFrame frame) {
		if (frame == null || frame.format != ImageFrame.Format.GRAY_F32) {
			return;
		}
		boolean reversed = near > far;
		float scale = (float) (Math.max(near, far) / range);
		long end = frame.pixels + (long) frame.width * frame.height * Float.BYTES;
		for (long at = frame.pixels; at < end; at += Float.BYTES) {
			float value = MemoryUtil.memGetFloat(at);
			MemoryUtil.memPutFloat(at, Math.clamp((reversed ? 1 - value : value) * scale, 0, 1));
		}
	}
}
