package dev.frameport.bridge.core;

import com.google.gson.JsonObject;

/** A message from Frameport. */
sealed interface HostMessage {
	record Welcome() implements HostMessage {
	}

	record Reject(String code, String message) implements HostMessage {
	}

	/** The body stays unparsed so that a bad request can still be answered. */
	record Start(JobKey key, JsonObject body) implements HostMessage {
	}

	record Cancel(JobKey key) implements HostMessage {
	}

	/** Ends the wait of a job that was started with {@code hold}. */
	record Proceed(JobKey key) implements HostMessage {
	}

	record Ping(long seq) implements HostMessage {
	}

	record Shutdown() implements HostMessage {
	}

	record Unknown(String type) implements HostMessage {
	}

	static HostMessage parse(String line) {
		JsonObject json = Json.parseObject(line);
		String type = Json.string(json, "type");
		return switch (type) {
			case "welcome" -> new Welcome();
			case "reject" -> new Reject(Json.string(json, "code"), Json.string(json, "message"));
			case "start" -> new Start(JobKey.parse(json), json);
			case "cancel" -> new Cancel(JobKey.parse(json));
			case "proceed" -> new Proceed(JobKey.parse(json));
			case "ping" -> new Ping(Json.integer(json, "seq", 0, Long.MAX_VALUE));
			case "shutdown" -> new Shutdown();
			default -> new Unknown(type);
		};
	}
}
