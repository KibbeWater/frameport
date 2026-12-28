package dev.frameport.bridge.core;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.google.gson.JsonObject;
import java.io.IOException;
import java.net.ServerSocket;
import java.nio.file.Files;
import java.nio.file.NoSuchFileException;
import java.nio.file.Path;
import java.util.List;
import java.util.function.BooleanSupplier;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.Timeout;
import org.junit.jupiter.api.io.TempDir;

/** Runs the whole protocol core over a real socket. The test thread is the client thread. */
@Timeout(30)
class BridgeTest {
	private static final String START = """
			{"type":"start","job_id":"%s","attempt":%d,"replay_path":"%s","replay_digest":"%s",
			"editor_state_path":"%s","output_path":"%s","start_tick":40,"end_tick":120,"width":1080,"height":1920,
			"fps":60.0,"bitrate":32000000,"codec":"h264","encoder":"libx264","audio":true,"supersampling":false,
			"initial_camera":null,"warmup_frames":60}""";

	@TempDir
	Path dir;

	private FakeHost host;
	private final FakeBackend backend = new FakeBackend();
	private Bridge bridge;
	private long now;

	@BeforeEach
	void open() throws IOException {
		host = new FakeHost();
		bridge = new Bridge(host.file(), backend, () -> now, 200, 5);
		Files.writeString(dir.resolve("replay.zip"), "replay");
	}

	@AfterEach
	void close() throws IOException {
		host.close();
	}

	private Path output() {
		return dir.resolve("output.mp4");
	}

	private String start(String job, int attempt, String digest) {
		return START.replace("\n", "").formatted(job, attempt, json(dir.resolve("replay.zip")), digest,
				json(dir.resolve("editor.json")), json(output()));
	}

	private static String json(Path path) {
		return path.toString().replace("\\", "\\\\");
	}

	private void connect() throws IOException {
		bridge.onFrame();
		host.welcome();
		host.sync();
	}

	private void frame() throws IOException {
		bridge.onFrame();
		backend.runExport();
	}

	private void frames(int count) throws IOException {
		for (int i = 0; i < count; i++) {
			frame();
		}
	}

	/** Runs frames until something that another thread does has happened. */
	private void framesUntil(BooleanSupplier condition) throws Exception {
		while (!condition.getAsBoolean()) {
			frame();
			Thread.sleep(1);
		}
	}

	private void accept(String job, int attempt, String digest) throws IOException {
		host.send(start(job, attempt, digest));
		assertEquals(job, host.receive("accepted").get("job_id").getAsString());
	}

	private JsonObject expectFailure(String code) throws IOException {
		JsonObject failed = host.receive("failed");
		assertEquals(code, failed.get("code").getAsString());
		assertFalse(failed.get("message").getAsString().contains(dir.toString()));
		return failed;
	}

	@Test
	void helloDescribesTheClientOnceItIsReady() throws Exception {
		backend.ready = false;
		bridge.onFrame();
		backend.ready = true;
		bridge.onFrame();
		JsonObject hello = host.accept();
		assertEquals("hello", hello.get("type").getAsString());
		assertEquals(3, hello.get("bridge_version").getAsInt());
		assertEquals(FakeHost.TOKEN, hello.get("token").getAsString());
		assertEquals(16384, hello.get("max_texture_size").getAsInt());
		JsonObject versions = hello.getAsJsonObject("versions");
		assertEquals("0.50.0", versions.get("flashback").getAsString());
		assertTrue(versions.get("sodium").isJsonNull());
		JsonObject nvenc = hello.getAsJsonArray("encoders").get(1).getAsJsonObject();
		assertEquals("h264", nvenc.get("codec").getAsString());
		assertTrue(nvenc.get("hardware").getAsBoolean());
	}

	@Test
	void exportsOneJob() throws Exception {
		connect();
		accept("job_1", 1, "b3:a");
		frames(4);
		List<JsonObject> seen = host.drain();
		List<String> phases = seen.stream().filter(m -> m.has("phase")).map(m -> m.get("phase").getAsString()).toList();
		assertEquals(List.of("loading", "warmup", "rendering", "finishing"), phases);
		JsonObject finishing = seen.get(3);
		assertEquals(8, finishing.get("frames_done").getAsInt());
		assertEquals(8, finishing.get("frames_total").getAsInt());
		JsonObject completed = seen.getLast();
		assertEquals("completed", completed.get("type").getAsString());
		assertEquals("libx264", completed.get("encoder").getAsString());
		assertEquals(5, completed.get("output_bytes").getAsInt());
		assertEquals(8, completed.get("frames").getAsInt());
		assertTrue(completed.getAsJsonArray("substitutions").isEmpty());
		assertTrue(Files.exists(output()));
	}

