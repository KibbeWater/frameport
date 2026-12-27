package dev.frameport.bridge.mod;

import dev.frameport.bridge.core.Bridge;
import dev.frameport.bridge.core.ConnectionFile;
import java.io.IOException;
import java.nio.file.Path;
import net.fabricmc.api.ClientModInitializer;
import net.minecraft.client.Minecraft;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

/** Starts the bridge when Frameport launched this game, and does nothing otherwise. */
public final class BridgeClient implements ClientModInitializer {
	public static final String CONNECTION_PROPERTY = "frameport.bridge";
	static final Logger LOGGER = LoggerFactory.getLogger("frameport-bridge");

	private static Runnable onFrame = () -> {
	};

	@Override
	public void onInitializeClient() {
		String property = System.getProperty(CONNECTION_PROPERTY);
		if (property == null) {
			return;
		}
		try {
			onFrame = new Bridge(ConnectionFile.take(Path.of(property)), new FlashbackBackend())::onFrame;
			LOGGER.info("The bridge is active.");
		} catch (IOException e) {
			// Nobody can use this game, and Frameport notices the exit.
			LOGGER.error("The connection file cannot be used. Closing the game.", e);
			onFrame = () -> Minecraft.getInstance().stop();
		}
	}

	/** Called at the start of every client frame. */
	public static void frame() {
		// An export runs inside one frame. The bridge hears about it through its observer.
		if (!ActiveExport.isRunning()) {
			onFrame.run();
		}
	}
}
