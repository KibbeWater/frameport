package dev.frameport.bridge.mod;

import com.google.gson.JsonObject;
import dev.frameport.bridge.core.ExportObserver;
import dev.frameport.bridge.core.FailureCode;
import dev.frameport.bridge.core.JobFailure;
import dev.frameport.bridge.core.JobRequest;
import dev.frameport.bridge.core.SceneProviderInfo;
import dev.frameport.bridge.core.SceneReport;
import dev.frameport.scene.api.EntityPass;
import dev.frameport.scene.api.Scene;
import dev.frameport.scene.api.SceneContext;
import dev.frameport.scene.api.SceneException;
import dev.frameport.scene.api.SceneTime;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.TimeUnit;
import java.util.regex.Pattern;
import net.minecraft.client.Camera;
import net.minecraft.client.Minecraft;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.client.renderer.state.level.LevelRenderState;

/** Runs one job's scene from its first call to its last. Client thread only. */
final class SceneStage implements SceneContext {
	private static final long PATIENCE = TimeUnit.MINUTES.toNanos(2);
	private static final long POLL = TimeUnit.MILLISECONDS.toNanos(5);
	private static final int MAX_WARNINGS = 20;
	private static final int MAX_WARNING_LENGTH = 300;
	private static final Pattern OUTPUT_NAME = Pattern.compile("[a-z0-9][a-z0-9._-]{0,63}");

	private final JobRequest request;
	private final SceneProviderInfo provider;
	private final List<String> warnings = new ArrayList<>();
	private final StagedBlocks blocks = new StagedBlocks();
	private final StagedTextures textures = new StagedTextures(this);

	private Scene scene;
	private SceneTime time;
	private long setupNanos;

	SceneStage(JobRequest request, SceneProviderInfo provider) {
		this.request = request;
		this.provider = provider;
		time = new SceneTime(request.startTick(), 0, 0, true);
	}

	private interface Step {
		void run() throws Exception;
	}

	/** Returns when the scene is ready. */
	void open(ExportObserver observer, Runnable stopIfAsked) throws JobFailure {
		long started = System.nanoTime();
		call("could not stage the shot", () -> {
			scene = SceneProviders.create(provider).open(this);
			if (scene == null) {
				throw new SceneException("It returned no scene.");
			}
			blocks.apply();
			while (!scene.ready()) {
				if (System.nanoTime() - started > PATIENCE) {
					throw new SceneException("It was not ready after two minutes.");
				}
				observer.onSeeking();
				stopIfAsked.run();
				long next = System.nanoTime() + POLL;
				Minecraft.getInstance().managedBlock(() -> System.nanoTime() - next >= 0);
			}
		});
		setupNanos = System.nanoTime() - started;
		observer.onSceneReady();
	}

	void frame(SceneTime now) throws JobFailure {
		time = now;
		call("failed at tick " + now.shotTick() + " of the shot", () -> {
			scene.frame(now);
			blocks.apply();
		});
	}

	void entities(Camera camera, LevelRenderState state, boolean shadow) throws JobFailure {
		// The game may draw once more while the scene is still being staged.
		if (scene != null) {
			call("failed at tick " + time.shotTick() + " of the shot",
					() -> scene.entities(new EntityPass(time, camera, state, shadow)));
		}
	}

	/** Undoes everything. Returns what went wrong, or null. */
	JobFailure close(ExportObserver observer) {
		JobFailure failure = null;
		try {
			if (scene != null) {
				call("could not clean up after the shot", scene::close);
			}
		} catch (JobFailure e) {
			failure = e;
		}
		int changed = blocks.size();
		int loaded = textures.size();
		boolean restored = blocks.restore();
		textures.release();
		observer.onSceneClosed(new SceneReport(provider, request.scene().providerApi(), assets().size(),
				TimeUnit.NANOSECONDS.toMillis(setupNanos), changed, loaded, List.copyOf(warnings)),
				!restored || failure != null);
		return failure;
	}

	private void call(String problem, Step step) throws JobFailure {
		try {
			step.run();
		} catch (JobFailure | ActiveExport.StoppedException e) {
			throw e;
		} catch (SceneException e) {
			throw new JobFailure(FailureCode.SCENE_FAILED, "The scene provider '" + provider.provider() + "' "
					+ problem + ": " + e.getMessage(), e);
		} catch (Exception | LinkageError | AssertionError | StackOverflowError e) {
			throw new JobFailure(FailureCode.SCENE_FAILED, "The scene provider '" + provider.provider() + "' "
					+ problem + ". It stopped with " + e.getClass().getSimpleName() + ". The log has the details.", e);
		}
	}

	@Override
	public int providerApi() {
		return request.scene().providerApi();
	}

	@Override
	public JsonObject options() {
		return request.scene().options().deepCopy();
	}

	@Override
	public Map<String, Path> assets() {
		return request.scene().assets();
	}

	@Override
	public Path asset(String name) throws SceneException {
		Path file = assets().get(name);
		if (file == null) {
			throw new SceneException("The shot has no asset '" + name + "'.");
		}
		return file;
	}

	@Override
	public int startTick() {
		return request.startTick();
	}

	@Override
	public int endTick() {
		return request.endTick();
	}

	@Override
	public double fps() {
		return request.fps();
	}

	@Override
	public SceneTime time() {
		return time;
	}

	@Override
	public ClientLevel level() {
		return Minecraft.getInstance().level;
	}

	@Override
	public StagedBlocks blocks() {
		return blocks;
	}

	@Override
	public StagedTextures textures() {
		return textures;
	}

	@Override
	public Path output(String name) throws SceneException {
		if (request.files() == null) {
			throw new SceneException("This Frameport does not take files from scenes.");
		}
		if (!OUTPUT_NAME.matcher(name).matches() || name.equals(CameraTrack.FILE)) {
			throw new SceneException("'" + name + "' cannot be the name of a file.");
		}
		Path file = request.files().resolve(name);
		if (Files.exists(file)) {
			throw new SceneException("The file '" + name + "' was already written.");
		}
		return file;
	}

	@Override
	public void warn(String message) {
		BridgeClient.LOGGER.warn("{}: {}", provider.provider(), message);
		if (warnings.size() < MAX_WARNINGS) {
			warnings.add(message.length() > MAX_WARNING_LENGTH ? message.substring(0, MAX_WARNING_LENGTH) : message);
		}
	}
}
