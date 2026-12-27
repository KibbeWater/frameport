package dev.frameport.bridge.mod;

import com.moulberry.flashback.exporting.ExportJob;
import dev.frameport.bridge.core.ExportObserver;

/**
 * The export that belongs to the bridge, if there is one. Client thread only.
 *
 * <p>The mixins look here first, so an export that a person starts by hand is left alone.
 */
public final class ActiveExport {
	private static ActiveExport current;

	private final ExportJob job;
	private final ExportObserver observer;
	private final int warmupFrames;
	private final Terrain terrain = new Terrain();
	private boolean running;
	private boolean rendering;
	private Throwable moveError;

	private ActiveExport(ExportJob job, ExportObserver observer, int warmupFrames) {
		this.job = job;
		this.observer = observer;
		this.warmupFrames = warmupFrames;
	}

	static void prepare(ExportJob job, ExportObserver observer, int warmupFrames) {
		current = new ActiveExport(job, observer, warmupFrames);
	}

	/** Forgets an export that has not started, and returns its job. */
	static ExportJob withdraw() {
		if (current == null || current.running) {
			return null;
		}
		ExportJob job = current.job;
		current = null;
		return job;
	}

	static boolean isRunning() {
		return current != null && current.running;
	}

	/** The bridge's export if {@code job} is it, else null. */
	public static ActiveExport of(Object job) {
		return current != null && current.job == job ? current : null;
	}

	/** The bridge's export while it runs, else null. */
	public static ActiveExport running() {
		return isRunning() ? current : null;
	}

	public ExportObserver observer() {
		return observer;
	}

	public int warmupFrames() {
		return warmupFrames;
	}

	public Terrain terrain() {
		return terrain;
	}

	public void begin() {
		running = true;
	}

	/** Reports how the run ended. {@code error} is null when it returned normally. */
	public void end(int framesWritten, Throwable error) {
		current = null;
		Throwable problem = error != null ? error : moveError;
		if (problem == null) {
			observer.onEnded(framesWritten);
		} else {
			observer.onError(problem);
		}
	}

	public void frameRendered(int done, int total) {
		rendering = true;
		observer.onFrame(done, total);
	}

	public void seeking() {
		observer.onSeeking();
		stopEarlyIfAsked();
	}

	public void framePresented() {
		if (!rendering) {
			observer.onWarmupFrame();
			stopEarlyIfAsked();
		}
	}

	/** Flashback only logs it when the finished file cannot be moved into place. */
	public void moveFailed(Throwable error) {
		moveError = error;
	}

	/**
	 * Before the first real frame no encoder is open, so an exception is a safe way out. Later the export has to end
	 * through Flashback's own cancel path, which lets the encoder finish.
	 */
	private void stopEarlyIfAsked() {
		if (!rendering && observer.stopRequested()) {
			throw new StoppedException();
		}
	}

	private static final class StoppedException extends RuntimeException {
		private static final long serialVersionUID = 1L;

		private StoppedException() {
			super("The export was cancelled.", null, false, false);
		}
	}
}
