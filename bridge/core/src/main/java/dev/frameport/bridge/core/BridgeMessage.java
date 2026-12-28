package dev.frameport.bridge.core;

import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import java.util.List;
import java.util.Locale;

/** Builds the messages the bridge sends. */
final class BridgeMessage {
	static final int BRIDGE_VERSION = 3;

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
		JsonArray providers = new JsonArray();
		for (SceneProviderInfo provider : info.sceneProviders()) {
			JsonArray api = new JsonArray();
			provider.api().forEach(api::add);
			JsonObject entry = new JsonObject();
			entry.addProperty("provider", provider.provider());
			entry.addProperty("interface", provider.interfaceVersion());
			entry.add("api", api);
			entry.addProperty("mod", provider.mod());
			entry.addProperty("version", provider.version());
			providers.add(entry);
		}
		JsonObject json = message("hello");
		json.addProperty("bridge_version", BRIDGE_VERSION);
		json.addProperty("token", token);
		json.add("versions", versions);
		json.add("encoders", encoders);
		json.addProperty("max_texture_size", info.maxTextureSize());
		json.add("scene_providers", providers);
		return json;
	}

	static JsonObject accepted(JobKey key) {
		return message("accepted", key);
	}

	static JsonObject held(JobKey key) {
		return message("held", key);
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
			Long loadMs, Long heldMs, Long warmupMs, Long exportMs, Applied applied, SceneReport scene) {
		JsonArray list = new JsonArray();
		substitutions.forEach(list::add);
		JsonObject timings = new JsonObject();
		timings.addProperty("load_ms", loadMs);
		timings.addProperty("held_ms", heldMs);
		timings.addProperty("warmup_ms", warmupMs);
		timings.addProperty("export_ms", exportMs);
		JsonObject json = message("completed", key);
		json.addProperty("encoder", encoder);
		json.addProperty("output_bytes", bytes);
		json.addProperty("frames", frames);
		json.add("substitutions", list);
		json.add("timings", timings);
		if (applied != null) {
			JsonObject settings = new JsonObject();
			settings.addProperty("warmup_frames", applied.warmupFrames());
			settings.addProperty("supersampling", applied.supersampling());
			settings.addProperty("shader_pack", applied.shaderPack());
			json.add("applied", settings);
		}
		if (scene != null) {
			json.add("scene", scene(scene));
		}
		return json;
	}

	private static JsonObject scene(SceneReport scene) {
		JsonArray warnings = new JsonArray();
		scene.warnings().forEach(warnings::add);
		JsonObject json = new JsonObject();
		json.addProperty("provider", scene.provider().provider());
		json.addProperty("provider_api", scene.providerApi());
		json.addProperty("mod", scene.provider().mod());
		json.addProperty("mod_version", scene.provider().version());
		json.addProperty("assets", scene.assets());
		json.addProperty("setup_ms", scene.setupMs());
		json.addProperty("blocks", scene.blocks());
		json.addProperty("textures", scene.textures());
		json.add("warnings", warnings);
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
