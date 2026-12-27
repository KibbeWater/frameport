package dev.frameport.bridge.core;

import com.google.gson.JsonObject;
import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;

/** Where Frameport listens and the secret that proves who is calling. */
public record ConnectionFile(int port, String token) {
	/** The only address the bridge ever connects to. */
	public static final String HOST = "127.0.0.1";

	/** Reads the file and deletes it, also when its content is unusable. */
	public static ConnectionFile take(Path path) throws IOException {
		String text;
		try {
			text = Files.readString(path);
		} finally {
			Files.deleteIfExists(path);
		}
		try {
			JsonObject json = Json.parseObject(text);
			String host = Json.string(json, "host");
			if (!HOST.equals(host)) {
				throw new IllegalArgumentException("the host is not " + HOST);
			}
			long port = Json.integer(json, "port", 1, 65535);
			return new ConnectionFile((int) port, Json.string(json, "token"));
		} catch (IllegalArgumentException e) {
			throw new IOException("The connection file is invalid: " + e.getMessage());
		}
	}

	/** Keeps the token out of logs. */
	@Override
	public String toString() {
		return "ConnectionFile[port=" + port + "]";
	}
}
