package dev.frameport.bridge.mod;

import com.mojang.blaze3d.platform.NativeImage;
import dev.frameport.scene.api.SceneException;
import dev.frameport.scene.api.SceneTextures;
import java.io.IOException;
import java.io.InputStream;
import java.nio.file.Files;
import java.util.LinkedHashMap;
import java.util.Map;
import net.minecraft.client.Minecraft;
import net.minecraft.client.renderer.texture.DynamicTexture;
import net.minecraft.resources.Identifier;

/** Pictures that live as long as the scene. */
final class StagedTextures implements SceneTextures {
	/** Never repeats, so nothing in the game can still know a name from an earlier shot. */
	private static int count;

	private final SceneStage stage;
	private final Map<String, Identifier> loaded = new LinkedHashMap<>();

	StagedTextures(SceneStage stage) {
		this.stage = stage;
	}

	@Override
	public Identifier load(String asset) throws SceneException {
		Identifier known = loaded.get(asset);
		if (known != null) {
			return known;
		}
		NativeImage image;
		try (InputStream file = Files.newInputStream(stage.asset(asset))) {
			image = NativeImage.read(file);
		} catch (IOException e) {
			throw new SceneException("The asset '" + asset + "' is not a PNG that can be read.", e);
		}
		Identifier id = Identifier.fromNamespaceAndPath("frameport-scene", "asset/" + count++);
		Minecraft.getInstance().getTextureManager().register(id, new DynamicTexture(id::toString, image));
		loaded.put(asset, id);
		return id;
	}

	int size() {
		return loaded.size();
	}

	void release() {
		loaded.values().forEach(Minecraft.getInstance().getTextureManager()::release);
		loaded.clear();
	}
}
