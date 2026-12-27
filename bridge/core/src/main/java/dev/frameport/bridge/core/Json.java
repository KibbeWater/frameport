package dev.frameport.bridge.core;

import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParseException;
import com.google.gson.JsonParser;
import com.google.gson.JsonPrimitive;

/** Strict field access. Every problem is an {@link IllegalArgumentException} that names the field. */
final class Json {
	private Json() {
	}

	static JsonObject parseObject(String text) {
		JsonElement element;
		try {
			element = JsonParser.parseString(text);
		} catch (JsonParseException e) {
			// The parser's message can quote the input, which may hold the token.
			throw new IllegalArgumentException("not valid JSON");
		}
		if (!element.isJsonObject()) {
			throw new IllegalArgumentException("not a JSON object");
		}
		return element.getAsJsonObject();
	}

	/** {@code null} when the field is absent or JSON null. */
	static JsonElement optional(JsonObject json, String name) {
		JsonElement value = json.get(name);
		return value == null || value.isJsonNull() ? null : value;
	}

	private static JsonPrimitive primitive(JsonObject json, String name) {
		JsonElement value = optional(json, name);
		if (value == null) {
			throw new IllegalArgumentException(name + " is missing");
		}
		if (!value.isJsonPrimitive()) {
			throw new IllegalArgumentException(name + " has the wrong type");
		}
		return value.getAsJsonPrimitive();
	}

	static String string(JsonObject json, String name) {
		JsonPrimitive value = primitive(json, name);
		if (!value.isString() || value.getAsString().isEmpty()) {
			throw new IllegalArgumentException(name + " must be a non-empty string");
		}
		return value.getAsString();
	}

	static boolean bool(JsonObject json, String name) {
		JsonPrimitive value = primitive(json, name);
		if (!value.isBoolean()) {
			throw new IllegalArgumentException(name + " must be true or false");
		}
		return value.getAsBoolean();
	}

	static double number(JsonObject json, String name) {
		JsonPrimitive value = primitive(json, name);
		double number = value.isNumber() ? value.getAsDouble() : Double.NaN;
		if (!Double.isFinite(number)) {
			throw new IllegalArgumentException(name + " must be a number");
		}
		return number;
	}

	static long integer(JsonObject json, String name, long min, long max) {
		JsonPrimitive value = primitive(json, name);
		long number;
		try {
			if (!value.isNumber()) {
				throw new NumberFormatException();
			}
			number = value.getAsBigDecimal().longValueExact();
		} catch (ArithmeticException | NumberFormatException e) {
			throw new IllegalArgumentException(name + " must be a whole number");
		}
		if (number < min || number > max) {
			throw new IllegalArgumentException(name + " is out of range");
		}
		return number;
	}
}
