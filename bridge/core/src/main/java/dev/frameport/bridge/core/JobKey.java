package dev.frameport.bridge.core;

import com.google.gson.JsonObject;

/** Identifies one attempt. Every job message carries it. */
public record JobKey(String jobId, long attempt) {
	static JobKey parse(JsonObject json) {
		return new JobKey(Json.string(json, "job_id"), Json.integer(json, "attempt", 0, 0xFFFF_FFFFL));
	}
}
