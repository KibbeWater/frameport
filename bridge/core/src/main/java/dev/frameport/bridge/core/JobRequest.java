package dev.frameport.bridge.core;

import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import java.nio.file.InvalidPathException;
import java.nio.file.Path;

/** One validated {@code start} message. {@code initialCamera} is null when the host left it out. */
public record JobRequest(JobKey key, Path replay, String replayDigest, Path editorState, Path output, int startTick,
		int endTick, int width, int height, double fps, int bitrate, Codec codec, String encoder, boolean audio,
		boolean supersampling, CameraPose initialCamera, int warmupFrames) {

	private static final int MAX_TICK = Integer.MAX_VALUE;

	static JobRequest parse(JobKey key, JsonObject json) throws JobFailure {
		try {
			int startTick = (int) Json.integer(json, "start_tick", 0, MAX_TICK);
			int endTick = (int) Json.integer(json, "end_tick", 0, MAX_TICK);
			if (endTick <= startTick) {
				throw new IllegalArgumentException("end_tick must be after start_tick");
			}
			double fps = Json.number(json, "fps");
			if (fps <= 0) {
				throw new IllegalArgumentException("fps must be positive");
			}
			Path output = path(json, "output_path");
			if (!output.getFileName().toString().endsWith(".mp4")) {
				throw new IllegalArgumentException("output_path must end in .mp4");
			}
			return new JobRequest(
					key,
					path(json, "replay_path"),
					Json.string(json, "replay_digest"),
					path(json, "editor_state_path"),
					output,
					startTick,
					endTick,
					size(json, "width"),
					size(json, "height"),
					fps,
					(int) Json.integer(json, "bitrate", 1, Integer.MAX_VALUE),
					Codec.parse(Json.string(json, "codec")),
					Json.string(json, "encoder"),
					Json.bool(json, "audio"),
					Json.bool(json, "supersampling"),
					camera(Json.optional(json, "initial_camera")),
					(int) Json.integer(json, "warmup_frames", 0, Integer.MAX_VALUE));
		} catch (IllegalArgumentException e) {
			throw new JobFailure(FailureCode.INVALID_REQUEST, "The request is not valid: " + e.getMessage() + ".");
		}
	}

	private static int size(JsonObject json, String name) {
		long value = Json.integer(json, name, 2, Integer.MAX_VALUE);
		if (value % 2 != 0) {
			throw new IllegalArgumentException(name + " must be even");
		}
		return (int) value;
	}

	private static Path path(JsonObject json, String name) {
		Path path;
		try {
			path = Path.of(Json.string(json, name));
		} catch (InvalidPathException e) {
			throw new IllegalArgumentException(name + " is not a path");
		}
		if (!path.isAbsolute() || path.getFileName() == null) {
			throw new IllegalArgumentException(name + " must be an absolute file path");
		}
		return path;
	}

	private static CameraPose camera(JsonElement element) {
		if (element == null) {
			return null;
		}
		if (!element.isJsonObject()) {
			throw new IllegalArgumentException("initial_camera has the wrong type");
		}
		JsonObject json = element.getAsJsonObject();
		return new CameraPose(Json.number(json, "x"), Json.number(json, "y"), Json.number(json, "z"),
				(float) Json.number(json, "yaw"), (float) Json.number(json, "pitch"));
	}
}
