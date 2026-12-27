package dev.frameport.bridge.mod;

import dev.frameport.bridge.mod.mixin.LevelRendererAccessor;
import dev.frameport.bridge.mod.mixin.SectionOcclusionGraphAccessor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.locks.LockSupport;
import net.fabricmc.loader.api.FabricLoader;
import net.minecraft.client.Minecraft;

/**
 * Holds a frame back until the terrain in view is complete. The game finds and builds terrain in the background and
 * draws what it has, and Flashback only waits for it together with Sodium. Client thread only.
 */
public final class Terrain {
	private static final long PATIENCE = TimeUnit.SECONDS.toNanos(20);
	/** After one frame that never became complete, so that a whole video does not wait like that. */
	private static final long SHORT_PATIENCE = TimeUnit.MILLISECONDS.toNanos(100);
	private static final long PAUSE = TimeUnit.MILLISECONDS.toNanos(1);
	/** Sodium replaces this part of the game. */
	private static final boolean REPLACED = FabricLoader.getInstance().isModLoaded("sodium");

	/** Builders in use mean work that has left the queue. The size of the pool is only known from its fullest state. */
	private static int builders;

	private long patience = PATIENCE;

	/** Call it after a frame was drawn. {@code redraw} draws the same frame again. */
	public void complete(Runnable redraw) {
		if (REPLACED) {
			return;
		}
		long started = System.nanoTime();
		while (isUnfinished()) {
			while (isBuilding() && System.nanoTime() - started < patience) {
				LockSupport.parkNanos("waiting for terrain", PAUSE);
			}
			if (System.nanoTime() - started >= patience) {
				if (patience == PATIENCE) {
					BridgeClient.LOGGER.warn("The terrain did not become complete. Parts of it may be missing.");
				}
				patience = SHORT_PATIENCE;
				return;
			}
			redraw.run();
		}
	}

	/** Whether the last frame started work that it could not show yet. */
	private static boolean isUnfinished() {
		var renderer = Minecraft.getInstance().levelRenderer;
		var graph = (SectionOcclusionGraphAccessor) renderer.sectionOcclusionGraph();
		return isBuilding()
				|| graph.frameport$needsFullUpdate()
				|| graph.frameport$needsFrustumUpdate().get()
				|| !((LevelRendererAccessor) renderer).frameport$state().sectionUpdateRenderStates.isEmpty();
	}

	private static boolean isBuilding() {
		var renderer = Minecraft.getInstance().levelRenderer;
		var search = ((SectionOcclusionGraphAccessor) renderer.sectionOcclusionGraph()).frameport$fullUpdateTask();
		if (search != null && !search.isDone()) {
			return true;
		}
		var dispatcher = renderer.sectionRenderDispatcher();
		if (dispatcher == null) {
			return false;
		}
		int free = dispatcher.getFreeBufferCount();
		builders = Math.max(builders, free);
		return !dispatcher.isQueueEmpty() || free < builders;
	}
}
