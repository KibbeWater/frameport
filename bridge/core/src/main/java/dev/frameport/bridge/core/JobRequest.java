package dev.frameport.bridge.core;

import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import java.nio.file.InvalidPathException;
import java.nio.file.Path;

/**
 * One validated {@code start} message. {@code initialCamera}, {@code scene} and {@code files} are null when the
 * host left them out.
 *
 * @param transparent keeps the alpha channel, which is empty where no sky is drawn
 * @param depthRange exports distance from the camera instead of colour, white from this many blocks on, or null
 * @param shaders whether a shader pack has to draw
 * @param files directory for files that go to the caller together with the video
 * @param cameraTrack whether to write the camera of every frame there
 * @param hold whether to wait for {@code proceed} before the first frame
 */
public record JobRequest(JobKey key, Path replay, String replayDigest, Path editorState, Path output, int startTick,
		int endTick, int width, int height, double fps, int bitrate, Codec codec, String encoder, boolean audio,
		boolean supersampling, CameraPose initialCamera, int warmupFrames, boolean transparent,
		Double depthRange, boolean shaders, Path files, boolean cameraTrack, SceneRequest scene,
		boolean hold) {

	private static final int MAX_TICK = Integer.MAX_VALUE;
	private static final String MOV = ".mov";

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
			String name = output.getFileName().toString();
			if (!name.endsWith(".mp4") && !name.endsWith(MOV)) {
				throw new IllegalArgumentException("output_path must end in .mp4 or .mov");
			}
			Path files = Json.optional(json, "files_path") == null ? null : path(json, "files_path");
			boolean cameraTrack = flag(json, "camera_track");
			if (cameraTrack && files == null) {
				throw new IllegalArgumentException("camera_track needs files_path");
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
					(int) Json.integer(json, "warmup_frames", 0, Integer.MAX_VALUE),
					flag(json, "transparent"),
					depthRange(json),
					flag(json, "shaders"),
					files,
					cameraTrack,
					SceneRequest.parse(Json.optional(json, "scene")),
					flag(json, "hold"));
		} catch (IllegalArgumentException e) {
			throw new JobFailure(FailureCode.INVALID_REQUEST, "The request is not valid: " + e.getMessage() + ".");
		}
	}

	public boolean depth() {
		return depthRange != null;
	}

	private static Double depthRange(JsonObject json) {
		if (Json.optional(json, "depth_range") == null) {
			return null;
		}
		double range = Json.number(json, "depth_range");
		if (!(range > 0)) {
			throw new IllegalArgumentException("depth_range must be positive");
		}
		return range;
	}

	/** Whether the output is a QuickTime file. It is an MP4 otherwise. */
	public boolean quickTime() {
		return output.getFileName().toString().endsWith(MOV);
	}

	private static boolean flag(JsonObject json, String name) {
		return Json.optional(json, name) != null && Json.bool(json, name);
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