	private static final String SCENE = """
			"warmup_frames":60,"shaders":true,"scene":{"provider":"com.example.staging","provider_api":2,
			"options":{"crowd":true},"assets":{"cast":"%s"}}}""";

	private String staged(String job, int attempt) {
		return start(job, attempt, "b3:a").replace("\"warmup_frames\":60}",
				SCENE.replace("\n", "").formatted(json(dir.resolve("cast.tsv"))));
	}

	@Test
	void helloListsSceneProviders() throws Exception {
		bridge.onFrame();
		JsonObject provider = host.accept().getAsJsonArray("scene_providers").get(0).getAsJsonObject();
		assertEquals("com.example.staging", provider.get("provider").getAsString());
		assertEquals(2, provider.getAsJsonArray("api").size());
		assertEquals("staging", provider.get("mod").getAsString());
	}

	@Test
	void sceneReachesTheBackendAndTheReport() throws Exception {
		connect();
		host.send(staged("job_1", 1));
		host.receive("accepted");
		frames(4);
		JsonObject completed = host.receive("completed");
		SceneRequest scene = backend.last.scene();
		assertEquals(2, scene.providerApi());
		assertTrue(scene.options().get("crowd").getAsBoolean());
		assertEquals(dir.resolve("cast.tsv"), scene.assets().get("cast"));
		JsonObject report = completed.getAsJsonObject("scene");
		assertEquals("1.2.0", report.get("mod_version").getAsString());
		assertEquals(1, report.get("assets").getAsInt());
		assertEquals(3, report.get("blocks").getAsInt());
		assertEquals("One row was empty.", report.getAsJsonArray("warnings").get(0).getAsString());
		JsonObject applied = completed.getAsJsonObject("applied");
		assertEquals("Example Shaders", applied.get("shader_pack").getAsString());
		assertEquals(60, applied.get("warmup_frames").getAsInt());
	}

	@Test
	void sceneThatNeverStartedIsAFailure() throws Exception {
		connect();
		backend.stagesScene = false;
		host.send(staged("job_1", 1));
		host.receive("accepted");
		frames(4);
		expectFailure("SCENE_FAILED");
		assertFalse(Files.exists(output()));
	}

	@Test
	void changedWorldIsOpenedAgain() throws Exception {
		connect();
		backend.worldChanged = true;
		host.send(staged("job_1", 1));
		host.receive("accepted");
		frames(4);
		host.receive("completed");
		Files.delete(output());
		accept("job_2", 1, "b3:a");
		frames(4);
		assertFalse(host.receive("completed").has("scene"));
		assertEquals(2, backend.calls.stream().filter("open"::equals).count());
	}

	@Test
	void outputFormatsAreRead() throws Exception {
		connect();
		String plain = start("job_1", 1, "b3:a");
		host.send(plain.replace("output.mp4", "output.avi"));
		expectFailure("INVALID_REQUEST");
		host.send(plain.replace("\"warmup_frames\"", "\"camera_track\":true,\"warmup_frames\""));
		assertTrue(expectFailure("INVALID_REQUEST").get("message").getAsString().contains("files_path"));
		host.send(plain.replace("output.mp4", "output.mov").replace("\"h264\"", "\"prores\"")
				.replace("\"warmup_frames\"", "\"transparent\":true,\"warmup_frames\""));
		host.receive("accepted");
		frames(4);
		assertTrue(backend.last.quickTime());
		assertTrue(backend.last.transparent());
		assertFalse(backend.last.depth());
		assertEquals(Codec.PRORES, backend.last.codec());
	}

	private String held(String job, int attempt) {
		return start(job, attempt, "b3:a").replace("\"warmup_frames\"", "\"hold\":true,\"warmup_frames\"");
	}

