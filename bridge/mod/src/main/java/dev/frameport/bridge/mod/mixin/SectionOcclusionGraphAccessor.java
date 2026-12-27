package dev.frameport.bridge.mod.mixin;

import java.util.concurrent.Future;
import java.util.concurrent.atomic.AtomicBoolean;
import net.minecraft.client.renderer.SectionOcclusionGraph;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.gen.Accessor;

@Mixin(SectionOcclusionGraph.class)
public interface SectionOcclusionGraphAccessor {
	@Accessor("needsFullUpdate")
	boolean frameport$needsFullUpdate();

	@Accessor("fullUpdateTask")
	Future<?> frameport$fullUpdateTask();

	@Accessor("needsFrustumUpdate")
	AtomicBoolean frameport$needsFrustumUpdate();
}
