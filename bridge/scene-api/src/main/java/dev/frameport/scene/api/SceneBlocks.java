package dev.frameport.scene.api;

import net.minecraft.core.BlockPos;
import net.minecraft.world.level.block.state.BlockState;

/**
 * Blocks that the shot changes in the client's copy of the world. They are set again when the replay changes them or
 * loads their chunk, and put back after the shot. The replay file never changes.
 */
public interface SceneBlocks {
	/** Takes effect before the next frame. The last call for a position counts. */
	void set(BlockPos position, BlockState state);

	/** Gives the position back to the replay. */
	void reset(BlockPos position);

	int size();
}
