package dev.frameport.bridge.mod.mixin;

import dev.frameport.bridge.core.JobFailure;
import dev.frameport.bridge.mod.ActiveExport;
import net.minecraft.client.Camera;
import net.minecraft.client.DeltaTracker;
import net.minecraft.client.renderer.culling.Frustum;
import net.minecraft.client.renderer.extract.LevelExtractor;
import net.minecraft.client.renderer.state.level.LevelRenderState;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

/** Hands the entities of the picture to the scene. */
@Mixin(LevelExtractor.class)
abstract class LevelExtractorMixin {
	/** Late, so that the scene also sees what other mods did. */
	@Inject(method = "extractVisibleEntities", at = @At("TAIL"), order = 1500)
	private void frameport$entities(Camera camera, Frustum frustum, DeltaTracker timer, LevelRenderState state,
			CallbackInfo ci) throws JobFailure {
		ActiveExport export = ActiveExport.running();
		if (export != null) {
			export.entitiesExtracted(camera, state, false);
		}
	}
}
