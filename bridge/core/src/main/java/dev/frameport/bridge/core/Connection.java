package dev.frameport.bridge.core;

import com.google.gson.JsonObject;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.ConnectException;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.LinkedBlockingQueue;

/** The socket to Frameport: one JSON object per line. Sending never blocks the caller. */
final class Connection implements AutoCloseable {
	static final int MAX_LINE = 1024 * 1024;

	private static final int MAX_QUEUED = 4096;
	private static final int CONNECT_TIMEOUT_MS = 5000;

	private final Socket socket;
	private final InputStream in;
	private final byte[] buffer = new byte[8192];
	private int position;
	private int limit;
	private final BlockingQueue<JsonObject> outgoing = new LinkedBlockingQueue<>(MAX_QUEUED);
	private final Thread writer;

	private Connection(Socket socket) throws IOException {
		this.socket = socket;
		this.in = socket.getInputStream();
		OutputStream out = socket.getOutputStream();
		this.writer = Thread.ofPlatform().daemon().name("frameport-bridge-writer").start(() -> write(out));
	}

	/** Retries while the port refuses, because the host may still be opening it. */
	static Connection open(ConnectionFile file, long retryMs, long pauseMs) throws IOException, InterruptedException {
		long deadline = System.nanoTime() + retryMs * 1_000_000;
		while (true) {
			Socket socket = new Socket();
			try {
				socket.setTcpNoDelay(true);
				socket.connect(new InetSocketAddress(ConnectionFile.HOST, file.port()), CONNECT_TIMEOUT_MS);
				return new Connection(socket);
			} catch (IOException e) {
				socket.close();
				if (!(e instanceof ConnectException) || System.nanoTime() - deadline >= 0) {
					throw e;
				}
			}
			Thread.sleep(pauseMs);
		}
	}

	void send(JsonObject message) {
		if (!outgoing.offer(message)) {
			// The host stopped reading. Dropping a message silently could lose an ending.
			close();
		}
	}

	/** The next line without its newline, or null at the end of the stream. */
	String readLine() throws IOException {
		ByteArrayOutputStream line = new ByteArrayOutputStream();
		while (true) {
			for (int i = position; i < limit; i++) {
				if (buffer[i] == '\n') {
					line.write(buffer, position, i - position);
					position = i + 1;
					checkLength(line.size() + 1);
					return line.toString(StandardCharsets.UTF_8);
				}
			}
			line.write(buffer, position, limit - position);
			checkLength(line.size() + 1);
			position = 0;
			limit = in.read(buffer);
			if (limit < 0) {
				limit = 0;
				return null;
			}
		}
	}

	private static void checkLength(int length) throws IOException {
		if (length > MAX_LINE) {
			throw new IOException("The host sent a line over 1 MiB.");
		}
	}

	private void write(OutputStream out) {
		try {
			while (true) {
				byte[] line = (outgoing.take() + "\n").getBytes(StandardCharsets.UTF_8);
				if (line.length > MAX_LINE) {
					throw new IOException("A message is over 1 MiB.");
				}
				out.write(line);
				out.flush();
			}
		} catch (IOException | InterruptedException e) {
			close();
		}
	}

	/** Also ends a {@link #readLine} that is waiting in another thread. */
	@Override
	public void close() {
		writer.interrupt();
		try {
			socket.close();
		} catch (IOException e) {
			// Nothing is left to release.
		}
	}
}
