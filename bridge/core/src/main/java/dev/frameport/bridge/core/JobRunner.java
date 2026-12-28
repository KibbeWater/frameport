package dev.frameport.bridge.core;

import dev.frameport.bridge.core.BridgeMessage.Phase;
import com.google.gson.JsonObject;
import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.function.BiConsumer;
import java.util.function.Consumer;
import java.util.function.LongSupplier;

/** Takes one attempt from {@code start} to its only ending. Runs on the client thread, except {@link #cancel}. */
final class JobRunner implements ExportObserver {
	/** Shorter than the five minutes of silence after which the host gives up. */
	static final long OPEN_TIMEOUT_MS = 4 * 60_000;
	/** Flashback waits for missing chunks and skins itself, so a slow world may go on after this. */
	static final long SETTLE_TIMEOUT_MS = 90_000;
	static final long EXPORT_START_TIMEOUT_MS = 30_000;
	static final long HEARTBEAT_MS = 5_000;
	static final long FRAME_INTERVAL_MS = 100;

	private enum Step {
		OPEN,
		WAIT_FOR_REPLAY,
		SETTLE,
		WAIT_FOR_EXPORT,
		EXPORTING,
		ENDED
	}

	private final JobRequest request;
	private final ExportBackend backend;
	private final ReplaySlot slot;
	private final Consumer<JsonObject> out;
	private final BiConsumer<String, Throwable> warn;
	private final LongSupplier millis;

	private volatile boolean cancelled;
	private volatile boolean held;

	private Step step = Step.OPEN;
	private long stepStarted;
	private Phase phase;
	private long lastProgress;
	private int done;
	private int total;
	private boolean ownsOutput;
	private EncoderStart encoder;
	private Applied applied;
	private SceneReport scene;
	private boolean sceneReady;
	private boolean worldChanged;
	private long started;
	private Long holdStarted;
	private long heldMs;
	private Long warmupStarted;
	private Long exportStarted;

	JobRunner(JobRequest request, ExportBackend backend, ReplaySlot slot, Consumer<JsonObject> out,
			BiConsumer<String, Throwable> warn, LongSupplier millis) {
		this.request = request;
		this.backend = backend;
		this.slot = slot;
		this.out = out;
		this.warn = warn;
		this.millis = millis;
		held = request.hold();
	}

	/** Which replay the game has open. Outlives a job so that the next one can reuse it. */
	static final class ReplaySlot {
		private String digest;
	}

	/** Safe from any thread. */
	void cancel() {
		cancelled = true;
	}

	/** Safe from any thread. */
	void proceed() {
		held = false;
	}

	boolean ended() {
		return step == Step.ENDED;
	}

	/** Called once per rendered frame until {@link #ended}. */
	void frame() {
		if (step == Step.EXPORTING) {
			// Flashback runs an export inside a single frame. Getting here means it left without a closing call.
			onError(new JobFailure(FailureCode.EXPORT_FAILED, "Flashback left the export without a result."));
			return;
		}
		if (cancelled) {
			backend.withdrawExport();
			finishCancelled();
			return;
		}
		try {
			advance();
		} catch (JobFailure e) {
			fail(e);
		} catch (RuntimeException | LinkageError e) {
			fail(new JobFailure(FailureCode.INTERNAL, "The bridge hit an unexpected error.", e));
		}
	}

	/** Called for frames that render while {@link ExportBackend#openReplay} is still running. */
	void nestedFrame() {
		report(phase == null ? Phase.LOADING : phase);
	}

	private void advance() throws JobFailure {
		switch (step) {
			case OPEN -> open();
			case WAIT_FOR_REPLAY -> {
				report(Phase.LOADING);
				if (backend.replayReady()) {
					slot.digest = request.replayDigest();
					prepare();
				} else if (stepAge() > OPEN_TIMEOUT_MS) {
					throw new JobFailure(FailureCode.REPLAY_LOAD_FAILED, "The replay took too long to open.");
				}
			}
			case SETTLE -> {
				report(Phase.LOADING);
				boolean settled = backend.settled();
				if (!settled && stepAge() > SETTLE_TIMEOUT_MS) {
					warn.accept("The world was still loading after " + SETTLE_TIMEOUT_MS / 1000
							+ " seconds. The export starts anyway.", null);
					settled = true;
				}
				if (settled) {
					ownsOutput = true;
					enter(Step.WAIT_FOR_EXPORT);
					backend.startExport(request, this);
				}
			}
			case WAIT_FOR_EXPORT -> {
				report(Phase.LOADING);
				if (stepAge() > EXPORT_START_TIMEOUT_MS) {
					backend.withdrawExport();
					throw new JobFailure(FailureCode.EXPORT_FAILED, "Flashback did not start the export.");
				}
			}
			case EXPORTING, ENDED -> throw new IllegalStateException("no frame expected in " + step);
		}
	}

	private void open() throws JobFailure {
		started = millis.getAsLong();
		report(Phase.LOADING);
		if (Files.exists(request.output())) {
			throw new JobFailure(FailureCode.INVALID_REQUEST, "The output file already exists.");
		}
		if (!Files.isRegularFile(request.replay())) {
			throw new JobFailure(FailureCode.REPLAY_LOAD_FAILED, "The replay file is missing.");
		}
		backend.validate(request);
		if (request.replayDigest().equals(slot.digest) && backend.replayOpen()) {
			prepare();
			return;
		}
		slot.digest = null;
		enter(Step.WAIT_FOR_REPLAY);
		backend.openReplay(request.replay());
	}

	private void prepare() throws JobFailure {
		enter(Step.SETTLE);
		backend.prepare(request);
	}

