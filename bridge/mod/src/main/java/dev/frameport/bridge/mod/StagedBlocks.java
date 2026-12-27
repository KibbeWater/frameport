package dev.frameport.bridge.mod;

import dev.frameport.scene.api.SceneBlocks;
import java.util.LinkedHashMap;
import java.util.Map;
import net.minecraft.client.Minecraft;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.core.BlockPos;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.state.BlockState;

/** Keeps blocks in the client's world and remembers what the replay has in their place. */
final class StagedBlocks implements SceneBlocks {
	/** Redraw it, but let nothing around it react. */
	private static final int FLAGS = Block.UPDATE_CLIENTS | Block.UPDATE_KNOWN_SHAPE;

	private static final class Change {
		private BlockState wanted;
		/** What the replay last had here. Null until its chunk is there. */
		private BlockState original;
		/** What was set here last. */
		private BlockState last;

		/** Whether the block is the scene's own and not a new one from the replay. */
		private boolean placed(BlockState found) {
			return found == last;
		}
	}

	private final Map<BlockPos, Change> changes = new LinkedHashMap<>();
	private ClientLevel level;
	/**
	 * Whether the world may differ from the replay afterwards. Putting blocks back is not enough: the text of a sign is
	 * lost, and nobody sees it when the replay itself sets a block to the state that the scene already put there.
	 */
	private boolean touched;

	@Override
	public void set(BlockPos position, BlockState state) {
		changes.computeIfAbsent(position.immutable(), p -> new Change()).wanted = state;
	}

	@Override
	public void reset(BlockPos position) {
		Change change = changes.remove(position);
		if (change != null) {
			putBack(position, change);
		}
	}

	@Override
	public int size() {
		return changes.size();
	}

	/** Sets what is missing. Seeking or loading a chunk brings the replay's own blocks back. */
	void apply() {
		ClientLevel current = Minecraft.getInstance().level;
		if (current != level) {
			// Another world. What was remembered of the old one is of no use.
			level = current;
			changes.values().forEach(change -> change.original = null);
		}
		if (level == null) {
			return;
		}
		changes.forEach((position, change) -> {
			if (!level.isLoaded(position)) {
				return;
			}
			BlockState found = level.getBlockState(position);
			if (found != change.wanted) {
				// Everything but our own last value came from the replay.
				if (change.original == null || !change.placed(found)) {
					change.original = found;
				}
				touched = true;
				level.setBlock(position, change.wanted, FLAGS, 0);
				change.last = change.wanted;
			} else if (change.original == null) {
				change.original = found;
				change.last = found;
			}
		});
	}

	private void putBack(BlockPos position, Change change) {
		if (level != null && level == Minecraft.getInstance().level && change.original != null
				&& level.isLoaded(position) && change.placed(level.getBlockState(position))) {
			level.setBlock(position, change.original, FLAGS, 0);
		}
	}

	/** Returns false if the world may still differ from the replay. */
	boolean restore() {
		boolean clean = !touched;
		try {
			changes.forEach(this::putBack);
		} catch (RuntimeException e) {
			BridgeClient.LOGGER.warn("Blocks of a scene could not be put back.", e);
			clean = false;
		}
		changes.clear();
		return clean;
	}
}
