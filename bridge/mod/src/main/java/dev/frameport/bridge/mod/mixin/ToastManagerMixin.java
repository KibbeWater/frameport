package dev.frameport.bridge.mod.mixin;

import dev.frameport.bridge.mod.ActiveExport;
import net.minecraft.client.gui.GuiGraphicsExtractor;
import net.minecraft.client.gui.components.toasts.ToastManager;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

/** Keeps notices of the game, such as the download of a resource pack, out of the video. */
@Mixin(ToastManager.class)
abstract class ToastManagerMixin {
	@Inject(method = "extractRenderState", at = @At("HEAD"), cancellable = true)
	private void frameport$hide(GuiGraphicsExtractor graphics, CallbackInfo ci) {
		if (ActiveExport.running() != null) {
			ci.cancel();
		}
	}
}
