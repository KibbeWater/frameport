package dev.frameport.gametest;

import com.moulberry.flashback.Flashback;
import java.io.IOException;
import java.io.UncheckedIOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.util.Optional;
import net.fabricmc.fabric.api.client.gametest.v1.FabricClientGameTest;
import net.fabricmc.fabric.api.client.gametest.v1.context.ClientGameTestContext;

/** Records a player and a pig that stand on a white floor, and saves the replay as {@code replay.zip}. */
@SuppressWarnings("UnstableApiUsage")
public final class RecordReplay implements FabricClientGameTest {
	private static final int LENGTH = 160;

	@Override
	public void runTest(ClientGameTestContext context) {
		try (var world = context.worldBuilder().create()) {
			var server = world.getServer();
			server.runCommand("gamemode creative @a");
			server.runCommand("fill -24 -61 -24 24 -61 24 white_concrete");
			server.runCommand("tp @a -3.5 -60 -2 0 0");
			server.runCommand("summon pig -6.5 -60 -2 {NoAI:1b,Silent:1b}");
			context.waitTicks(40);
			world.getConnection().waitForChunksRender();
			context.takeScreenshot("before-recording");
			context.runOnClient(client -> {
				Flashback.getConfig().recordingControls.quicksave = true;
				Flashback.startRecordingReplay();
			});
			context.waitTicks(LENGTH);
			context.runOnClient(client -> Flashback.finishRecordingReplay());
			context.waitFor(client -> newest().isPresent());
			context.waitTicks(20);
			Files.copy(newest().orElseThrow(), Path.of("replay.zip"), StandardCopyOption.REPLACE_EXISTING);
		} catch (IOException e) {
			throw new UncheckedIOException(e);
		}
	}

	private static Optional<Path> newest() {
		Path folder = Flashback.getReplayFolder();
		if (!Files.isDirectory(folder)) {
			return Optional.empty();
		}
		try (var files = Files.list(folder)) {
			return files.filter(file -> file.toString().endsWith(".zip")).findFirst();
		} catch (IOException e) {
			throw new UncheckedIOException(e);
		}
	}
}
