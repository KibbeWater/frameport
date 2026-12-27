package dev.frameport.bridge.mod;

import com.mojang.blaze3d.systems.RenderSystem;
import com.moulberry.flashback.Flashback;
import com.moulberry.flashback.combo_options.AudioCodec;
import com.moulberry.flashback.combo_options.VideoCodec;
import com.moulberry.flashback.combo_options.VideoContainer;
import com.moulberry.flashback.configuration.FlashbackConfigV1;
import com.moulberry.flashback.exporting.EncoderQuirks;
import com.moulberry.flashback.exporting.ExportJob;
import com.moulberry.flashback.exporting.ExportSettings;
import com.moulberry.flashback.exporting.PixelFormatHelper;
import com.moulberry.flashback.keyframe.handler.MinecraftKeyframeHandler;
import com.moulberry.flashback.playback.ReplayServer;
import com.moulberry.flashback.state.EditorState;
import dev.frameport.bridge.core.CameraPose;
import dev.frameport.bridge.core.ClientInfo;
import dev.frameport.bridge.core.Codec;
import dev.frameport.bridge.core.Encoder;
import dev.frameport.bridge.core.ExportBackend;
import dev.frameport.bridge.core.ExportObserver;
import dev.frameport.bridge.core.FailureCode;
import dev.frameport.bridge.core.JobFailure;
import dev.frameport.bridge.core.JobRequest;
import dev.frameport.bridge.mod.mixin.EditorStateManagerAccessor;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.locks.ReentrantLock;
import net.fabricmc.loader.api.FabricLoader;
import net.minecraft.client.InactivityFpsLimit;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.screens.LevelLoadingScreen;
import net.minecraft.client.gui.screens.Screen;
import net.minecraft.client.player.LocalPlayer;
import net.minecraft.world.phys.Vec3;
import org.bytedeco.ffmpeg.global.avutil;

/** Drives Flashback the way its own export window does. Client thread only. */
final class FlashbackBackend implements ExportBackend {
	/** Frames in a row with nothing left to load before the world counts as settled. */
	private static final int CALM_FRAMES = 40;
	/** Frames an unexpected screen may cover a loaded replay before it is closed. */
	private static final int MAX_COVERED_FRAMES = 200;

	private final Minecraft minecraft = Minecraft.getInstance();

	/** Where the replay put the viewer when it opened. Used when a job names no camera. */
	private CameraPose home;
	private int coveredFrames;

	private EditorState editorState;
	private CameraPose camera;
	private int startTick;
	private int waitTick;
	private CompletableFuture<Void> seek;
	private boolean framed;
	private int calmFrames;

	@Override
	public boolean clientReady() {
		if (!minecraft.isGameLoadFinished() || minecraft.gui.overlay() != null || minecraft.gui.screen() == null) {
			return false;
		}
		// Frameport's window rarely has focus. Neither setting may slow the game down or stop it.
		minecraft.options.pauseOnLostFocus = false;
		minecraft.options.inactivityFpsLimit().set(InactivityFpsLimit.MINIMIZED);
		// New terrain would fade in during the video.
		minecraft.options.chunkSectionFadeInTime().set(0.0);
		return true;
	}

	@Override
	public ClientInfo describe() {
		List<Encoder> encoders = new ArrayList<>();
		for (Codec codec : Codec.values()) {
			for (String name : encoderNames(codec)) {
				encoders.add(new Encoder(name, codec));
			}
		}
		if (encoders.isEmpty()) {
			BridgeClient.LOGGER.warn("Flashback found no usable video encoder.");
		}
		return new ClientInfo(version("minecraft"), version("fabricloader"), version("flashback"),
				version("frameport-bridge"), version("iris"), version("sodium"), encoders,
				RenderSystem.getDevice().getDeviceInfo().limits().maxTextureSize(), SceneProviders.list());
	}

	private static String version(String mod) {
		return FabricLoader.getInstance().getModContainer(mod)
				.map(container -> container.getMetadata().getVersion().getFriendlyString())
				.orElse(null);
	}

	private static VideoCodec flashbackCodec(Codec codec) {
		return switch (codec) {
			case H264 -> VideoCodec.H264;
			case H265 -> VideoCodec.H265;
			case AV1 -> VideoCodec.AV1;
			case PRORES -> VideoCodec.PRO_RES;
		};
	}

	/** Flashback tries each encoder once and lists the working ones, preferred first. */
	private static List<String> encoderNames(Codec codec) {
		return Arrays.asList(flashbackCodec(codec).getEncoders());
	}

	private static VideoContainer container(JobRequest request) {
		return request.quickTime() ? VideoContainer.MOV : VideoContainer.MP4;
	}

