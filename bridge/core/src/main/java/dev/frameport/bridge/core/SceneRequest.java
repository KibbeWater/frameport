package dev.frameport.bridge.core;

import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import java.nio.file.InvalidPathException;
import java.nio.file.Path;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.Map;

/** The scene of one job. Only the provider knows what options and files mean. */
public record SceneRequest(String provider, int providerApi, JsonObject options, Map<String, Path> assets) {

	static SceneRequest parse(JsonElement element) {
		if (element == null) {
			return null;
		}
		if (!element.isJsonObject()) {
			throw new IllegalArgumentException("scene has the wrong type");
		}
		JsonObject json = element.getAsJsonObject();
		JsonElement options = Json.optional(json, "options");
		if (options != null && !options.isJsonObject()) {
			throw new IllegalArgumentException("options has the wrong type");
		}
		JsonElement files = Json.optional(json, "assets");
		if (files != null && !files.isJsonObject()) {
			throw new IllegalArgumentException("assets has the wrong type");
		}
		Map<String, Path> assets = new LinkedHashMap<>();
		if (files != null) {
			for (String name : files.getAsJsonObject().keySet()) {
				assets.put(name, path(files.getAsJsonObject(), name));
			}
		}
		return new SceneRequest(Json.string(json, "provider"),
				(int) Json.integer(json, "provider_api", 1, Integer.MAX_VALUE),
				options == null ? new JsonObject() : options.getAsJsonObject(), Collections.unmodifiableMap(assets));
	}

	private static Path path(JsonObject files, String name) {
		try {
			Path path = Path.of(Json.string(files, name));
			if (path.isAbsolute()) {
				return path;
			}
		} catch (InvalidPathException e) {
			// Reported below.
		}
		throw new IllegalArgumentException("a scene asset is not an absolute path");
	}
}
