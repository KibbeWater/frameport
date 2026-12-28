package dev.frameport.bridge.core;

import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;

/** Plays Frameport's side of the protocol on a real socket. */
final class FakeHost implements AutoCloseable {
	static final String TOKEN = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

	private final ServerSocket server;
	private Socket socket;
	private BufferedReader in;

	FakeHost() throws IOException {
		server = new ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"));
		server.setSoTimeout(5000);
	}

	ConnectionFile file() {
		return new ConnectionFile(server.getLocalPort(), TOKEN);
	}

	JsonObject accept() throws IOException {
		socket = server.accept();
		socket.setSoTimeout(5000);
		in = new BufferedReader(new InputStreamReader(socket.getInputStream(), StandardCharsets.UTF_8));
		return receive();
	}

	void welcome() throws IOException {
		accept();
		send("{\"type\":\"welcome\",\"bridge_version\":3}");
	}

	void send(String line) throws IOException {
		socket.getOutputStream().write((line + "\n").getBytes(StandardCharsets.UTF_8));
	}

	void cancel(String job, int attempt) throws IOException {
		send("{\"type\":\"cancel\",\"job_id\":\"" + job + "\",\"attempt\":" + attempt + "}");
	}

	void proceed(String job, int attempt) throws IOException {
		send("{\"type\":\"proceed\",\"job_id\":\"" + job + "\",\"attempt\":" + attempt + "}");
	}

	/** Returns after the bridge has handled everything sent before. */
	void sync() throws IOException {
		send("{\"type\":\"ping\",\"seq\":99}");
		receive("pong");
	}

	/** The next message, or null once the bridge has closed the connection. */
	JsonObject receive() throws IOException {
		String line = in.readLine();
		return line == null ? null : JsonParser.parseString(line).getAsJsonObject();
	}

	/** Skips progress and logs, but nothing else. */
	JsonObject receive(String type) throws IOException {
		while (true) {
			JsonObject message = receive();
			if (message == null) {
				throw new IOException("closed while waiting for " + type);
			}
			String got = message.get("type").getAsString();
			if (got.equals(type)) {
				return message;
			}
			if (!got.equals("progress") && !got.equals("log")) {
				throw new IOException("expected " + type + " but got " + message);
			}
		}
	}

	/** Everything the bridge says before it answers a new ping. */
	List<JsonObject> drain() throws IOException {
		send("{\"type\":\"ping\",\"seq\":77}");
		List<JsonObject> seen = new ArrayList<>();
		while (true) {
			JsonObject message = receive();
			if (message == null) {
				throw new IOException("closed while draining");
			}
			if (message.get("type").getAsString().equals("pong")) {
				return seen;
			}
			seen.add(message);
		}
	}

	void hangUp() throws IOException {
		socket.close();
	}

	@Override
	public void close() throws IOException {
		if (socket != null) {
			socket.close();
		}
		server.close();
	}
}