	@Override
	public void validate(JobRequest request) throws JobFailure {
		String encoder = request.encoder();
		if (!encoderNames(request.codec()).contains(encoder)) {
			throw new JobFailure(FailureCode.UNSUPPORTED_ENCODER,
					"The encoder " + encoder + " is not available for " + request.codec().wireName() + ".");
		}
		if (!Arrays.asList(container(request).getSupportedVideoCodecs(false)).contains(flashbackCodec(request.codec()))) {
			throw new JobFailure(FailureCode.UNSUPPORTED_SETTING, "A " + container(request).text()
					+ " file cannot hold " + request.codec().wireName() + " video.");
		}
		if (request.transparent() && !hasAlpha(request)) {
			throw new JobFailure(FailureCode.UNSUPPORTED_SETTING,
					"The encoder " + encoder + " cannot store transparency.");
		}
		if (request.scene() != null) {
			SceneProviders.find(request.scene());
		}
		int width = request.width();
		int height = request.height();
		// Flashback would quietly scale the video to fit these limits.
		int smallest = EncoderQuirks.minimumFrameSize(encoder);
		int largest = EncoderQuirks.maximumFrameSize(encoder);
		if (Math.min(width, height) < smallest || Math.max(width, height) > largest
				|| (long) width * height > EncoderQuirks.maximumFrameArea(encoder)) {
			throw new JobFailure(FailureCode.UNSUPPORTED_SETTING,
					"The encoder " + encoder + " cannot produce a video of " + width + " by " + height + " pixels.");
		}
		long rendered = Math.max(width, height) * (request.supersampling() ? 2L : 1L);
		if (rendered > RenderSystem.getDevice().getDeviceInfo().limits().maxTextureSize()) {
			throw new JobFailure(FailureCode.UNSUPPORTED_SETTING, "The graphics card cannot render frames this large.");
		}
		if (request.fps() < 1) {
			throw new JobFailure(FailureCode.UNSUPPORTED_SETTING, "Flashback needs at least 1 frame per second.");
		}
		if (request.audio() && AudioCodec.AAC.getEncoders().length == 0) {
			throw new JobFailure(FailureCode.UNSUPPORTED_SETTING, "No AAC encoder is available.");
		}
	}

	private static boolean hasAlpha(JobRequest request) {
		return flashbackCodec(request.codec()).supportsTransparency() && PixelFormatHelper.doesPixelFormatSupportTransparency(
				PixelFormatHelper.getBestPixelFormat(request.encoder(), avutil.AV_PIX_FMT_RGBA, true));
	}

	@Override
	public boolean replayOpen() {
		ReplayServer server = Flashback.getReplayServer();
		return server != null && server.isRunning() && minecraft.level != null && minecraft.player != null;
	}

	@Override
	public void openReplay(Path replay) throws JobFailure {
		home = null;
		coveredFrames = 0;
		try {
			Flashback.openReplayWorld(replay);
		} catch (RuntimeException e) {
			throw new JobFailure(FailureCode.REPLAY_LOAD_FAILED, "Flashback could not open the replay.", e);
		}
		// Flashback logs an unreadable replay and returns without opening anything.
		if (Flashback.getReplayServer() == null) {
			throw new JobFailure(FailureCode.REPLAY_LOAD_FAILED, "Flashback could not read the replay.");
		}
	}

	@Override
	public boolean replayReady() throws JobFailure {
		ReplayServer server = requireServer();
		if (!server.isReady() || minecraft.level == null || minecraft.player == null
				|| minecraft.gui.overlay() != null) {
			return false;
		}
		Screen screen = minecraft.gui.screen();
		if (screen != null) {
			if (!(screen instanceof LevelLoadingScreen) && ++coveredFrames >= MAX_COVERED_FRAMES) {
				BridgeClient.LOGGER.warn("Closing {} because it covers the replay.", screen.getClass().getName());
				minecraft.gui.setScreen(null);
			}
			return false;
		}
		if (server.failedToLoadRegistryDataWarning || server.failedToSpawnPlayerWarning) {
			BridgeClient.LOGGER.warn("Flashback opened the replay but could not load all of its data.");
		}
		LocalPlayer player = minecraft.player;
		home = new CameraPose(player.getX(), player.getY(), player.getZ(), player.getYRot(), player.getXRot());
		return true;
	}

	private static ReplayServer requireServer() throws JobFailure {
		ReplayServer server = Flashback.getReplayServer();
		if (server == null || !server.isRunning()) {
			throw new JobFailure(FailureCode.REPLAY_LOAD_FAILED, "The replay closed unexpectedly.");
		}
		return server;
	}

