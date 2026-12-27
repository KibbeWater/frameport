package dev.frameport.scene.api;

import net.minecraft.resources.Identifier;

/** Pictures of the shot, ready for the game to draw. They are released after the shot. */
public interface SceneTextures {
	/** Loads the PNG with this name in the manifest. The same name gives the same texture. */
	Identifier load(String asset) throws SceneException;
}
