package dev.frameport.bridge.core;

import com.google.gson.JsonObject;
import dev.frameport.bridge.core.JobRunner.ReplaySlot;
import java.io.IOException;
import java.net.SocketException;
import java.util.function.LongSupplier;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

/**
 * Connects the game to Frameport and runs its jobs.
 *
 * <p>A network thread reads messages. The client thread does everything that touches the game: it calls
 * {@link #onFrame} once per frame.
 */
public final class Bridge {
	private static final Logger LOGGER = LoggerFactory.getLogger("frameport-bridge");
	private static final long CONNECT_RETRY_MS = 30_000;
	private static final long CONNECT_PAUSE_MS = 250;
	/** How long an idle game rests between two frames. It would otherwise draw as fast as it can. */
	private static final long IDLE_FRAME_MS = 200;

	private final ConnectionFile file;
	private final ExportBackend backend;
	private final LongSupplier millis;
	private final long connectRetryMs;
	private final long idleFrameMs;
	private final ReplaySlot slot = new ReplaySlot();

	private volatile Connection connection;

	/** Guards the two fields below. */
	private final Object lock = new Object();
	private JobRunner active;
	private JobKey activeKey;

	private volatile boolean quitRequested;

	private boolean greeted;
	private boolean inFrame;
	private boolean quit;

	public Bridge(ConnectionFile file, ExportBackend backend) {
		this(file, backend, () -> System.nanoTime() / 1_000_000, CONNECT_RETRY_MS, IDLE_FRAME_MS);
	}

	Bridge(ConnectionFile file, ExportBackend backend, LongSupplier millis, long connectRetryMs,
			long idleFrameMs) {
		this.file = file;
		this.backend = backend;
		this.millis = millis;
		this.connectRetryMs = connectRetryMs;
		this.idleFrameMs = idleFrameMs;
	}

	/** Called on the client thread at the start of every frame, also for frames inside another call. */
	public void onFrame() {
		JobRunner job;
		synchronized (lock) {
			job = active;
		}
		if (inFrame) {
			if (job != null) {
				job.nestedFrame();
			}
			return;
		}
		inFrame = true;
		try {
			if (job != null) {
				job.frame();
			} else if (quitRequested) {
				if (!quit) {
					quit = true;
					LOGGER.info("Closing the game.");
					backend.quit();
				}
			} else if (!greeted && backend.clientReady()) {
				greeted = true;
				ClientInfo info = backend.describe();
				Thread.ofPlatform().daemon().name("frameport-bridge").start(() -> serve(info));
			} else if (connection != null) {
				rest();
			}
		} finally {
			inFrame = false;
		}
	}

	/** Leaves the graphics card to another game until there is something to do. */
	private void rest() {
		synchronized (lock) {
			if (active == null && !quitRequested) {
				try {
					lock.wait(idleFrameMs);
				} catch (InterruptedException e) {
					Thread.currentThread().interrupt();
				}
			}
		}
	}

	private void serve(ClientInfo info) {
		try (Connection connection = Connection.open(file, connectRetryMs, CONNECT_PAUSE_MS)) {
			this.connection = connection;
			connection.send(BridgeMessage.hello(file.token(), info));
			String first = connection.readLine();
			if (first == null) {
				LOGGER.error("Frameport closed the connection without an answer.");
				return;
			}
			switch (HostMessage.parse(first)) {
				case HostMessage.Welcome welcome -> LOGGER.info("Connected to Frameport.");
				case HostMessage.Reject reject -> {
					LOGGER.error("Frameport rejected the bridge with {}: {}", reject.code(), reject.message());
					return;
				}
				default -> {
					LOGGER.error("Frameport did not answer the greeting.");
					return;
				}
			}
			for (String line = connection.readLine(); line != null; line = connection.readLine()) {
				handle(HostMessage.parse(line));
			}
			LOGGER.info("Frameport closed the connection.");
		} catch (SocketException e) {
			LOGGER.warn("The connection to Frameport was lost: {}", e.getMessage());
		} catch (IOException | RuntimeException e) {
			LOGGER.error("The connection to Frameport failed.", e);
		} catch (InterruptedException e) {
			Thread.currentThread().interrupt();
		} finally {
			stop();
		}
	}

