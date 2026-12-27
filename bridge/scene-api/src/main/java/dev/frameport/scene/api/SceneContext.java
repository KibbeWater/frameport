package dev.frameport.scene.api;

import com.google.gson.JsonObject;
import java.nio.file.Path;
import java.util.Map;
import net.minecraft.client.multiplayer.ClientLevel;

/** What one shot brings. Use it only until {@link Scene#close} returns. */
public interface SceneContext {
	/** The version of the provider's own data format that the shot was written for. */
	int providerApi();

	/** The shot's {@code options}. A copy, so changing it has no effect. */
	JsonObject options();

	/**
	 * Every file of the shot by the name it has in the manifest. The files belong to this shot alone. Their names on
	 * disk mean nothing.
	 */
	Map<String, Path> assets();

	/** The file with this name. Fails with a clear message if the shot has none. */
	Path asset(String name) throws SceneException;

	int startTick();

	int endTick();

	double fps();

	/** The time of the frame that is being rendered. Mixins of the provider can use it too. */
	SceneTime time();

	ClientLevel level();

	SceneBlocks blocks();

	SceneTextures textures();

	/**
	 * Where to write a file that is delivered next to the video, for example a picture or data for the edit. Write it
	 * before {@link Scene#close} returns. Files of a failed shot are not delivered.
	 *
	 * @param name 1 to 64 lower-case letters, digits, dots, dashes and underscores, starting with a letter or digit
	 */
	Path output(String name) throws SceneException;

	/** Adds a sentence to the render report. The shot goes on. Leave out paths. */
	void warn(String message);
}
