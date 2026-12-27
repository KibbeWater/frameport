package dev.frameport.bridge.mod.mixin;

import com.llamalad7.mixinextras.injector.ModifyReturnValue;
import com.moulberry.flashback.exporting.ImageFrame;
import com.moulberry.flashback.exporting.SaveableFramebuffer;
import dev.frameport.bridge.mod.ActiveExport;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;

@Mixin(value = SaveableFramebuffer.class, remap = false)
abstract class SaveableFramebufferMixin {
	@ModifyReturnValue(method = "finishDownload", at = @At("RETURN"))
	private ImageFrame frameport$depth(ImageFrame frame) {
		ActiveExport export = ActiveExport.running();
		if (export != null && export.depth() != null) {
			export.depth().convert(frame);
		}
		return frame;
	}
}