	@Override
	public void prepare(JobRequest request) throws JobFailure {
		ReplayServer server = requireServer();
		int lastTick = server.getTotalReplayTicks();
		if (request.endTick() > lastTick) {
			throw new JobFailure(FailureCode.UNSUPPORTED_SETTING, "The replay ends at tick " + lastTick + ".");
		}
		editorState = loadEditorState(request.editorState());
		install(server, editorState);

		camera = request.initialCamera() != null ? request.initialCamera() : home;
		startTick = request.startTick();
		// An export skips its run-up and its starting camera when the replay already is at the first tick.
		waitTick = startTick > 0 ? startTick - 1 : 1;
		seek = null;
		framed = false;
		calmFrames = 0;

		if (minecraft.getCameraEntity() != minecraft.player) {
			// The last job may have left the viewer inside an entity.
			minecraft.player.connection.sendCommand("spectate");
		}
		moveViewer();
		server.replayPaused = true;
		server.goToReplayTick(waitTick);
	}

	private static EditorState loadEditorState(Path file) throws JobFailure {
		try {
			EditorState state = EditorState.load(file);
			if (state != null) {
				return state;
			}
		} catch (RuntimeException e) {
			throw new JobFailure(FailureCode.EDITOR_STATE_INVALID, "The editor state cannot be read.", e);
		}
		throw new JobFailure(FailureCode.EDITOR_STATE_INVALID, "The editor state cannot be read.");
	}

	/** Makes the job's state current, because rendering outside an export reads it from the manager. */
	private static void install(ReplayServer server, EditorState state) {
		ReentrantLock lock = EditorStateManagerAccessor.frameport$lock();
		lock.lock();
		try {
			EditorStateManagerAccessor.frameport$setCurrentUuid(server.getMetadata().replayIdentifier);
			EditorStateManagerAccessor.frameport$setCurrent(state);
		} finally {
			lock.unlock();
		}
	}

	private void moveViewer() {
		LocalPlayer player = minecraft.player;
		player.snapTo(camera.x(), camera.y(), camera.z(), camera.yaw(), camera.pitch());
		player.getInterpolation().cancel();
		player.setDeltaMovement(Vec3.ZERO);
	}

	@Override
	public boolean settled() throws JobFailure {
		ReplayServer server = requireServer();
		if (!replayOpen()) {
			throw new JobFailure(FailureCode.REPLAY_LOAD_FAILED, "The replay closed unexpectedly.");
		}
		if (seek == null) {
			if (server.jumpToTick < 0 && server.getReplayTick() == waitTick) {
				// The server runs this between ticks, so after the one that is still seeking.
				seek = server.submit(() -> {
				});
			}
			return false;
		}
		if (!seek.isDone()) {
			return false;
		}
		if (!framed) {
			framed = true;
			moveViewer();
			try {
				editorState.applyKeyframes(new MinecraftKeyframeHandler(minecraft), startTick);
			} catch (RuntimeException e) {
				throw new JobFailure(FailureCode.EDITOR_STATE_INVALID, "The camera track cannot be used.", e);
			}
			return false;
		}
		var chunk = minecraft.player.chunkPosition();
		boolean calm = minecraft.gui.overlay() == null
				&& minecraft.level.getChunkSource().hasChunk(chunk.x(), chunk.z())
				&& minecraft.levelRenderer.hasRenderedAllSections();
		calmFrames = calm ? calmFrames + 1 : 0;
		return calmFrames >= CALM_FRAMES;
	}

	@Override
	public void startExport(JobRequest request, ExportObserver observer) throws JobFailure {
		requireServer();
		// Settings the protocol does not name keep the value a new Flashback installation has.
		var defaults = new FlashbackConfigV1.SubcategoryInternalExport();
		ExportSettings settings = new ExportSettings(
				null,
				editorState.copy(),
				new Vec3(camera.x(), camera.y(), camera.z()),
				camera.yaw(),
				camera.pitch(),
				request.width(),
				request.height(),
				request.startTick(),
				request.endTick(),
				defaults.projection,
				defaults.orthographicZoom[0],
				request.fps(),
				defaults.resetRng,
				request.depth(),
				container(request),
				flashbackCodec(request.codec()),
				request.encoder(),
				request.bitrate(),
				request.transparent(),
				request.supersampling(),
				defaults.noGui,
				true,
				request.audio() ? AudioCodec.AAC : null,
				request.output(),
				null);
		ExportJob job = new ExportJob(settings);
		ActiveExport.prepare(job, observer, request);
		// Flashback picks this up at the start of the next frame, exactly as after a click on Export.
		Flashback.EXPORT_JOB = job;
	}

	@Override
	public void withdrawExport() {
		ExportJob job = ActiveExport.withdraw();
		if (job != null && Flashback.EXPORT_JOB == job) {
			Flashback.EXPORT_JOB = null;
		}
	}

	@Override
	public void quit() {
		minecraft.stop();
	}
}