	@Test
	void aHeldJobWaitsBeforeItsFirstFrame() throws Exception {
		connect();
		int[] looks = {0};
		backend.whileHeld = () -> {
			now += 1000;
			assertFalse(Files.exists(output()));
			try {
				if (++looks[0] == 1) {
					assertEquals("job_1", host.receive("held").get("job_id").getAsString());
					// Meant for another attempt, so it changes nothing.
					host.proceed("job_1", 2);
				} else if (looks[0] == 3) {
					host.proceed("job_1", 1);
				}
				host.sync();
			} catch (IOException e) {
				throw new AssertionError(e);
			}
		};
		host.send(held("job_1", 1));
		host.receive("accepted");
		frames(4);
		JsonObject timings = host.receive("completed").getAsJsonObject("timings");
		assertEquals(3, looks[0]);
		assertEquals(3000, timings.get("held_ms").getAsInt());
		assertEquals(0, timings.get("load_ms").getAsInt());
	}

	@Test
	void aHeldJobCanBeCancelled() throws Exception {
		connect();
		backend.whileHeld = () -> {
			try {
				host.receive("held");
				host.cancel("job_1", 1);
				host.sync();
			} catch (IOException e) {
				throw new AssertionError(e);
			}
		};
		host.send(held("job_1", 1));
		host.receive("accepted");
		frames(4);
		host.receive("cancelled");
		assertFalse(Files.exists(output()));
	}

	@Test
	void anIdleGameRestsUntilAJobArrives() throws Exception {
		bridge = new Bridge(host.file(), backend, () -> now, 200, 20_000);
		connect();
		Thread game = Thread.ofPlatform().start(bridge::onFrame);
		while (game.getState() != Thread.State.TIMED_WAITING) {
			Thread.sleep(1);
		}
		host.send(start("job_1", 1, "b3:a"));
		host.receive("accepted");
		game.join(5000);
		assertFalse(game.isAlive());
	}

	@Test
	void sameReplayStaysOpenForTheNextJob() throws Exception {
		connect();
		for (String digest : List.of("b3:a", "b3:a", "b3:b")) {
			accept("job_" + digest, 1, digest);
			frames(4);
			host.receive("completed");
			Files.delete(output());
		}
		assertEquals(List.of("validate", "open", "prepare", "export", "validate", "prepare", "export", "validate",
				"open", "prepare", "export"), backend.calls);
	}

	@Test
	void failedExportReopensTheReplay() throws Exception {
		connect();
		backend.ending = (observer, rendered) -> observer.onError(new IllegalStateException(output().toString()));
		accept("job_1", 1, "b3:a");
		frames(4);
		expectFailure("EXPORT_FAILED");
		assertFalse(Files.exists(output()));
		backend.ending = (observer, rendered) -> observer.onEnded(rendered);
		accept("job_1", 2, "b3:a");
		frames(4);
		host.receive("completed");
		assertEquals(2, backend.calls.stream().filter("open"::equals).count());
	}

	@Test
	void missingFramesAreAFailure() throws Exception {
		connect();
		backend.ending = (observer, rendered) -> observer.onEnded(rendered - 1);
		accept("job_1", 1, "b3:a");
		frames(4);
		expectFailure("EXPORT_FAILED");
		assertFalse(Files.exists(output()));
	}

	@Test
	void anotherEncoderIsAFailure() throws Exception {
		connect();
		backend.encoder = new ExportObserver.EncoderStart("h264_nvenc", 1080, 1920, 32_000_000);
		accept("job_1", 1, "b3:a");
		frames(4);
		expectFailure("UNSUPPORTED_ENCODER");
	}

	@Test
	void cappedBitrateIsListed() throws Exception {
		connect();
		backend.encoder = new ExportObserver.EncoderStart("libx264", 1080, 1920, 1000);
		accept("job_1", 1, "b3:a");
		frames(4);
		assertEquals(1, host.receive("completed").getAsJsonArray("substitutions").size());
	}

	@Test
	void exportWithoutAResultIsAFailure() throws Exception {
		connect();
		backend.ending = (observer, rendered) -> {
		};
		accept("job_1", 1, "b3:a");
		frames(4);
		expectFailure("EXPORT_FAILED");
	}

	/** The host gives up a game after a failure with this code, but not after a cancellation. */
	@Test
	void aSceneThatCannotBeUndoneIsReportedAfterACancelToo() throws Exception {
		connect();
		accept("job_1", 1, "b3:a");
		backend.onHalfway = () -> {
			try {
				host.cancel("job_1", 1);
				host.sync();
			} catch (IOException e) {
				throw new AssertionError(e);
			}
		};
		backend.ending = (observer, rendered) ->
				observer.onError(new JobFailure(FailureCode.SCENE_FAILED, "It could not clean up."));
		frames(4);
		expectFailure("SCENE_FAILED");
	}