	private void handle(HostMessage message) {
		switch (message) {
			case HostMessage.Ping ping -> connection.send(BridgeMessage.pong(ping.seq()));
			case HostMessage.Start start -> start(start);
			case HostMessage.Cancel cancel -> cancel(cancel.key());
			case HostMessage.Proceed proceed -> proceed(proceed.key());
			case HostMessage.Shutdown shutdown -> {
				LOGGER.info("Frameport asked the game to close.");
				stop();
			}
			case HostMessage.Unknown unknown -> LOGGER.debug("Ignoring a message of type {}.", unknown.type());
			case HostMessage.Welcome ignored -> LOGGER.debug("Ignoring a second welcome.");
			case HostMessage.Reject ignored -> LOGGER.debug("Ignoring a late reject.");
		}
	}

	private void start(HostMessage.Start start) {
		JobKey key = start.key();
		synchronized (lock) {
			if (key.equals(activeKey)) {
				// Answering BUSY here would end the attempt that is running.
				LOGGER.warn("Ignoring a repeated start for {} attempt {}.", key.jobId(), key.attempt());
				return;
			}
			try {
				if (activeKey != null || quitRequested) {
					throw new JobFailure(FailureCode.BUSY,
							quitRequested ? "The game is closing." : "Another job is active.");
				}
				JobRequest request = JobRequest.parse(key, start.body());
				active = new JobRunner(request, backend, slot, json -> sendFor(key, json),
						(text, error) -> warn(key, text, error), millis);
				activeKey = key;
				lock.notifyAll();
			} catch (JobFailure e) {
				LOGGER.warn("Refusing {} attempt {}: {}", key.jobId(), key.attempt(), e.getMessage());
				connection.send(BridgeMessage.failed(key, e));
				return;
			}
			LOGGER.info("Accepted {} attempt {}.", key.jobId(), key.attempt());
			connection.send(BridgeMessage.accepted(key));
		}
	}

	private void proceed(JobKey key) {
		synchronized (lock) {
			if (key.equals(activeKey)) {
				active.proceed();
			} else {
				LOGGER.debug("Ignoring a proceed for an attempt that is not active.");
			}
		}
	}

	private void cancel(JobKey key) {
		synchronized (lock) {
			if (key.equals(activeKey)) {
				LOGGER.info("Cancelling {} attempt {}.", key.jobId(), key.attempt());
				active.cancel();
			} else {
				LOGGER.debug("Ignoring a cancel for an attempt that is not active.");
			}
		}
	}

	/** Sends a job message, and frees the slot before an ending can reach the host. */
	private void sendFor(JobKey key, JsonObject json) {
		synchronized (lock) {
			if (active.ended()) {
				active = null;
				activeKey = null;
				LOGGER.info("Finished {} attempt {}: {}.", key.jobId(), key.attempt(), json.get("type").getAsString());
			}
			connection.send(json);
		}
	}

	/** Logs a problem here in full, and at the host as one line. */
	private void warn(JobKey key, String text, Throwable error) {
		LOGGER.warn(text, error);
		StringBuilder line = new StringBuilder(text);
		int depth = 0;
		for (Throwable t = error; t != null && depth < 8; t = t.getCause(), depth++) {
			line.append(" / ").append(t);
		}
		connection.send(BridgeMessage.log("warn", line.toString(), key));
	}

	/** Ends the active job, then lets the client thread close the game. */
	private void stop() {
		synchronized (lock) {
			quitRequested = true;
			lock.notifyAll();
			if (active != null) {
				active.cancel();
			}
		}
	}
}
