package dev.frameport.bridge.mod.mixin;

import com.mojang.renderpearl.api.buffers.GpuBuffer;
import com.moulberry.flashback.exporting.TransformDepthUniform;
import dev.frameport.bridge.mod.ActiveExport;
import org.joml.Matrix4fc;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

@Mixin(value = TransformDepthUniform.class, remap = false)
abstract class TransformDepthUniformMixin {
	@Shadow
	private float lastNear;
	@Shadow
	private float lastFar;

	@Inject(method = "getOrUpdate", at = @At("RETURN"))
	private void frameport$planes(Matrix4fc projection, CallbackInfoReturnable<GpuBuffer> cir) {
		ActiveExport export = ActiveExport.running();
		if (export != null && export.depth() != null) {
			export.depth().planes(lastNear, lastFar);
		}
	}
}
