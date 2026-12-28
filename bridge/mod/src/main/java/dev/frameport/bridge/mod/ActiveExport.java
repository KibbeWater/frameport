package dev.frameport.bridge.mod;

import com.moulberry.flashback.exporting.ExportJob;
import dev.frameport.bridge.core.Applied;
import dev.frameport.bridge.core.ExportObserver;
import dev.frameport.bridge.core.FailureCode;
import dev.frameport.bridge.core.JobFailure;
import dev.frameport.bridge.core.JobRequest;
import dev.frameport.scene.api.SceneTime;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.TimeUnit;
import net.minecraft.client.Camera;
import net.minecraft.client.Minecraft;
import net.minecraft.client.renderer.state.level.LevelRenderState;

/**
 * The export that belongs to the bridge, if there is one. Client thread only.
 *
 * <p>The mixins look here first, so an export that a person starts by hand is left alone.
 */
public final class ActiveExport {
	/** Frames that Iris gets to start a shader pack. */
	private static final int SHADER_START = 5;

	private static final long HOLD_POLL = TimeUnit.MILLISECONDS.toNanos(5);

	private static ActiveExport current;

	private final ExportJob job;
	private final ExportObserver observer;
	private final JobRequest request;
	private final Terrain terrain = new Terrain();
	/** Null without a scene. */
	private final SceneStage stage;
	/** Null unless the picture is depth. */
	private final DepthPicture depth;
	private CameraTrack track;
	private boolean running;
	private boolean rendering;
	/** Whether the frame that renders next is kept. */
	private boolean keep;
	private int kept;
	private int discarded;
	private String shaderPack;
	private Throwable moveError;

	private ActiveExport(ExportJob job, ExportObserver observer, JobRequest request, SceneStage stage) {
		this.job = job;
		this.observer = observer;
		this.request = request;
		this.stage = stage;
		depth = request.depth() ? new DepthPicture(request.depthRange()) : null;
	}

	public DepthPicture depth() {
		return depth;
	}

	static void prepare(ExportJob job, ExportObserver observer, JobRequest request) throws JobFailure {
		SceneStage stage = request.scene() == null ? null
				: new SceneStage(request, SceneProviders.find(request.scene()));
		current = new ActiveExport(job, observer, request, stage);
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
		return request.warmupFrames();
	}

	public Terrain terrain() {
		return terrain;
	}

	public void begin() {
		running = true;
	}

	/** The replay is at the first tick and the camera is in place. Nothing has rendered. */
	public void positioned() throws JobFailure, IOException {
		if (request.cameraTrack()) {
			track = new CameraTrack(request);
		}
		if (stage != null) {
			stage.open(observer, this::stopEarlyIfAsked);
		}
		waitForTurn();
	}

	/** Everything is loaded and nothing has rendered, so waiting here costs the graphics card nothing. */
	private void waitForTurn() {
		while (observer.held()) {
			seeking();
			long next = System.nanoTime() + HOLD_POLL;
			// The game's own tasks go on, such as textures that arrive late.
			Minecraft.getInstance().managedBlock(() -> System.nanoTime() - next >= 0);
		}
	}

	/** Flashback took a buffer for the next frame, which makes it a real one. */
	public void frameTaken() {
		keep = true;
	}

	/** Call it before a frame renders. {@code shotTick} is Flashback's own clock, which starts at zero. */
	public void beforeRender(double shotTick) throws JobFailure {
		if (stage != null) {
			stage.frame(new SceneTime(request.startTick(), shotTick, kept, !keep));
		}
	}

	/** Call it once the frame is complete. */
	public void afterRender(double shotTick) throws JobFailure, IOException {
		if (kept == 0 && (keep || discarded == SHADER_START)) {
			checkShaders();
		}
		if (!keep) {
			discarded++;
			return;
		}
		if (track != null) {
			track.add(shotTick);
		}
		keep = false;
		kept++;
	}

	/** Without its shader pack a video looks nothing like it should, and no error says so. */
	private void checkShaders() throws JobFailure {
		shaderPack = Shaders.active();
		if (request.shaders() && shaderPack == null) {
			throw new JobFailure(FailureCode.UNSUPPORTED_SETTING,
					"The profile's shader pack is not drawing. Iris could not load it, or it is turned off.");
		}
	}

	/** Lets the scene change what is drawn of entities. */
	public void entitiesExtracted(Camera camera, LevelRenderState state, boolean shadow) throws JobFailure {
		if (stage != null) {
			stage.entities(camera, state, shadow);
		}
	}

	/** Flashback adds one frame at the very end of some shots, which would belong to the next one. */
	public <T> List<T> trim(List<T> ticks) {
		long expected = Math.round((request.endTick() - request.startTick()) / 20.0 * request.fps());
		return expected > 0 && ticks.size() == expected + 1 ? new ArrayList<>(ticks.subList(0, (int) expected)) : ticks;
	}

	/** Reports how the run ended. {@code error} is null when it returned normally. */
	public void end(int framesWritten, Throwable error) {
		Throwable problem = error != null ? error : moveError;
		if (stage != null) {
			JobFailure failure = stage.close(observer);
			if (failure != null) {
				// The game must not be used again, whatever else went wrong.
				problem = problem == null ? failure
						: new JobFailure(FailureCode.SCENE_FAILED,
								JobFailure.fromExport(problem).getMessage() + " " + failure.getMessage(), problem);
			}
		}
		if (track != null) {
			try {
				track.close();
			} catch (IOException | IllegalStateException e) {
				problem = problem != null ? problem : e;
			}
		}
		current = null;
		observer.onApplied(new Applied(discarded, request.supersampling(), shaderPack));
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

	static final class StoppedException extends RuntimeException {
		private static final long serialVersionUID = 1L;

		private StoppedException() {
			super("The export was cancelled.", null, false, false);
		}
	}
}