	@Test
	void cancelsWhileRendering() throws Exception {
		connect();
		accept("job_1", 1, "b3:a");
		backend.onHalfway = () -> {
			try {
				// The client thread is inside the export here, so only the network thread can hear this.
				host.cancel("job_1", 1);
				host.sync();
			} catch (IOException e) {
				throw new AssertionError(e);
			}
		};
		frames(4);
		assertEquals(1, host.receive("cancelled").get("attempt").getAsInt());
		assertFalse(Files.exists(output()));
		assertTrue(host.drain().isEmpty());
	}

	@Test
	void cancelsWhileLoadingAndIgnoresStaleCancels() throws Exception {
		connect();
		backend.replayReady = false;
		accept("job_1", 2, "b3:a");
		frames(3);
		host.cancel("job_1", 1);
		host.cancel("job_0", 2);
		host.sync();
		frame();
		assertTrue(host.drain().stream().noneMatch(m -> m.get("type").getAsString().equals("cancelled")));
		host.cancel("job_1", 2);
		host.sync();
		frame();
		host.receive("cancelled");
		host.cancel("job_1", 2);
		assertTrue(host.drain().isEmpty());
	}

	@Test
	void secondJobIsBusyAndRepeatedStartIsIgnored() throws Exception {
		connect();
		accept("job_1", 1, "b3:a");
		host.send(start("job_1", 1, "b3:a"));
		host.send(start("job_2", 1, "b3:a"));
		assertEquals("job_2", expectFailure("BUSY").get("job_id").getAsString());
		frames(4);
		assertEquals("job_1", host.receive("completed").get("job_id").getAsString());
	}

	@Test
	void badRequestsAreRefused() throws Exception {
		connect();
		host.send(start("job_1", 1, "b3:a").replace("\"end_tick\":120", "\"end_tick\":40"));
		expectFailure("INVALID_REQUEST");
		host.send(start("job_1", 1, "b3:a").replace("\"fps\":60.0,", ""));
		assertTrue(expectFailure("INVALID_REQUEST").get("message").getAsString().contains("fps"));
		host.send(start("job_1", 1, "b3:a").replace("1080", "1081"));
		expectFailure("INVALID_REQUEST");
		host.send(start("job_1", 1, "b3:a").replace("\"codec\":\"h264\"", "\"codec\":\"vp9\""));
		expectFailure("UNSUPPORTED_SETTING");
		assertTrue(backend.calls.isEmpty());
	}

	@Test
	void existingOutputIsNeverTouched() throws Exception {
		connect();
		Files.writeString(output(), "mine");
		accept("job_1", 1, "b3:a");
		frame();
		expectFailure("INVALID_REQUEST");
		assertEquals("mine", Files.readString(output()));
	}

	@Test
	void backendRefusalsKeepTheirCode() throws Exception {
		connect();
		backend.prepareError = new JobFailure(FailureCode.EDITOR_STATE_INVALID, "The editor state is broken.");
		accept("job_1", 1, "b3:a");
		frames(3);
		expectFailure("EDITOR_STATE_INVALID");
		backend.prepareError = null;
		backend.validateError = new JobFailure(FailureCode.UNSUPPORTED_ENCODER, "No such encoder.");
		accept("job_1", 2, "b3:a");
		frame();
		expectFailure("UNSUPPORTED_ENCODER");
	}

	@Test
	void replayThatNeverOpensTimesOut() throws Exception {
		connect();
		backend.replayReady = false;
		accept("job_1", 1, "b3:a");
		frames(2);
		now += JobRunner.HEARTBEAT_MS;
		frame();
		assertEquals(2, host.drain().stream().filter(m -> m.has("phase")).count());
		now += JobRunner.OPEN_TIMEOUT_MS + 1;
		frame();
		expectFailure("REPLAY_LOAD_FAILED");
	}

	@Test
	void slowWorldExportsWithAWarning() throws Exception {
		connect();
		backend.settled = false;
		accept("job_1", 1, "b3:a");
		frames(3);
		now += JobRunner.SETTLE_TIMEOUT_MS + 1;
		frames(2);
		List<JsonObject> seen = host.drain();
		assertTrue(seen.stream().anyMatch(m -> m.get("type").getAsString().equals("log")));
		assertEquals("completed", seen.getLast().get("type").getAsString());
	}

