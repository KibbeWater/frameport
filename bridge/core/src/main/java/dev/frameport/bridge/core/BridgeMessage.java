package dev.frameport.bridge.core;

import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import java.util.List;
import java.util.Locale;

/** Builds the messages the bridge sends. */
final class BridgeMessage {
	static final int BRIDGE_VERSION = 1;

	private static final int MAX_LOG_CHARS = 8000;

	private BridgeMessage() {
	}

	static JsonObject hello(String token, ClientInfo info) {
		JsonObject versions = new JsonObject();
		versions.addProperty("minecraft", info.minecraft());
		versions.addProperty("loader", info.loader());
		versions.addProperty("flashback", info.flashback());
		versions.addProperty("iris", info.iris());
		versions.addProperty("sodium", info.sodium());
		versions.addProperty("bridge", info.bridge());
		JsonArray encoders = new JsonArray();
		for (Encoder encoder : info.encoders()) {
			JsonObject entry = new JsonObject();
			entry.addProperty("name", encoder.name());
			entry.addProperty("codec", encoder.codec().wireName());
			entry.addProperty("hardware", encoder.hardware());
			encoders.add(entry);
		}
		JsonObject json = message("hello");
		json.addProperty("bridge_version", BRIDGE_VERSION);
		json.addProperty("token", token);
		json.add("versions", versions);
		json.add("encoders", encoders);
		json.addProperty("max_texture_size", info.maxTextureSize());
		return json;
	}

	static JsonObject accepted(JobKey key) {
		return message("accepted", key);
	}

	static JsonObject cancelled(JobKey key) {
		return message("cancelled", key);
	}

	static JsonObject progress(JobKey key, Phase phase, int done, int total) {
		JsonObject json = message("progress", key);
		json.addProperty("phase", phase.name().toLowerCase(Locale.ROOT));
		if (phase.countsFrames()) {
			json.addProperty("frames_done", done);
			json.addProperty("frames_total", total);
		}
		return json;
	}

	static JsonObject completed(JobKey key, String encoder, long bytes, int frames, List<String> substitutions,
			Long loadMs, Long warmupMs, Long exportMs) {
		JsonArray list = new JsonArray();
		substitutions.forEach(list::add);
		JsonObject timings = new JsonObject();
		timings.addProperty("load_ms", loadMs);
		timings.addProperty("warmup_ms", warmupMs);
		timings.addProperty("export_ms", exportMs);
		JsonObject json = message("completed", key);
		json.addProperty("encoder", encoder);
		json.addProperty("output_bytes", bytes);
		json.addProperty("frames", frames);
		json.add("substitutions", list);
		json.add("timings", timings);
		return json;
	}

	static JsonObject failed(JobKey key, JobFailure failure) {
		JsonObject json = message("failed", key);
		json.addProperty("code", failure.code().name());
		json.addProperty("message", failure.getMessage());
		return json;
	}

	static JsonObject log(String level, String message, JobKey key) {
		JsonObject json = key == null ? message("log") : message("log", key);
		json.addProperty("level", level);
		json.addProperty("message",
				message.length() <= MAX_LOG_CHARS ? message : message.substring(0, MAX_LOG_CHARS));
		return json;
	}

	static JsonObject pong(long seq) {
		JsonObject json = message("pong");
		json.addProperty("seq", seq);
		return json;
	}

	private static JsonObject message(String type) {
		JsonObject json = new JsonObject();
		json.addProperty("type", type);
		return json;
	}

	private static JsonObject message(String type, JobKey key) {
		JsonObject json = message(type);
		json.addProperty("job_id", key.jobId());
		json.addProperty("attempt", key.attempt());
		return json;
	}

	enum Phase {
		LOADING,
		WARMUP,
		RENDERING,
		FINISHING;

		boolean countsFrames() {
			return this == RENDERING || this == FINISHING;
		}
	}
}
