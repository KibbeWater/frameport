package dev.frameport.bridge.core;

import java.util.List;

/** One FFmpeg video encoder that works on this machine. */
public record Encoder(String name, Codec codec) {
	private static final List<String> HARDWARE_SUFFIXES = List.of(
			"_nvenc", "_amf", "_qsv", "_videotoolbox", "_vaapi", "_vulkan", "_d3d12va", "_mf", "_v4l2m2m", "_mediacodec");

	/** FFmpeg names its hardware encoders after the interface they use. */
	public boolean hardware() {
		return HARDWARE_SUFFIXES.stream().anyMatch(name::endsWith);
	}
}