	@Test
	void exportThatNeverStartsTimesOut() throws Exception {
		connect();
		backend.startsExport = false;
		accept("job_1", 1, "b3:a");
		frames(4);
		now += JobRunner.EXPORT_START_TIMEOUT_MS + 1;
		frame();
		expectFailure("EXPORT_FAILED");
		backend.startsExport = true;
		frame();
		assertFalse(Files.exists(output()));
	}

	@Test
	void framesInsideOpenOnlyReportProgress() throws Exception {
		connect();
		backend.duringOpen = () -> {
			now += JobRunner.HEARTBEAT_MS;
			bridge.onFrame();
		};
		accept("job_1", 1, "b3:a");
		frame();
		assertEquals(2, host.drain().size());
		assertEquals(List.of("validate", "open"), backend.calls);
	}

	@Test
	void rejectClosesTheGame() throws Exception {
		bridge.onFrame();
		host.accept();
		host.send("{\"type\":\"reject\",\"code\":\"VERSION_MISMATCH\",\"message\":\"no\"}");
		assertNull(host.receive());
		framesUntil(() -> backend.quit);
	}

	@Test
	void shutdownEndsTheJobFirst() throws Exception {
		connect();
		backend.replayReady = false;
		accept("job_1", 1, "b3:a");
		frames(2);
		host.send("{\"type\":\"shutdown\"}");
		host.sync();
		frame();
		host.receive("cancelled");
		assertFalse(backend.quit);
		frame();
		assertTrue(backend.quit);
		host.send(start("job_2", 1, "b3:a"));
		expectFailure("BUSY");
	}

	@Test
	void lostConnectionStopsTheExportAndCloses() throws Exception {
		connect();
		accept("job_1", 1, "b3:a");
		backend.frames = Integer.MAX_VALUE;
		host.hangUp();
		framesUntil(() -> backend.quit);
		assertFalse(Files.exists(output()));
	}

	@Test
	void malformedInputClosesTheGame() throws Exception {
		connect();
		host.send("not json");
		framesUntil(() -> backend.quit);
	}

	@Test
	void overlongLineClosesTheGame() throws Exception {
		connect();
		host.send("{\"type\":\"" + "x".repeat(Connection.MAX_LINE) + "\"}");
		framesUntil(() -> backend.quit);
	}

	@Test
	void unknownMessagesAreIgnored() throws Exception {
		connect();
		host.send("{\"type\":\"future\",\"value\":1}");
		host.sync();
		frame();
		assertFalse(backend.quit);
	}

	@Test
	void givesUpWhenNobodyListens() throws Exception {
		int port;
		try (ServerSocket unused = new ServerSocket(0)) {
			port = unused.getLocalPort();
		}
		bridge = new Bridge(new ConnectionFile(port, "t"), backend, () -> now, 50, 5);
		framesUntil(() -> backend.quit);
	}

	@Test
	void connectionFileIsTakenOnce() throws Exception {
		Path file = dir.resolve("bridge.json");
		Files.writeString(file, "{\"bridge_version\":3,\"host\":\"127.0.0.1\",\"port\":51234,\"token\":\"secret\"}");
		ConnectionFile taken = ConnectionFile.take(file);
		assertEquals(51234, taken.port());
		assertEquals("secret", taken.token());
		assertFalse(taken.toString().contains("secret"));
		assertFalse(Files.exists(file));
		assertThrows(NoSuchFileException.class, () -> ConnectionFile.take(file));
	}

	@Test
	void connectionFileMustPointHere() throws Exception {
		Path file = dir.resolve("bridge.json");
		Files.writeString(file, "{\"host\":\"192.0.2.1\",\"port\":1,\"token\":\"secret\"}");
		IOException error = assertThrows(IOException.class, () -> ConnectionFile.take(file));
		assertFalse(error.getMessage().contains("secret"));
		assertFalse(Files.exists(file));
	}

	@Test
	void exportErrorsGetTheRightCode() {
		assertEquals(FailureCode.OUT_OF_DISK, JobFailure.fromExport(new RuntimeException(
				new IOException("av_interleaved_write_frame() error -28 while writing"))).code());
		assertEquals(FailureCode.EXPORT_FAILED,
				JobFailure.fromExport(new RuntimeException("error -285")).code());
		assertEquals(FailureCode.ENCODER_FAILED,
				JobFailure.fromExport(new RuntimeException(new FakeFFmpegException())).code());
	}

	private static final class FakeFFmpegException extends Exception {
		private static final long serialVersionUID = 1L;
	}
}
