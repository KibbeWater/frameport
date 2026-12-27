package dev.frameport.bridge.mod.mixin;

import dev.frameport.bridge.core.JobFailure;
import dev.frameport.bridge.mod.ActiveExport;
import net.minecraft.client.Camera;
import net.minecraft.client.DeltaTracker;
import net.minecraft.client.renderer.culling.Frustum;
import net.minecraft.client.renderer.state.level.LevelRenderState;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Pseudo;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

/** Hands the entities of the shadows to the scene. Iris collects them on its own. */
@Pseudo
@Mixin(targets = "net.irisshaders.iris.shadows.ShadowRenderer", remap = false)
abstract class IrisShadowRendererMixin {
	@Inject(method = "extractVisibleEntities", at = @At("TAIL"), order = 1500)
	private void frameport$entities(Camera camera, Frustum frustum, DeltaTracker timer, LevelRenderState state,
			CallbackInfo ci) throws JobFailure {
		ActiveExport export = ActiveExport.running();
		if (export != null) {
			export.entitiesExtracted(camera, state, true);
		}
	}
}
