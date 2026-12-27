package dev.frameport.scene.api;

import net.minecraft.client.Camera;
import net.minecraft.client.renderer.state.level.LevelRenderState;

/**
 * The entities of one pass, after the game collected its own and before it draws them.
 *
 * @param state add to and remove from {@code state.entityRenderStates}. Particles and block entities are elsewhere
 *     and stay as they are
 * @param camera the camera that the game collected the entities for
 * @param shadow whether this pass draws shadows. Do the same as for the picture, or shadow and figure differ
 */
public record EntityPass(SceneTime time, Camera camera, LevelRenderState state, boolean shadow) {
}