	private void enter(Step next) {
		step = next;
		stepStarted = millis.getAsLong();
	}

	private long stepAge() {
		return millis.getAsLong() - stepStarted;
	}

	@Override
	public void onSeeking() {
		step = Step.EXPORTING;
		// Seeking also happens between real frames, which must not reset the phase.
		report(phase == null ? Phase.LOADING : phase);
	}

	@Override
	public void onWarmupFrame() {
		step = Step.EXPORTING;
		if (warmupStarted == null) {
			warmupStarted = millis.getAsLong();
		}
		report(Phase.WARMUP);
	}

	@Override
	public void onEncoderStarted(EncoderStart start) {
		encoder = start;
	}

	@Override
	public void onSceneReady() {
		sceneReady = true;
	}

	@Override
	public void onSceneClosed(SceneReport report, boolean changed) {
		scene = report;
		worldChanged = changed;
	}

	@Override
	public void onApplied(Applied settings) {
		applied = settings;
	}

	@Override
	public void onFrame(int done, int total) {
		step = Step.EXPORTING;
		if (exportStarted == null) {
			exportStarted = millis.getAsLong();
		}
		this.done = Math.max(this.done, done);
		this.total = total;
		report(Phase.RENDERING);
	}

	@Override
	public void onFinishing() {
		report(Phase.FINISHING);
	}

	@Override
	public boolean held() {
		if (!held) {
			if (holdStarted != null && heldMs == 0) {
				heldMs = Math.max(1, millis.getAsLong() - holdStarted);
			}
			return false;
		}
		if (holdStarted == null) {
			holdStarted = millis.getAsLong();
			out.accept(BridgeMessage.held(request.key()));
		}
		return true;
	}

	@Override
	public boolean stopRequested() {
		return cancelled;
	}

	@Override
	public void onEnded(int framesWritten) {
		if (worldChanged) {
			// The next job may use the same replay, but not what this scene left of its world.
			slot.digest = null;
		}
		if (cancelled) {
			finishCancelled();
			return;
		}
		try {
			complete(framesWritten);
		} catch (JobFailure e) {
			fail(e);
		}
	}

	@Override
	public void onError(Throwable error) {
		if (cancelled && !(error instanceof JobFailure failure && failure.code() == FailureCode.SCENE_FAILED)) {
			// The world may be half way through a seek.
			slot.digest = null;
			finishCancelled();
		} else {
			fail(JobFailure.fromExport(error));
		}
	}

	private void complete(int framesWritten) throws JobFailure {
		if (request.scene() != null && !sceneReady) {
			throw new JobFailure(FailureCode.SCENE_FAILED, "The scene was never staged.");
		}
		if (total == 0 || framesWritten < total) {
			throw new JobFailure(FailureCode.EXPORT_FAILED, "The export stopped before the last frame.");
		}
		long bytes;
		try {
			bytes = Files.size(request.output());
		} catch (IOException e) {
			throw new JobFailure(FailureCode.EXPORT_FAILED, "The export did not produce a file.", e);
		}
		if (bytes == 0) {
			throw new JobFailure(FailureCode.EXPORT_FAILED, "The export produced an empty file.");
		}
		if (encoder == null) {
			throw new JobFailure(FailureCode.EXPORT_FAILED, "The export did not start an encoder.");
		}
		if (!encoder.name().equals(request.encoder())) {
			throw new JobFailure(FailureCode.UNSUPPORTED_ENCODER, "FFmpeg used another encoder than the one requested.");
		}
		if (encoder.width() != request.width() || encoder.height() != request.height()) {
			throw new JobFailure(FailureCode.UNSUPPORTED_SETTING, "The encoder cannot produce this video size.");
		}
		List<String> substitutions = new ArrayList<>();
		if (encoder.bitrate() != request.bitrate()) {
			substitutions.add("Flashback set the video bitrate to " + encoder.bitrate() + " instead of "
					+ request.bitrate() + " bits per second.");
		}
		long now = millis.getAsLong();
		long loaded = warmupStarted != null ? warmupStarted : exportStarted;
		step = Step.ENDED;
		out.accept(BridgeMessage.completed(request.key(), encoder.name(), bytes, framesWritten, substitutions,
				loaded - started - heldMs, holdStarted == null ? null : heldMs,
				warmupStarted == null ? null : exportStarted - warmupStarted, now - exportStarted, applied,
				scene));
	}

	private void fail(JobFailure failure) {
		// Whatever went wrong, the next job starts from a freshly opened replay.
		slot.digest = null;
		warn.accept("Attempt failed with " + failure.code() + ": " + failure.getMessage(), failure.getCause());
		deletePartialOutput();
		step = Step.ENDED;
		out.accept(BridgeMessage.failed(request.key(), failure));
	}

	private void finishCancelled() {
		deletePartialOutput();
		step = Step.ENDED;
		out.accept(BridgeMessage.cancelled(request.key()));
	}

	private void deletePartialOutput() {
		// Before the export starts, a file at that path is not ours.
		if (!ownsOutput) {
			return;
		}
		Path output = request.output();
		try {
			Files.deleteIfExists(output);
		} catch (IOException e) {
			warn.accept("The partial output could not be deleted.", e);
		}
	}

	private void report(Phase next) {
		long now = millis.getAsLong();
		if (next == phase) {
			long interval = next == Phase.RENDERING ? FRAME_INTERVAL_MS : HEARTBEAT_MS;
			if (now - lastProgress < interval) {
				return;
			}
		} else if (phase != null && next.compareTo(phase) < 0) {
			return;
		}
		phase = next;
		lastProgress = now;
		out.accept(BridgeMessage.progress(request.key(), next, done, total));
	}
}
